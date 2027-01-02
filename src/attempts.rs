use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::batch::{Batch, split};
use crate::bench::{Before, Bench, Command, Judged, Known, Loads, Ran, Reloaded, RunOptions, Shared};
use crate::child::Runner;
use crate::copy::Copy;
use crate::errors::{Error, Result, log};
use crate::files::is_e2e;
use crate::pool::{Joining, Pool, Trials};
use crate::reach::Reach;
use crate::related::{related_tests, without_e2e};
use crate::sweep::{Noticed, Swept, leave_out, together, unnoticed};
use crate::syntax::is_parsed;
use crate::task::{Task, at_once, join_all};
use crate::text::{distinct, tail};
use crate::trials::{Trial, Verdict, address, each_of};
use crate::types::Types;
use crate::vitest::{NO_TYPE_CHECK, WORKERS, reporting_to};

pub struct Options {
    /// In milliseconds, as all times here are.
    pub timeout: Option<f64>,
    pub budget: Option<f64>,
    pub jobs: Option<usize>,
    pub is_vitest: bool,
    /// Whether Vitest may stay between the runs.
    pub keep: bool,
    /// Whether to run the other tests after one fails.
    pub every_failure: bool,
    /// Whether to also try what survives with the tests that use it from far away.
    pub far: bool,
}

pub struct Scope<'a> {
    /// The files to type-check with one that they import.
    pub changed: &'a [String],
    /// The trials of every batch, and the batch that is tried.
    pub to_try: &'a [Arc<Trial>],
    pub batch: Batch,
}

/// On 12 cores, two take about half as long as one, and four as long as two.
static VITEST_JOBS: LazyLock<usize> = LazyLock::new(|| (*WORKERS).min(2));

/// How long the runs have to take for one more copy to save more than it costs.
const WORTH_ANOTHER: f64 = 8000.0;

/// About how many of the runs pass, which is more often fewer.
const PASSING_SHARE: f64 = 1.0 / 3.0;

/// What each run of Vitest costs besides the tests.
const STARTUP: f64 = 1500.0;

/// What a trial by itself costs besides the tests, in a Vitest that stays.
const ALONE: f64 = 300.0;

/// How long the tests have to go on for the type check to save more than it costs.
const TAKES_LONG: Duration = Duration::from_secs(5);

/// How many types to check before the next look at what the tests noticed, and how long to wait until then.
const CHECKS: usize = 10;
const CHECK_EACH: Duration = Duration::from_millis(50);

/// Whether a command runs Vitest, as it does when there is none.
pub fn runs_vitest(command: &[String]) -> bool {
    command.is_empty() || reporting_to("", command).is_some()
}

/// How many modules away from the code the tests are that most likely notice a change to it: they use
/// it themselves, or through one other module.
const NEAR: usize = 2;

/// Up to how many test files run at once before it is known what those that changed notice. A second
/// run takes longer than some more files in the first.
const AT_ONCE: usize = 6;

/// Tries lines and changes in copies of the checkout, and notes in each trial what happens.
pub struct Attempts {
    options: Options,
    shared: Arc<Shared>,
    benches: Mutex<Vec<Task<Arc<Bench>>>>,
    pool: Pool,
    started: Instant,
}

impl Attempts {
    /// `directory` is where to run, relative to the root of a copy. It removes the copies in the end.
    pub fn new(runner: Arc<Runner>, copy: Task<Arc<Copy>>, directory: PathBuf, options: Options) -> Self {
        let shared = Arc::new(Shared {
            runner,
            directory,
            is_vitest: options.is_vitest,
            keeps: AtomicBool::new(options.keep),
            known: Mutex::new(Known::default()),
            jobs: AtomicUsize::new(options.jobs.unwrap_or(if options.is_vitest { *VITEST_JOBS } else { 1 })),
            turns: RwLock::new(()),
            memory: OnceLock::new(),
        });
        let benches = Mutex::new(vec![Self::bench(&shared, copy)]);
        let pool = Pool::new(Arc::clone(&shared));
        Self { options, shared, benches, pool, started: Instant::now() }
    }

    fn bench(shared: &Arc<Shared>, copy: Task<Arc<Copy>>) -> Task<Arc<Bench>> {
        let shared = Arc::clone(shared);
        Task::spawn(move || {
            let copy = copy.wait()?;
            let bench = Bench::new(Arc::clone(&copy), shared);
            Ok(Arc::new(bench.inspect_err(|_| copy.remove())?))
        })
    }

    /// The first of the benches, with more in copies of their own up to `jobs`.
    fn ask_for(&self, jobs: usize) -> Vec<Task<Arc<Bench>>> {
        let mut benches = self.benches.lock().unwrap();
        while benches.len() < jobs {
            let first = benches[0].clone();
            benches.push(Self::bench(&self.shared, Task::spawn(move || first.wait()?.copy.another())));
        }
        benches[..jobs].to_vec()
    }

    /// Start what most runs need, before it is known what there is to try. Without a command, for the
    /// tests it finds.
    pub fn prepare(&self, command: Option<&Command>) {
        let finds_tests = command.is_none();
        let command = command.cloned().unwrap_or_else(|| self.vitest(None));
        // Without a Vitest that tries one after another, each run takes a copy at once.
        let benches = self.ask_for(if self.can_sweep() { 1 } else { self.jobs() });
        if finds_tests && self.can_sweep() {
            let bench = benches[0].clone();
            thread::spawn(move || bench.wait().and_then(|bench| bench.read_modules()));
        }
        for bench in benches {
            let command = command.clone();
            thread::spawn(move || bench.wait().and_then(|bench| bench.prepare(&command)));
        }
    }

    /// End what still runs, and remove the copies.
    pub fn close(&self) {
        let benches = std::mem::take(&mut *self.benches.lock().unwrap());
        thread::scope(|scope| {
            // The type check reads the files of the first.
            let types = Task::pending();
            for bench in benches {
                let types = types.clone();
                scope.spawn(move || {
                    let Ok(bench) = bench.wait() else { return };
                    bench.close();
                    let _ = types.wait();
                    bench.copy.remove();
                });
            }
            types.fill(|| {
                self.pool.close_types();
                Ok(())
            });
        });
    }

    /// The first of the benches.
    pub fn first(&self) -> Result<Arc<Bench>> {
        Ok(self.open(1)?.swap_remove(0))
    }

    /// Try them with a command of the user.
    pub fn with_command(&self, command: &Command, trials: Trials, scope: &Scope) -> Result<()> {
        self.begin(trials, scope)?;
        self.with(command, trials, scope)
    }

    /// Get the type check ready while the tests run for the first time.
    fn begin(&self, trials: Trials, scope: &Scope) -> Result<()> {
        let types = Types::new(Arc::clone(&self.shared.runner), Arc::clone(&self.first()?.copy), scope.changed)?;
        self.pool.check_types(types, distinct(trials.iter().filter(|trial| trial.runs() > 0).map(|trial| &trial.line.file)));
        Ok(())
    }

    fn with(&self, command: &Command, trials: Trials, scope: &Scope) -> Result<()> {
        if let Some(swept) = self.sweep(command, &each_part(trials))?.done().filter(|(swept, _)| swept.failing.is_empty() && swept.ran > 0)
        {
            let (swept, mut found) = swept;
            return self
                .with_found(command, trials, &mut found, &swept, false)?
                .map_or(Ok(()), |over| Err(self.too_long(trials, scope, over)));
        }
        self.with_each(command, trials, scope)
    }

    fn can_sweep(&self) -> bool {
        self.shared.is_vitest && self.shared.keeps.load(Ordering::SeqCst)
    }

    /// Have the tests of a command try each change once in the workers that loaded them.
    fn sweep(&self, command: &Command, each: Trials) -> Result<Ran<(Swept, Found)>> {
        if each.is_empty() || !self.can_sweep() {
            return Ok(Ran::Impossible);
        }
        let bench = self.first()?;
        let (over, has_ended) = (Mutex::new(false), Condvar::new());
        let swept = thread::scope(|scope| {
            let left_out = scope.spawn(|| self.leave_out_worse(&bench, each, (&over, &has_ended)));
            let checked = scope.spawn(|| self.check_meanwhile(&bench, each, (&over, &has_ended)));
            let swept = bench.sweep(command, each, None, &self.sweeping(command));
            *over.lock().unwrap() = true;
            has_ended.notify_all();
            join_all(vec![left_out, checked]).into_iter().collect::<Result<Vec<()>>>()?;
            swept
        })?;
        Ok(match swept {
            Ran::Done(swept) => {
                let found = found_in(&swept, each);
                Ran::Done((swept, found))
            }
            Ran::TimedOut => Ran::TimedOut,
            Ran::Impossible => Ran::Impossible,
        })
    }

    /// Have the tests of a command try the changes in another copy, while those of another one do in the
    /// first, and load again with the lines that nothing noticed until then. None when they cannot.
    fn sweep_beside(&self, command: &Command, each: Trials) -> Result<Option<(Swept, Found)>> {
        let first = self.first()?;
        let bench = self.ask_for(2)[1].wait()?;
        let options = RunOptions { workers: Some((*WORKERS / 2).max(1)), ..self.sweeping(command) };
        let Some(swept) = bench.sweep(command, each, Some(&first), &options)?.done() else { return Ok(None) };
        let mut found = found_in(&swept, each);
        let is_open: HashSet<usize> = unnoticed(&first.copy.dir).into_iter().collect();
        let open = each.iter().enumerate().filter(|(index, trial)| is_open.contains(index) && !self.is_worse(trial));
        let lines: Vec<_> = open.filter(|(_, trial)| trial.line.change.is_none()).map(|(_, trial)| Arc::clone(trial)).collect();
        let known = lines.iter().map(|trial| found[&address(trial)].clone()).collect();
        let loaded = bench.load(command, &lines, known, (&swept, &mut Reloaded::default()), Loads::Both, &options)?;
        found.extend(lines.iter().map(address).zip(loaded));
        Ok(Some((swept, found)))
    }

    /// Check the types of what no test noticed yet, which takes none of the cores that the tests run on. So there
    /// is less to wait for after them. The parts of a line come once a test noticed it.
    fn check_meanwhile(&self, bench: &Bench, each: Trials, (over, has_ended): (&Mutex<bool>, &Condvar)) -> Result<()> {
        if self.options.every_failure {
            return Ok(());
        }
        let index_of: HashMap<usize, usize> = each.iter().enumerate().map(|(index, trial)| (address(trial), index)).collect();
        let parts: HashMap<usize, usize> = each
            .iter()
            .enumerate()
            .flat_map(|(line, trial)| trial.variants.iter().filter_map(move |part| Some((address(part), line))))
            .filter_map(|(part, line)| Some((*index_of.get(&part)?, line)))
            .collect();
        let mut checked: HashSet<usize> = HashSet::new();
        // Most of what a test notices is noticed soon.
        while !*has_ended.wait_timeout_while(over.lock().unwrap(), CHECK_EACH, |over| !*over).unwrap().0 {
            let open: HashSet<usize> = unnoticed(&bench.copy.dir).into_iter().collect();
            let is_due = |index: &usize| {
                open.contains(index) && !checked.contains(index) && parts.get(index).is_none_or(|line| !open.contains(line))
            };
            let (lines, others): (Vec<_>, Vec<_>) = (0..each.len()).filter(is_due).partition(|index| !parts.contains_key(index));
            let next: Vec<usize> = lines.into_iter().chain(others).take(CHECKS).collect();
            self.pool.check_until(&next.iter().map(|index| Arc::clone(&each[*index])).collect::<Vec<_>>(), &AtomicBool::new(false))?;
            checked.extend(next);
        }
        Ok(())
    }

    /// Once the tests take long, have them go on without what the type check finds wrong.
    fn leave_out_worse(&self, bench: &Bench, each: Trials, (over, has_ended): (&Mutex<bool>, &Condvar)) -> Result<()> {
        let is_over = has_ended.wait_timeout_while(over.lock().unwrap(), TAKES_LONG, |over| !*over).unwrap().0;
        if *is_over || self.options.every_failure {
            return Ok(());
        }
        drop(is_over);
        let open: Vec<usize> = unnoticed(&bench.copy.dir).into_iter().filter(|index| *index < each.len()).collect();
        self.pool.check_at_once(&open.iter().map(|index| Arc::clone(&each[*index])).collect::<Vec<_>>())?;
        let worse: Vec<usize> = open.into_iter().filter(|index| self.is_worse(&each[*index])).collect();
        // The next run has other changes.
        let is_over = over.lock().unwrap();
        if *is_over { Ok(()) } else { leave_out(&bench.copy.dir, &worse) }
    }

    /// Note what the tests said of the trials, after it is sure, and try those by themselves that need it.
    /// `is_all` tells whether no other tests use them. When that would take longer than the budget, it
    /// notes nothing, and returns how long.
    fn with_found(&self, command: &Command, trials: Trials, found: &mut Found, swept: &Swept, is_all: bool) -> Result<Option<Over>> {
        self.make_sure(command, trials, found, swept)?;
        let found = &*found;
        let cost = |tests: &[String]| ALONE + tests.iter().map(|name| swept.took.get(name).copied().unwrap_or(0.0)).fold(0.0, f64::max);
        let alone = |trial: &Arc<Trial>| match found.get(&address(trial)) {
            Some(Noticed::Alone(tests) | Noticed::Unsure(tests)) if !self.is_worse(trial) => Some(tests),
            _ => None,
        };
        let judge = |bench: &Bench, trial: &Arc<Trial>| {
            let tests = match &found[&address(trial)] {
                Noticed::By(failed) => return Ok(Judged { failed: Some(failed.clone()), ..Judged::new(Verdict::Killed) }),
                Noticed::Not { is_reached } => return Ok(Judged { uncovered: is_all && !is_reached, ..Judged::new(Verdict::Survived) }),
                Noticed::Late => return Ok(Judged::new(Verdict::Timeout)),
                Noticed::Alone(_) | Noticed::Unsure(_) => match alone(trial) {
                    Some(tests) => tests.clone(),
                    None => return Ok(Judged::new(Verdict::Survived)),
                },
            };
            let cost = cost(&tests);
            let options =
                RunOptions { cost: Some(cost), timeout: Some(self.options.timeout.unwrap_or(cost * 3.0 + 10_000.0)), ..self.share() };
            bench.judge(trial, &Command { tests: Some(tests), ..command.clone() }, &options)
        };
        // A part of a line is tried once a test noticed the line.
        let parts = |trial: &Arc<Trial>| parts_in(trial, found);
        let to_judge: Vec<_> =
            trials.iter().flat_map(|trial| if is_whole(trial, found) { vec![Arc::clone(trial)] } else { parts(trial) }).collect();

        let survives = |trial: &Arc<Trial>| matches!(found.get(&address(trial)), Some(Noticed::Not { .. }));
        let runs: Vec<f64> = to_judge
            .iter()
            .flat_map(|trial| [Arc::clone(trial)].into_iter().chain(if survives(trial) { Vec::new() } else { parts(trial) }))
            .filter_map(|trial| alone(&trial).map(|tests| cost(tests)))
            .collect();
        let about = runs.iter().sum::<f64>();
        let jobs = if about > WORTH_ANOTHER { self.jobs().min(runs.len()) } else { 1 };
        let about = about / jobs as f64;
        let spent = self.elapsed();
        if self.options.budget.is_some_and(|budget| spent + about > budget) && !runs.is_empty() {
            return Ok(Some(Over { spent, about }));
        }
        if !runs.is_empty() {
            log(format!("trying up to {} of them by themselves, about {}", runs.len(), seconds(about)));
        }
        let joining: Vec<Joining> = self.ask_for(jobs).into_iter().map(|bench| Task::spawn(move || bench.wait().map(Some))).collect();
        self.pool.judge_each(&joining, &to_judge, &judge, &parts, &|trial| alone(trial).is_some())?;
        self.pool.log_broken();
        Ok(None)
    }

    /// Whether the type check is known to find it wrong, so that it needs no run of its own.
    fn is_worse(&self, trial: &Arc<Trial>) -> bool {
        !self.options.every_failure && self.pool.is_known_worse(trial)
    }

    /// Check the types of what the tests pass with, and have them load again with what they cannot be sure
    /// of otherwise.
    fn make_sure(&self, command: &Command, trials: Trials, found: &mut Found, swept: &Swept) -> Result<()> {
        let each = |found: &Found| {
            trials
                .iter()
                .flat_map(|trial| is_whole(trial, found).then(|| Arc::clone(trial)).into_iter().chain(parts_in(trial, found)))
                .collect::<Vec<_>>()
        };
        // What the tests passed with is sure to need a type check, and what they load again with most often does.
        let passed = |found: &Found| {
            let is_passed = |trial: &Arc<Trial>| matches!(found[&address(trial)], Noticed::Not { .. });
            let is_unsure = |trial: &Arc<Trial>| matches!(found[&address(trial)], Noticed::Unsure(_));
            let (passed, others): (Vec<_>, Vec<_>) = each(found).into_iter().partition(is_passed);
            passed.into_iter().chain(others.into_iter().filter(is_unsure)).collect::<Vec<_>>()
        };
        let mut to_check = each(found);
        to_check.retain(|trial| !matches!(found[&address(trial)], Noticed::By(_) | Noticed::Late));
        let mut to_load = self.to_load(trials, found);
        let pairs = to_load.iter().map(|trial| if let Noticed::Unsure(tests) = &found[&address(trial)] { tests.len() } else { 0 });
        let mut reloaded = Reloaded::default();
        // A few load as fast as one, while the types are checked.
        if pairs.sum::<usize>() <= *WORKERS {
            thread::scope(|scope| {
                let checked = scope.spawn(|| self.pool.check_at_once(&to_check));
                self.load(command, (&to_load, &passed(found)), found, (swept, &mut reloaded), Loads::Both)?;
                join_all(vec![checked]).into_iter().collect::<Result<Vec<()>>>()
            })?;
        } else {
            self.pool.check_at_once(&to_check)?;
            // The lines, and then the parts of those that turned out to be noticed. What is left of both goes
            // into new workers at once, which takes as long as the longest of them.
            let mut staying: HashSet<usize> = HashSet::new();
            for round in 0.. {
                // What the type check finds wrong has parts to load. Each round for a few of them takes longer than
                // to wait for all.
                if round == 2 {
                    self.pool.check_until(&passed(found), &AtomicBool::new(false))?;
                }
                to_load = self.to_load(trials, found);
                to_load.retain(|trial| staying.insert(address(trial)));
                if to_load.is_empty() {
                    break;
                }
                self.load(command, (&to_load, &passed(found)), found, (swept, &mut reloaded), Loads::Staying)?;
            }
            self.load(command, (&self.to_load(trials, found), &passed(found)), found, (swept, &mut reloaded), Loads::New)?;
        }
        // The parts of the lines that only turned out to be noticed there.
        self.load(command, (&self.to_load(trials, found), &passed(found)), found, (swept, &mut reloaded), Loads::Both)
    }

    /// What the tests have to load again with: the parts of a line only once something noticed the line.
    fn to_load(&self, trials: Trials, found: &Found) -> Vec<Arc<Trial>> {
        let of = |trial: &Arc<Trial>| {
            let is_open = is_whole(trial, found) && !self.is_worse(trial);
            match found.get(&address(trial)).filter(|_| is_open) {
                Some(Noticed::Unsure(_)) => vec![Arc::clone(trial)],
                Some(Noticed::Not { .. }) => Vec::new(),
                _ => parts_in(trial, found),
            }
        };
        let is_unsure = |trial: &Arc<Trial>| matches!(found.get(&address(trial)), Some(Noticed::Unsure(_))) && !self.is_worse(trial);
        trials.iter().flat_map(of).filter(is_unsure).collect()
    }

    /// Load the tests again with the trials, and check the types of those in `passed` meanwhile.
    fn load(
        &self,
        command: &Command,
        (trials, passed): (Trials, Trials),
        found: &mut Found,
        known: (&Swept, &mut Reloaded),
        loads: Loads,
    ) -> Result<()> {
        if trials.is_empty() {
            return Ok(());
        }
        log(format!("making sure of {} of them, with test files that load again", trials.len()));
        let before = trials.iter().map(|trial| found[&address(trial)].clone()).collect();
        let (bench, is_over) = (self.first()?, AtomicBool::new(false));
        let loaded = thread::scope(|scope| {
            let checked = scope.spawn(|| self.pool.check_until(passed, &is_over));
            let loaded = bench.load(command, trials, before, known, loads, &self.sweeping(command));
            is_over.store(true, Ordering::SeqCst);
            join_all(vec![checked]).into_iter().collect::<Result<Vec<()>>>()?;
            loaded
        })?;
        found.extend(trials.iter().map(address).zip(loaded));
        Ok(())
    }

    fn sweeping(&self, command: &Command) -> RunOptions {
        let timeout = self.options.budget.map(|budget| (budget - self.elapsed()).max(1.0));
        let bails = (command.words)(Path::new("")).iter().any(|word| word.starts_with("--bail"));
        RunOptions { timeout, every_failure: !bails, ..RunOptions::default() }
    }

    fn with_each(&self, command: &Command, trials: Trials, scope: &Scope) -> Result<()> {
        let runs = trials.iter().map(|trial| trial.runs()).sum();
        let (benches, before) = self.run_before(command, runs)?;
        let first = longest(&before);
        let pace = Pace { trials, runs, at_a_time: benches.len(), is_kept: before.iter().any(|one| one.kept), first };
        let again: Task<Option<f64>> = Task::pending();
        let (prepared, another): (Joining, Joining) = (Task::pending(), Task::pending());
        let cost = Mutex::new(first);
        thread::scope(|threads| {
            if pace.is_kept {
                threads.spawn(|| again.fill(|| benches[0].again(command, &each_of(trials), &self.share())));
            } else {
                again.fill(|| Ok(None));
            }
            let took = self.within_budget(command, &pace, scope, &benches, &again)?;

            let (again, prepared, another, cost, benches, pace) = (&again, &prepared, &another, &cost, &benches, &pace);
            threads.spawn(move || {
                prepared.fill(|| {
                    let took = took.min(again.wait()?.unwrap_or(took));
                    *cost.lock().unwrap() = took;
                    let at_once = if pace.at_a_time > 1 { format!(", {} at a time", pace.at_a_time) } else { String::new() };
                    log(format!("trying {}, about {}{at_once}", count(trials), seconds(self.estimate(pace, took))));
                    Ok(Some(Arc::clone(&benches[0])))
                });
                another.fill(|| {
                    prepared.wait()?;
                    let took = *cost.lock().unwrap();
                    if self.is_worth_another(pace, took) { self.another(command) } else { Ok(None) }
                });
            });
            let others = benches[1..].iter().map(|bench| Task::ready(Some(Arc::clone(bench))));
            let joining: Vec<Joining> = [prepared.clone()].into_iter().chain(others).chain([another.clone()]).collect();

            let judge = |bench: &Bench, trial: &Arc<Trial>| {
                let options = RunOptions {
                    cost: Some(*cost.lock().unwrap()),
                    timeout: Some(self.options.timeout.unwrap_or(first * 2.0 + 10_000.0)),
                    ..self.share()
                };
                bench.judge(trial, command, &options)
            };
            let to_judge: Vec<_> = trials
                .iter()
                .flat_map(|trial| if trial.verdict() == Verdict::Skipped { trial.variants.clone() } else { vec![Arc::clone(trial)] })
                .collect();
            self.pool.judge_each(&joining, &to_judge, &judge, &|trial| trial.variants.clone(), &|_| true)
        })?;
        self.pool.log_broken();
        Ok(())
    }

    /// Run the command without a change on benches for `runs`, or on one if it fails on several.
    fn run_before(&self, command: &Command, runs: usize) -> Result<(Vec<Arc<Bench>>, Vec<Before>)> {
        let failure = |before: &[Before]| before.iter().position(|one| one.run.status != Some(0));
        let mut benches = self.open(self.jobs().min(runs))?;
        let mut before = self.before_on(&benches, command)?;
        if failure(&before).is_some() && benches.len() > 1 {
            let could_keep = self.shared.keeps.load(Ordering::SeqCst);
            let alone = self.before_on(&benches[..1], command)?;
            let passes = failure(&alone).is_none();
            // Then it can have failed for that alone.
            if passes && could_keep && !self.shared.keeps.load(Ordering::SeqCst) {
                before = self.before_on(&benches, command)?;
            }
            if failure(&before).is_some() {
                benches.truncate(1);
                before = alone;
                if passes {
                    self.shared.clash();
                }
            }
        }
        if let Some(failed) = failure(&before) {
            let run = &before[failed].run;
            if let Some(timeout) = self.options.timeout.filter(|_| run.timed_out) {
                let limit = format!("the --timeout of {}s", timeout / 1000.0);
                return Err(Error::exit(format!("the command does not finish within {limit} with every line in place")));
            }
            return Err(Error::exit(format!("the command fails with every line in place:\n{}", tail(&run.output))));
        }
        if command.tests.is_none() && before.iter().any(|one| one.run.ran == Some(0)) {
            let words = (command.words)(&benches[0].copy.dir);
            let is_by_name = words.iter().any(|word| word.starts_with("-t") || word.starts_with("--testNamePattern"));
            let hint = if is_by_name { "; -t takes the names of a test with \" > \" between them since Vitest 5" } else { "" };
            return Err(Error::exit(format!("the command runs no test{hint}")));
        }
        Ok((benches, before))
    }

    fn before_on(&self, benches: &[Arc<Bench>], command: &Command) -> Result<Vec<Before>> {
        at_once(benches, |bench| bench.before(command, &self.unchanged(), benches.len() == 1))
    }

    /// The options for a run without a change, which a given timeout stops like any other.
    fn unchanged(&self) -> RunOptions {
        RunOptions { timeout: self.options.timeout, ..self.share() }
    }

    /// About how long all runs take if one takes `took`.
    fn estimate(&self, pace: &Pace, took: f64) -> f64 {
        let known = self.shared.known.lock().unwrap();
        let is_sure = pace.trials.iter().all(|trial| known.sure.contains(&trial.line.file));
        // What passes in a Vitest that stays runs again in a new one, unless that is sure to pass too.
        (took + if pace.is_kept && !is_sure { PASSING_SHARE * STARTUP } else { 0.0 }) * pace.runs as f64 / pace.at_a_time as f64
    }

    /// How long a run takes, or an error when all of them would take longer than the budget. `again` is
    /// how long one took in the Vitest that stays.
    fn within_budget(
        &self,
        command: &Command,
        pace: &Pace,
        scope: &Scope,
        benches: &[Arc<Bench>],
        again: &Task<Option<f64>>,
    ) -> Result<f64> {
        let first = pace.first;
        let Some(budget) = self.options.budget else { return Ok(first) };
        if first + self.estimate(pace, first) <= budget {
            return Ok(first);
        }
        // The first run in a new directory can build what later ones find in a cache, as Go's does.
        let took = first.min(if pace.is_kept { again.wait()?.unwrap_or(first) } else { longest(&self.before_on(benches, command)?) });
        let about = self.estimate(pace, took);
        if first + about <= budget {
            return Ok(took);
        }
        Err(self.too_long(pace.trials, scope, Over { spent: first, about }))
    }

    fn too_long(&self, trials: Trials, scope: &Scope, Over { spent, about }: Over) -> Error {
        let budget = self.options.budget.unwrap_or(f64::MAX);
        let runs: usize = trials.iter().map(|trial| trial.runs()).sum();
        let advice = match split(scope.to_try, |trial| trial.runs(), scope.batch, fitting(budget, spent, about, runs)) {
            Some(batches) => {
                let named: Vec<String> = batches.iter().map(|name| format!("--shard {name}")).collect();
                format!("run these one after another: {}", named.join(", "))
            }
            None => "name a command that runs only the tests for these lines, or raise it".to_owned(),
        };
        let (tried, in_all) = (count(trials), seconds(spent + about));
        Error::exit(format!("{tried}, about {in_all} in all, over the budget of {}s; {advice}", budget / 1000.0))
    }

    fn is_worth_another(&self, pace: &Pace, took: f64) -> bool {
        let are_few = (pace.at_a_time + 1) * self.shared.known.lock().unwrap().passing.len() <= *WORKERS;
        self.options.jobs.is_none() && pace.is_kept && pace.at_a_time > 1 && are_few && self.estimate(pace, took) > WORTH_ANOTHER
    }

    /// Try them with `tests`, and what those do not notice with the other tests that use the code.
    pub fn with_tests(&self, tests: &[String], trials: Trials, scope: &Scope) -> Result<()> {
        self.begin(trials, scope)?;
        if self.with_using(tests, trials, scope)? {
            return Ok(());
        }
        if !tests.is_empty() {
            self.with(&self.vitest(Some(tests.to_vec())), trials, scope)?;
        }
        self.with_importing(tests, trials)
    }

    /// Try them with `tests` and the others that use the code, going by the names in the modules. Returns
    /// whether that can be told, and the tests can try one change after another at once.
    fn with_using(&self, tests: &[String], trials: Trials, scope: &Scope) -> Result<bool> {
        let each = each_part(trials);
        if each.is_empty() || !self.can_sweep() || !each.iter().all(|trial| is_parsed(&trial.line.file)) {
            return Ok(false);
        }
        // Without a test of the change, every test that uses the code tries what survives. The nearest ones go
        // first, since they notice most of it.
        let Some(using) = self.using(tests, &each, self.options.far && !tests.is_empty())? else { return Ok(false) };
        if tests.is_empty() && using.near.is_empty() {
            return Ok(false);
        }
        // With a budget, what the changed tests say is there before the others can take too long.
        let is_at_once = tests.is_empty() || (tests.len() + using.near.len() <= AT_ONCE && self.options.budget.is_none());
        let (first, others) = if is_at_once { ([tests, &using.near].concat(), using.near.len()) } else { (tests.to_vec(), 0) };
        let more = if tests.is_empty() || others == 0 { String::new() } else { format!(", {others} of them for using the code") };
        log(format!("trying {} with {} test file(s){more}", count(trials), first.len()));
        let waiting = if self.options.every_failure { Vec::new() } else { self.first()?.waiting(&first) };
        let command = self.vitest(Some(first.clone()));
        // Tests that wait leave time for the others.
        let is_beside = !is_at_once && !waiting.is_empty() && !using.near.is_empty() && self.options.budget.is_none() && self.jobs() > 1;
        let (swept, beside) = thread::scope(|scope| {
            let beside = is_beside.then(|| scope.spawn(|| self.sweep_beside(&self.vitest(Some(using.near.clone())), &each)));
            let swept = self.sweep(&command, &each);
            (swept, beside.map(|beside| join_all(vec![beside]).remove(0)))
        });
        let Ran::Done((mut swept, mut found)) = swept? else { return Ok(false) };
        // One that changed has to pass.
        if swept.ran == 0 || swept.failing.iter().any(|name| tests.contains(name)) {
            return Ok(false);
        }
        let beside = beside.transpose()?.flatten();
        let has_near = is_at_once || beside.is_some();
        if let Some((others, by_others)) = beside {
            swept.add(others);
            found = by_others.into_iter().map(|(trial, noticed)| (trial, together(found.get(&trial), noticed))).collect();
        }
        let is_all = has_near && using.far.is_empty();
        // Without a part of a file that nothing loads, the tests do as they did with it.
        let is_loaded =
            |trial: &Arc<Trial>| !matches!(found.get(&address(trial)), Some(Noticed::Alone(_) | Noticed::Not { is_reached: false }));
        let loaded: HashSet<&String> = each.iter().filter(|trial| is_loaded(trial)).map(|trial| &trial.line.file).collect();
        let unloaded = each.iter().filter(|trial| using.unused.contains(&trial.line.file) && !loaded.contains(&trial.line.file));
        let unloaded: Vec<usize> = unloaded.map(address).collect();
        found.extend(unloaded.into_iter().map(|trial| (trial, Noticed::Not { is_reached: false })));
        self.log_failing(&swept);
        if let Some(over) = self.with_found(&command, trials, &mut found, &swept, is_all)? {
            return Err(self.too_long(trials, scope, over));
        }
        let mut far = using.far;
        if !has_near || (tests.is_empty() && !far.is_empty()) {
            let open = open_after(&first, trials, &found);
            // A part of a line only matters once something noticed the line.
            let line_of: HashMap<usize, &Arc<Trial>> =
                trials.iter().flat_map(|line| line.variants.iter().map(move |part| (address(part), line))).collect();
            let is_noticed = |trial: &Arc<Trial>| line_of.get(&address(trial)).is_none_or(|line| !is_open(line, &first));
            let (mut open, waiting): (Vec<_>, Vec<_>) = open.into_iter().partition(is_noticed);
            if !open.is_empty()
                && let Some(using) = self.using(&first, &[open.as_slice(), &waiting].concat(), self.options.far || tests.is_empty())?
            {
                let command = self.vitest(Some(using.near.clone()));
                let is_all = using.far.is_empty();
                if is_all && using.near.is_empty() {
                    let is_unused = |trial: &&Arc<Trial>| matches!(found.get(&address(trial)), Some(Noticed::Not { is_reached: false }));
                    let unused = open.iter().filter(|trial| trial.verdict() == Verdict::Survived).filter(is_unused);
                    unused.for_each(|trial| trial.update(|outcome| outcome.uncovered = true));
                }
                let mut again = "again ";
                while !open.is_empty() && !using.near.is_empty() {
                    log(format!("trying {} of them {again}with the {} test file(s) that use them", open.len(), using.near.len()));
                    match self.with_near(&command, trials, &open, &found, is_all)? {
                        Ran::Done(()) => {}
                        Ran::TimedOut => {
                            let budget = self.options.budget.unwrap_or_default() / 1000.0;
                            log(format!("not tried with the other tests that use them, over the budget of {budget}s"));
                            return Ok(true);
                        }
                        Ran::Impossible => return Ok(false),
                    }
                    let is_first = !std::mem::take(&mut again).is_empty();
                    open = waiting.iter().filter(|part| is_first && is_noticed(part)).cloned().collect();
                }
                far = using.far;
            }
        }
        if !far.is_empty() && each.iter().any(|trial| trial.verdict() == Verdict::Survived) {
            log(format!("not tried with {} test file(s) that use them only through several modules; --far tries those too", far.len()));
        }
        Ok(true)
    }

    /// Try what is open after the first tests, which said what is in `first`, with those of the command.
    fn with_near(&self, command: &Command, trials: Trials, open: Trials, first: &Found, is_all: bool) -> Result<Ran<()>> {
        let (swept, second) = match self.sweep(command, open)? {
            Ran::Done(swept) => swept,
            Ran::TimedOut => return Ok(Ran::TimedOut),
            Ran::Impossible => return Ok(Ran::Impossible),
        };
        self.log_failing(&swept);
        // What passed with the first tests by itself is not to be tried with them again.
        let is_settled = |trial: &usize| matches!(first.get(trial), Some(Noticed::Not { .. }));
        let passed = open.iter().filter(|trial| trial.verdict() == Verdict::Survived).map(address).filter(|trial| !is_settled(trial));
        let first: Found = first.clone().into_iter().chain(passed.map(|trial| (trial, Noticed::Not { is_reached: true }))).collect();
        let mut found: Found = second.into_iter().map(|(trial, noticed)| (trial, together(first.get(&trial), noticed))).collect();
        if self.with_found(command, trials, &mut found, &swept, is_all)?.is_none() {
            return Ok(Ran::Done(()));
        }
        let unsure = found.values_mut().filter(|noticed| matches!(noticed, Noticed::Unsure(_) | Noticed::Alone(_)));
        unsure.for_each(|noticed| *noticed = Noticed::Not { is_reached: true });
        self.with_found(command, trials, &mut found, &swept, is_all)?;
        Ok(Ran::TimedOut)
    }

    fn log_failing(&self, swept: &Swept) {
        if !swept.failing.is_empty() {
            log(format!("left out, failing without a change: {}", swept.failing.join(", ")));
        }
    }

    /// The test files other than `tests` that use the code of any of the trials, all of which are near when
    /// `every` is set. None when that cannot be told.
    fn using(&self, tests: &[String], trials: Trials, every: bool) -> Result<Option<Using>> {
        let Some((using, unused)) = self.first()?.using(&self.vitest(None), trials)? else { return Ok(None) };
        let others: Vec<(String, usize)> = using.into_iter().filter(|(name, _)| !tests.contains(name) && !is_e2e(name)).collect();
        // Without others, the nearest ones have to do.
        let nearest = others.iter().map(|(_, away)| *away).min().filter(|_| tests.is_empty()).unwrap_or(0);
        let (near, far): (Vec<_>, Vec<_>) = others.into_iter().partition(|(_, away)| every || *away <= nearest.max(NEAR));
        let names = |some: Vec<(String, usize)>| some.into_iter().map(|(name, _)| name).collect();
        Ok(Some(Using { near: names(near), far: names(far), unused }))
    }

    /// Try what is open after `tests` with every other test that imports the file and runs the line.
    fn with_importing(&self, tests: &[String], trials: Trials) -> Result<()> {
        let each: Vec<Arc<Trial>> = trials.iter().flat_map(|trial| [trial].into_iter().chain(&trial.variants)).cloned().collect();
        let open: Vec<&Arc<Trial>> = each.iter().filter(|trial| is_open(trial, tests)).collect();
        let files = distinct(open.iter().map(|trial| &trial.line.file).filter(|name| is_parsed(name)));
        let cannot_tell = |files: &str| Error::exit(format!("cannot tell which tests run {files}; name a command after --"));
        if let Some(other) = open.iter().find(|trial| tests.is_empty() && !files.contains(&trial.line.file)) {
            return Err(cannot_tell(&other.line.file));
        }
        if files.is_empty() {
            return Ok(());
        }

        let named = files.join(", ");
        let Some(importing) = self.importing(&files)? else {
            if tests.is_empty() {
                return Err(cannot_tell(&named));
            }
            log(format!("not tried with the other tests: this Vitest does not tell which import {named}"));
            return Ok(());
        };
        let related = without_e2e(&importing);
        let reach = self.reach(&files, &each, &related)?;
        let benches = self.open(self.jobs().min(open.len()))?;
        let about = open.iter().map(|trial| reach.cost(&reach.others(trial, tests))).sum::<f64>() / benches.len() as f64;
        let in_all = self.elapsed() + about;
        if let Some(budget) = self.options.budget.filter(|budget| !reach.is_complete || in_all > *budget) {
            let what = format!("with every test that imports {named}");
            let is_known = !related.is_empty() && reach.is_complete;
            let time = if is_known { format!("about {} in all, ", seconds(in_all)) } else { String::new() };
            let long = format!("{time}over the budget of {}s", budget / 1000.0);
            if tests.is_empty() {
                return Err(Error::exit(format!("{} {what}, {long}; name a command that tests them after --, or raise it", count(trials))));
            }
            log(format!("not tried {what}, {long}"));
            return Ok(());
        }
        if !related.is_empty() {
            let again = if tests.is_empty() { "" } else { "again " };
            log(format!("trying {} of them {again}with the tests that run them, about {}", open.len(), seconds(about)));
        }
        self.with_reaching(tests, trials, &reach, benches)
    }

    /// Try what is open after `tests` with the other tests that reach it.
    fn with_reaching(&self, tests: &[String], trials: Trials, reach: &Reach, benches: Vec<Arc<Bench>>) -> Result<()> {
        // The parts of a line that no test had noticed before, which no test has run with.
        let untried: Mutex<HashSet<usize>> = Mutex::default();
        let judge = |bench: &Bench, trial: &Arc<Trial>| {
            let (is_reached, reaching) = reach.tests_of(trial);
            let is_untried = untried.lock().unwrap().contains(&address(trial));
            let names = if is_untried { reaching } else { reach.others(trial, tests) };
            if names.is_empty() {
                return Ok(Judged { uncovered: !is_reached, ..Judged::new(Verdict::Survived) });
            }
            let cost = reach.cost(&names);
            // What one set of tests did not notice, the others seldom do.
            let is_likely_to_pass = !tests.is_empty() && !is_untried;
            let options = RunOptions {
                cost: Some(cost),
                is_likely_to_pass,
                timeout: Some(self.options.timeout.unwrap_or(cost * 3.0 + 10_000.0)),
                ..self.share()
            };
            let judged = bench.judge(trial, &self.vitest(Some(names)), &options)?;
            Ok(Judged { uncovered: judged.verdict == Verdict::Survived && !is_reached, ..judged })
        };
        let parts = |trial: &Arc<Trial>| trial.variants.iter().filter(|part| tests.is_empty() || is_open(part, tests)).cloned().collect();
        let to_judge: Vec<_> =
            trials.iter().flat_map(|trial| if is_open(trial, tests) { vec![Arc::clone(trial)] } else { parts(trial) }).collect();
        let joining: Vec<Joining> = benches.into_iter().map(|bench| Task::ready(Some(bench))).collect();
        self.pool.judge_each(
            &joining,
            &to_judge,
            &judge,
            &|trial| {
                untried.lock().unwrap().extend(trial.variants.iter().map(address));
                trial.variants.clone()
            },
            &|_| true,
        )
    }

    /// The test files that import any of the files, or None when this Vitest cannot tell.
    fn importing(&self, files: &[String]) -> Result<Option<Vec<String>>> {
        let benches = self.open(self.jobs())?;
        let parts: Vec<_> = benches.iter().enumerate().collect();
        let found = at_once(&parts, |(index, bench)| bench.related(&self.vitest(None), files, (*index, benches.len())))?;
        let Some(found) = found.into_iter().collect::<Option<Vec<_>>>() else {
            return related_tests(&self.shared.runner, &benches[0].copy, &benches[0].cwd, files);
        };
        Ok(Some(found.concat().into_iter().collect::<BTreeSet<_>>().into_iter().collect()))
    }

    /// Find which of the tests reach each trial, in a run that notes it.
    fn reach(&self, files: &[String], trials: Trials, related: &[String]) -> Result<Reach> {
        if related.is_empty() {
            return Ok(Reach::new(related, Vec::new(), 0.0, 1));
        }
        log(format!("running the {} test file(s) that import {}", related.len(), files.join(", ")));
        let timeout = self.options.budget.map(|budget| (budget - self.elapsed()).max(1.0));
        let benches = self.open(self.jobs().min(related.len()))?;
        let in_files: Vec<Arc<Trial>> = trials.iter().filter(|trial| files.contains(&trial.line.file)).cloned().collect();
        let parts: Vec<(&Arc<Bench>, Vec<String>)> = benches
            .iter()
            .enumerate()
            .map(|(index, bench)| (bench, related.iter().skip(index).step_by(benches.len()).cloned().collect()))
            .collect();
        let runs = at_once(&parts, |(bench, tests)| {
            let options = RunOptions { timeout, every_failure: true, ..self.share() };
            let run = bench.probe(&self.vitest(Some(tests.clone())), &in_files, &options)?;
            Ok(run.done().map(|run| (tests.clone(), run)))
        })?;
        let startup = if self.shared.keeps.load(Ordering::SeqCst) { 0.0 } else { STARTUP };
        let reach = Reach::new(related, runs, startup, self.share().workers.unwrap_or(*WORKERS));
        if !reach.failing.is_empty() {
            log(format!("left out, failing without a change: {}", reach.failing.join(", ")));
        }
        Ok(reach)
    }

    fn vitest(&self, tests: Option<Vec<String>>) -> Command {
        let bail = (!self.options.every_failure).then_some("--bail=1");
        let words: Vec<String> = ["vitest", "run", NO_TYPE_CHECK].into_iter().chain(bail).map(str::to_owned).collect();
        Command { words: Arc::new(move |_| words.clone()), tests }
    }

    fn elapsed(&self) -> f64 {
        self.started.elapsed().as_secs_f64() * 1000.0
    }

    fn jobs(&self) -> usize {
        self.shared.jobs()
    }

    /// The share of the workers for each of the benches.
    fn share(&self) -> RunOptions {
        let jobs = self.jobs();
        RunOptions { workers: (jobs > 1).then(|| (*WORKERS / jobs).max(1)), ..RunOptions::default() }
    }

    fn open(&self, jobs: usize) -> Result<Vec<Arc<Bench>>> {
        let opened: Vec<_> = self.ask_for(jobs).iter().map(Task::wait).collect();
        opened.into_iter().collect()
    }

    /// One more bench, unless the command fails there.
    fn another(&self, command: &Command) -> Result<Option<Arc<Bench>>> {
        let first = Arc::clone(&self.first()?.copy);
        let bench = Self::bench(&self.shared, Task::spawn(move || first.another()));
        self.benches.lock().unwrap().push(bench.clone());
        let bench = bench.wait()?;
        let before = bench.before(command, &self.unchanged(), false)?;
        Ok((before.run.status == Some(0)).then_some(bench))
    }
}

/// What tests said of each trial, by its address.
type Found = HashMap<usize, Noticed>;

fn found_in(swept: &Swept, each: Trials) -> Found {
    each.iter().map(address).zip(swept.changes.iter().cloned()).collect()
}

/// Whether a line, or a change without one, is itself to be tried, and not only the parts of it.
fn is_whole(trial: &Arc<Trial>, found: &Found) -> bool {
    trial.verdict() != Verdict::Skipped && found.contains_key(&address(trial))
}

fn parts_in(trial: &Arc<Trial>, found: &Found) -> Vec<Arc<Trial>> {
    trial.variants.iter().filter(|part| found.contains_key(&address(part))).cloned().collect()
}

/// The test files that use the code of some trials.
struct Using {
    near: Vec<String>,
    /// Those that use it only through several modules.
    far: Vec<String>,
    /// The files of the trials that no test uses.
    unused: HashSet<String>,
}

/// What is to be tried with other tests than `tests`, which said this.
fn open_after(tests: &[String], trials: Trials, found: &Found) -> Vec<Arc<Trial>> {
    // The parts of a line that no test had noticed before are open too.
    let parts = trials.iter().flat_map(|trial| trial.variants.iter().filter(|part| is_open(trial, tests) || is_open(part, tests)));
    let open = trials.iter().filter(|trial| is_open(trial, tests)).chain(parts);
    open.filter(|trial| !matches!(found.get(&address(trial)), Some(Noticed::By(_) | Noticed::Late))).cloned().collect()
}

fn each_part(trials: Trials) -> Vec<Arc<Trial>> {
    trials
        .iter()
        .flat_map(|trial| [trial].into_iter().chain(&trial.variants))
        .filter(|trial| trial.verdict() != Verdict::Skipped)
        .cloned()
        .collect()
}

/// Whether a trial is still to be tried with other tests than `tests`, which it was tried with if there
/// are any.
fn is_open(trial: &Trial, tests: &[String]) -> bool {
    match trial.verdict() {
        Verdict::Skipped => false,
        verdict => tests.is_empty() || verdict == Verdict::Survived,
    }
}

/// How the runs of a command go.
struct Pace<'a> {
    trials: Trials<'a>,
    /// How many there are at most.
    runs: usize,
    at_a_time: usize,
    /// Whether a Vitest that stays runs the command.
    is_kept: bool,
    /// How long the first one took.
    first: f64,
}

/// Runs that would end after the budget.
struct Over {
    /// How long it took until them, as it does again in each batch of them.
    spent: f64,
    /// About how long they take.
    about: f64,
}

/// How many runs a batch can have, when so many take `about`, and each batch takes `spent` before its
/// own. It leaves room for runs that take longer than the first one.
fn fitting(budget: f64, spent: f64, about: f64, runs: usize) -> f64 {
    ((0.8 * budget - spent) * runs as f64 / about).floor()
}

fn longest(before: &[Before]) -> f64 {
    before.iter().map(|one| one.took).fold(0.0, f64::max)
}

fn seconds(ms: f64) -> String {
    format!("{}s", (ms / 1000.0).ceil())
}

fn count(trials: Trials) -> String {
    let tried: Vec<_> = trials.iter().filter(|trial| trial.verdict() != Verdict::Skipped).collect();
    let lines = tried.iter().filter(|trial| trial.line.change.is_none()).count();
    let variants: usize = trials.iter().map(|trial| trial.variants.len()).sum();
    let parts = [(lines, "", "line(s)"), (variants, "up to ", "change(s)"), (tried.len() - lines, "", "change(s)")];
    let named: Vec<String> = parts.iter().filter(|(n, ..)| *n > 0).map(|(n, before, what)| format!("{before}{n} {what}")).collect();
    named.join(" and ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_batches_for_what_is_left_of_the_budget_after_the_time_until_the_runs() {
        // After 4 seconds, 18 runs of about 5 are over 8 seconds, and 9 of them are not.
        assert_eq!(fitting(8000.0, 4000.0, 4800.0, 18), 9.0);
        assert_eq!(fitting(5000.0, 1000.0, 8000.0, 8), 3.0);
        // Nothing fits after a first run that is over the budget by itself.
        assert!(fitting(1500.0, 2000.0, 30.0, 3) < 1.0);
    }
}
