use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::thread;
use std::time::Instant;

use crate::batch::{Batch, split};
use crate::bench::{Before, Bench, Command, Judged, Known, RunOptions, Shared};
use crate::child::Runner;
use crate::copy::Copy;
use crate::errors::{Error, Result, log};
use crate::pool::{Joining, Pool, Trials};
use crate::reach::Reach;
use crate::related::{related_tests, without_e2e};
use crate::syntax::is_parsed;
use crate::task::{Task, at_once};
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

/// Whether a command runs Vitest, as it does when there is none.
pub fn runs_vitest(command: &[String]) -> bool {
    command.is_empty() || reporting_to("", command).is_some()
}

/// How many copies the runs of a command, or of the tests it finds without one, are to have.
pub fn copies_for(command: &[String], jobs: Option<usize>) -> usize {
    jobs.unwrap_or(if runs_vitest(command) { *VITEST_JOBS } else { 1 })
}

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
    pub fn new(runner: Arc<Runner>, copies: Vec<Task<Arc<Copy>>>, directory: PathBuf, options: Options) -> Self {
        let shared = Arc::new(Shared {
            runner,
            directory,
            is_vitest: options.is_vitest,
            keeps: AtomicBool::new(options.keep),
            known: Mutex::new(Known::default()),
            jobs: AtomicUsize::new(copies.len()),
            turns: RwLock::new(()),
        });
        let bench = |copy| Self::bench(&shared, copy);
        let benches = Mutex::new(copies.into_iter().map(bench).collect());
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

    /// Start what most runs need, before it is known what there is to try. Without a command, for the
    /// tests it finds.
    pub fn prepare(&self, command: Option<&Command>) {
        let command = command.cloned().unwrap_or_else(|| self.vitest(None));
        for bench in self.benches.lock().unwrap().iter() {
            let (bench, command, share) = (bench.clone(), command.clone(), self.share());
            thread::spawn(move || bench.wait().and_then(|bench| bench.prepare(&command, &share)));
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
            self.pool.judge_each(&joining, &to_judge, &judge, &|trial| trial.variants.clone())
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
            return Err(Error::exit(format!("the command fails with every line in place:\n{}", tail(&before[failed].run.output))));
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
        at_once(benches, |bench| bench.before(command, &self.share(), benches.len() == 1))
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
        // Leaves room for runs that take longer than the first one.
        let most = (0.8 * budget * pace.runs as f64 / about).floor() - 1.0;
        let advice = match split(scope.to_try, |trial| trial.runs(), scope.batch, most) {
            Some(batches) => {
                let named: Vec<String> = batches.iter().map(|name| format!("--batch {name}")).collect();
                format!("run these one after another: {}", named.join(", "))
            }
            None => "name a command that runs only the tests for these lines, or raise it".to_owned(),
        };
        let (tried, about) = (count(pace.trials), seconds(about));
        Err(Error::exit(format!("{tried}, about {about}, over the budget of {}s; {advice}", budget / 1000.0)))
    }

    fn is_worth_another(&self, pace: &Pace, took: f64) -> bool {
        let are_few = (pace.at_a_time + 1) * self.shared.known.lock().unwrap().passing.len() <= *WORKERS;
        self.options.jobs.is_none() && pace.is_kept && pace.at_a_time > 1 && are_few && self.estimate(pace, took) > WORTH_ANOTHER
    }

    /// Try them with `tests`, and then what those do not notice with every other test that imports the
    /// file and runs the line.
    pub fn with_tests(&self, tests: &[String], trials: Trials, scope: &Scope) -> Result<()> {
        self.begin(trials, scope)?;
        if !tests.is_empty() {
            self.with(&self.vitest(Some(tests.to_vec())), trials, scope)?;
        }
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
        if let Some(budget) = self.options.budget.filter(|budget| !reach.is_complete || self.elapsed() + about > *budget) {
            let what = format!("with every test that imports {named}");
            let is_known = !related.is_empty() && reach.is_complete;
            let more = if is_known { format!("about {} more, ", seconds(about)) } else { String::new() };
            let long = format!("{more}over the budget of {}s", budget / 1000.0);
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
        self.pool.judge_each(&joining, &to_judge, &judge, &|trial| {
            untried.lock().unwrap().extend(trial.variants.iter().map(address));
            trial.variants.clone()
        })
    }

    /// The test files that import any of the files, or None when this Vitest cannot tell.
    fn importing(&self, files: &[String]) -> Result<Option<Vec<String>>> {
        let benches = self.open(self.jobs())?;
        let parts: Vec<_> = benches.iter().enumerate().collect();
        let found = at_once(&parts, |(index, bench)| bench.related(&self.vitest(None), files, (*index, benches.len()), &self.share()))?;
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
        let benches: Vec<_> = self.benches.lock().unwrap().iter().take(jobs).cloned().collect();
        let opened: Vec<_> = benches.iter().map(Task::wait).collect();
        opened.into_iter().collect()
    }

    /// One more bench, unless the command fails there.
    fn another(&self, command: &Command) -> Result<Option<Arc<Bench>>> {
        let first = Arc::clone(&self.first()?.copy);
        let bench = Self::bench(&self.shared, Task::spawn(move || first.another()));
        self.benches.lock().unwrap().push(bench.clone());
        let bench = bench.wait()?;
        let before = bench.before(command, &self.share(), false)?;
        Ok((before.run.status == Some(0)).then_some(bench))
    }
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
