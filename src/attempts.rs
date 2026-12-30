use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::thread;
use std::time::Instant;

use indexmap::IndexSet;

use crate::batch::{Batch, split};
use crate::bench::{Before, Bench, Command, Judged, Known, Probed, RunOptions, Shared};
use crate::child::Runner;
use crate::copy::Copy;
use crate::errors::{Error, Result, log};
use crate::queue::Queue;
use crate::related::{related_tests, without_e2e};
use crate::syntax::is_parsed;
use crate::task::{Task, at_once};
use crate::text::tail;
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

type Trials<'a> = &'a [Arc<Trial>];
type Judge<'a> = dyn Fn(&Bench, &Arc<Trial>) -> Result<Judged> + Sync + 'a;
type Next<'a> = dyn Fn(&Arc<Trial>) -> Vec<Arc<Trial>> + Sync + 'a;
/// A bench that joins the others when it is ready, or not at all.
type Joining = Task<Option<Arc<Bench>>>;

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
    started: Instant,
    broken: Mutex<Vec<String>>,
    /// What the type check said of each trial.
    worse: Mutex<HashMap<usize, bool>>,
    types: OnceLock<Arc<Types>>,
    jobs: AtomicUsize,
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
        });
        let jobs = AtomicUsize::new(copies.len());
        let bench = |copy| Self::bench(&shared, copy);
        let benches = Mutex::new(copies.into_iter().map(bench).collect());
        Self {
            options,
            shared,
            benches,
            started: Instant::now(),
            broken: Mutex::default(),
            worse: Mutex::default(),
            types: OnceLock::new(),
            jobs,
        }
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
                self.types.get().inspect(|types| types.close());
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
        let types = Arc::new(Types::new(Arc::clone(&self.shared.runner), Arc::clone(&self.first()?.copy), scope.changed)?);
        let files: IndexSet<&String> = trials.iter().filter(|trial| trial.runs() > 0).map(|trial| &trial.line.file).collect();
        self.types.get_or_init(|| types).prepare(files.into_iter().cloned().collect());
        Ok(())
    }

    fn with(&self, command: &Command, trials: Trials, scope: &Scope) -> Result<()> {
        let Options { timeout, budget, .. } = self.options;
        let runs: usize = trials.iter().map(|trial| trial.runs()).sum();
        let mut benches = self.open(self.jobs().min(runs))?;
        let before_all = |benches: &[Arc<Bench>]| at_once(benches, |bench| bench.before(command, &self.share()));
        let failure = |before: &[Before]| before.iter().position(|one| one.run.status != Some(0));
        let mut before = before_all(&benches)?;
        if failure(&before).is_some() && benches.len() > 1 {
            benches.truncate(1);
            self.jobs.store(1, Ordering::SeqCst);
            before = before_all(&benches)?;
            if failure(&before).is_none() {
                log("the command fails in several copies at once, so one at a time");
            }
        }
        if let Some(failed) = failure(&before) {
            return Err(Error::exit(format!("the command fails with every line in place:\n{}", tail(&before[failed].run.output))));
        }
        if command.tests.is_none() && before.iter().any(|one| one.run.ran == Some(0)) {
            let words = (command.words)(&benches[0].copy);
            let is_by_name = words.iter().any(|word| word.starts_with("-t") || word.starts_with("--testNamePattern"));
            let hint = if is_by_name { "; -t takes the names of a test with \" > \" between them since Vitest 5" } else { "" };
            return Err(Error::exit(format!("the command runs no test{hint}")));
        }

        let is_kept = before.iter().any(|one| one.kept);
        let longest = |before: &[Before]| before.iter().map(|one| one.took).fold(0.0, f64::max);
        let first = longest(&before);
        let at_a_time = benches.len();
        let estimate = |took: f64| {
            let known = self.shared.known.lock().unwrap();
            let is_sure = trials.iter().all(|trial| known.sure.contains(&trial.line.file));
            // What passes in a Vitest that stays runs again in a new one, unless that is sure to pass too.
            (took + if is_kept && !is_sure { PASSING_SHARE * STARTUP } else { 0.0 }) * runs as f64 / at_a_time as f64
        };
        let again: Task<Option<f64>> = Task::pending();
        let (prepared, another): (Joining, Joining) = (Task::pending(), Task::pending());
        let cost = Mutex::new(first);
        thread::scope(|threads| {
            if is_kept {
                threads.spawn(|| again.fill(|| benches[0].again(command, &each_of(trials), &self.share())));
            } else {
                again.fill(|| Ok(None));
            }
            let mut took = first;
            if budget.is_some_and(|budget| first + estimate(first) > budget) {
                // The first run in a new directory can build what later ones find in a cache, as Go's does.
                took = first.min(if is_kept { again.wait()?.unwrap_or(first) } else { longest(&before_all(&benches)?) });
            }
            if let Some(budget) = budget.filter(|budget| first + estimate(took) > *budget) {
                // Leaves room for runs that take longer than the first one.
                let most = (0.8 * budget * runs as f64 / estimate(took)).floor() - 1.0;
                let advice = match split(scope.to_try, |trial| trial.runs(), scope.batch, most) {
                    Some(batches) => {
                        let named: Vec<String> = batches.iter().map(|name| format!("--batch {name}")).collect();
                        format!("run these one after another: {}", named.join(", "))
                    }
                    None => "name a command that runs only the tests for these lines, or raise it".to_owned(),
                };
                let about = seconds(estimate(took));
                return Err(Error::exit(format!("{}, about {about}, over the budget of {}s; {advice}", count(trials), budget / 1000.0)));
            }

            let (again, prepared, another, cost, benches, estimate) = (&again, &prepared, &another, &cost, &benches, &estimate);
            threads.spawn(move || {
                prepared.fill(|| {
                    let took = took.min(again.wait()?.unwrap_or(took));
                    *cost.lock().unwrap() = took;
                    let at_once = if at_a_time > 1 { format!(", {at_a_time} at a time") } else { String::new() };
                    log(format!("trying {}, about {}{at_once}", count(trials), seconds(estimate(took))));
                    Ok(Some(Arc::clone(&benches[0])))
                });
                another.fill(|| {
                    prepared.wait()?;
                    let took = *cost.lock().unwrap();
                    let are_few = (at_a_time + 1) * self.shared.known.lock().unwrap().passing.len() <= *WORKERS;
                    let is_worth = self.options.jobs.is_none() && is_kept && at_a_time > 1 && are_few && estimate(took) > WORTH_ANOTHER;
                    if is_worth { self.another(command) } else { Ok(None) }
                });
            });
            let others = benches[1..].iter().map(|bench| Task::ready(Some(Arc::clone(bench))));
            let joining: Vec<Joining> = [prepared.clone()].into_iter().chain(others).chain([another.clone()]).collect();

            let judge = |bench: &Bench, trial: &Arc<Trial>| {
                let options = RunOptions {
                    cost: Some(*cost.lock().unwrap()),
                    timeout: Some(timeout.unwrap_or(first * 2.0 + 10_000.0)),
                    ..self.share()
                };
                bench.judge(trial, command, &options)
            };
            let to_judge: Vec<_> = trials
                .iter()
                .flat_map(|trial| if trial.verdict() == Verdict::Skipped { trial.variants.clone() } else { vec![Arc::clone(trial)] })
                .collect();
            self.each(&joining, &to_judge, &judge, &|trial| trial.variants.clone())
        })?;
        let broken = self.broken.lock().unwrap();
        if !broken.is_empty() {
            log(format!("not counted, the code does not build: {}", broken.join(", ")));
        }
        Ok(())
    }

    /// Try them with `tests`, and then what those do not notice with every other test that imports the
    /// file and runs the line.
    pub fn with_tests(&self, tests: &[String], trials: Trials, scope: &Scope) -> Result<()> {
        self.begin(trials, scope)?;
        if !tests.is_empty() {
            self.with(&self.vitest(Some(tests.to_vec())), trials, scope)?;
        }
        let is_open = |trial: &Arc<Trial>| match trial.verdict() {
            Verdict::Skipped => false,
            verdict => tests.is_empty() || verdict == Verdict::Survived,
        };
        let each: Vec<Arc<Trial>> = trials.iter().flat_map(|trial| [trial].into_iter().chain(&trial.variants)).cloned().collect();
        let open: Vec<&Arc<Trial>> = each.iter().filter(|trial| is_open(trial)).collect();
        let files: IndexSet<&String> = open.iter().map(|trial| &trial.line.file).filter(|name| is_parsed(name)).collect();
        let files: Vec<String> = files.into_iter().cloned().collect();
        let cannot_tell = |files: &str| Error::exit(format!("cannot tell which tests run {files}; name a command after --"));
        if let Some(other) = open.iter().find(|trial| tests.is_empty() && !files.contains(&trial.line.file)) {
            return Err(cannot_tell(&other.line.file));
        }
        if files.is_empty() {
            return Ok(());
        }

        let first = self.first()?;
        let importing = match first.related(&self.vitest(None), &files, &self.share())? {
            Some(known) => Some(known),
            None => related_tests(&self.shared.runner, &first.copy, &first.cwd, &files)?,
        };
        let named = files.join(", ");
        let Some(importing) = importing else {
            if tests.is_empty() {
                return Err(cannot_tell(&named));
            }
            log(format!("not tried with the other tests: this Vitest does not tell which import {named}"));
            return Ok(());
        };
        let related = without_e2e(importing);
        let found = if related.is_empty() { None } else { Some(self.reached(&files, &each, &related)?) };
        let tests_of = |trial: &Arc<Trial>| found.as_ref().map_or((false, Vec::new()), |found| found.tests_of(trial));
        let cost = |names: &[String]| found.as_ref().map_or(0.0, |found| found.cost(names));
        let others = |trial: &Arc<Trial>| -> Vec<String> { tests_of(trial).1.into_iter().filter(|name| !tests.contains(name)).collect() };

        let Options { timeout, budget, .. } = self.options;
        let benches = self.open(self.jobs().min(open.len()))?;
        let about = open.iter().map(|trial| cost(&others(trial))).sum::<f64>() / benches.len() as f64;
        let is_complete = found.as_ref().is_none_or(|found| found.is_complete);
        if let Some(budget) = budget.filter(|budget| !is_complete || self.elapsed() + about > *budget) {
            let what = format!("with every test that imports {named}");
            let more = if found.is_some() && is_complete { format!("about {} more, ", seconds(about)) } else { String::new() };
            let long = format!("{more}over the budget of {}s", budget / 1000.0);
            if tests.is_empty() {
                return Err(Error::exit(format!("{} {what}, {long}; name a command that tests them after --, or raise it", count(trials))));
            }
            log(format!("not tried {what}, {long}"));
            return Ok(());
        }
        if found.is_some() {
            let again = if tests.is_empty() { "" } else { "again " };
            log(format!("trying {} of them {again}with the tests that run them, about {}", open.len(), seconds(about)));
        }

        // The parts of a line that no test had noticed before, which no test has run with.
        let untried: Mutex<HashSet<usize>> = Mutex::default();
        let judge = |bench: &Bench, trial: &Arc<Trial>| {
            let (is_reached, reaching) = tests_of(trial);
            let is_untried = untried.lock().unwrap().contains(&address(trial));
            let names = if is_untried { reaching } else { others(trial) };
            if names.is_empty() {
                return Ok(Judged { uncovered: !is_reached, ..Judged::new(Verdict::Survived) });
            }
            let cost = cost(&names);
            // What one set of tests did not notice, the others seldom do.
            let is_likely_to_pass = !tests.is_empty() && !is_untried;
            let options =
                RunOptions { cost: Some(cost), is_likely_to_pass, timeout: Some(timeout.unwrap_or(cost * 3.0 + 10_000.0)), ..self.share() };
            let judged = bench.judge(trial, &self.vitest(Some(names)), &options)?;
            Ok(Judged { uncovered: judged.verdict == Verdict::Survived && !is_reached, ..judged })
        };
        let parts = |trial: &Arc<Trial>| trial.variants.iter().filter(|part| tests.is_empty() || is_open(part)).cloned().collect();
        let to_judge: Vec<_> =
            trials.iter().flat_map(|trial| if is_open(trial) { vec![Arc::clone(trial)] } else { parts(trial) }).collect();
        let joining: Vec<Joining> = benches.into_iter().map(|bench| Task::ready(Some(bench))).collect();
        self.each(&joining, &to_judge, &judge, &|trial| {
            untried.lock().unwrap().extend(trial.variants.iter().map(address));
            trial.variants.clone()
        })
    }

    /// Find which of the tests reach each trial, in a run that notes it.
    fn reached(&self, files: &[String], trials: Trials, related: &[String]) -> Result<Found> {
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
            Ok(run.and_then(std::result::Result::ok).map(|run| (tests.clone(), run)))
        })?;
        let is_complete = runs.iter().all(Option::is_some);
        let reports: Vec<(Vec<String>, Probed)> = runs.into_iter().flatten().collect();
        let took: HashMap<String, f64> = reports.iter().flat_map(|(_, run)| run.reply.took.clone()).collect();
        let failing: Vec<&str> =
            related.iter().filter(|name| reports.iter().any(|(_, run)| run.reply.failing.contains(name))).map(String::as_str).collect();
        if !failing.is_empty() {
            log(format!("left out, failing without a change: {}", failing.join(", ")));
        }
        let usable = related.iter().filter(|name| took.contains_key(*name) && !failing.contains(&name.as_str())).cloned().collect();
        let startup = if self.shared.keeps.load(Ordering::SeqCst) { 0.0 } else { STARTUP };
        let mut found = Found {
            is_complete,
            usable,
            took,
            startup,
            workers: self.share().workers.unwrap_or(*WORKERS),
            scale: 1.0,
            reports: Vec::new(),
        };
        // The report leaves out some of what it takes to load the test files.
        found.scale = reports.iter().map(|(tests, run)| run.ms / found.cost(tests).max(1.0)).fold(1.0, f64::max);
        found.reports = reports.into_iter().map(|(_, run)| run).collect();
        Ok(found)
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
        self.jobs.load(Ordering::SeqCst)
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
        let before = bench.before(command, &self.share())?;
        Ok((before.run.status == Some(0)).then_some(bench))
    }

    /// Judge the trials, each on the next bench that is free, and then the parts of each that a test
    /// needs: a line reported as a whole needs a test before its parts are worth trying. Each bench
    /// joins when it is ready.
    fn each(&self, joining: &[Joining], trials: Trials, judge: &Judge, parts_of: &Next) -> Result<()> {
        let or_skip = |trial: &Arc<Trial>, parts: &Next| {
            if trial.verdict() != Verdict::Survived {
                return parts(trial);
            }
            for part in &trial.variants {
                part.update(|outcome| outcome.verdict = Verdict::Skipped);
            }
            Vec::new()
        };
        let none = |_: &Arc<Trial>| Vec::new();
        self.pool(joining, trials, judge, &|trial| or_skip(trial, parts_of))?;
        let benches = joining.iter().map(Task::wait).collect::<Result<Vec<_>>>()?;
        at_once(&benches.into_iter().flatten().collect::<Vec<_>>(), |bench| bench.confirm())?;
        let doubtful: Vec<Arc<Trial>> = self.shared.known.lock().unwrap().afresh.values().cloned().collect();
        let own: HashSet<usize> = trials.iter().map(address).collect();
        let (lines, parts): (Vec<_>, Vec<_>) = doubtful.into_iter().partition(|trial| own.contains(&address(trial)));
        self.pool(joining, &lines, judge, &|trial| or_skip(trial, &none))?;
        let parts: Vec<_> = parts.into_iter().filter(|trial| trial.verdict() != Verdict::Skipped).collect();
        self.pool(joining, &parts, judge, &none)?;
        self.shared.known.lock().unwrap().afresh.clear();
        Ok(())
    }

    fn pool(&self, joining: &[Joining], trials: Trials, judge: &Judge, next: &Next) -> Result<()> {
        if trials.is_empty() {
            return Ok(());
        }
        let queue = &Queue::new(trials.iter().cloned());
        let (sender, checks) = channel::<(Arc<Trial>, Judged)>();
        let settle = move |trial: &Arc<Trial>, judged: Judged| -> Result<()> {
            self.settle(trial, judged)?;
            queue.done(next(trial));
            Ok(())
        };
        let work = move |joined: &Joining, sender: std::sync::mpsc::Sender<(Arc<Trial>, Judged)>| -> Result<()> {
            let Some(bench) = joined.wait()? else { return Ok(()) };
            while let Some(trial) = queue.take() {
                let judged = judge(&bench, &trial)?;
                if judged.verdict == Verdict::Survived {
                    // The bench goes on while the type check runs.
                    let _ = sender.send((trial, judged));
                } else {
                    settle(&trial, judged)?;
                }
            }
            Ok(())
        };
        thread::scope(|scope| {
            let mut threads: Vec<_> = joining
                .iter()
                .map(|joined| {
                    let sender = sender.clone();
                    scope.spawn(move || work(joined, sender).inspect_err(|_| queue.stop()))
                })
                .collect();
            drop(sender);
            threads.push(
                scope.spawn(move || checks.iter().try_for_each(|(trial, judged)| settle(&trial, judged)).inspect_err(|_| queue.stop())),
            );
            let results: Vec<_> =
                threads.into_iter().map(|thread| thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect();
            results.into_iter().collect()
        })
    }

    fn settle(&self, trial: &Arc<Trial>, judged: Judged) -> Result<()> {
        let is_worse = judged.verdict == Verdict::Survived && self.is_worse(trial)?;
        trial.update(|outcome| {
            outcome.verdict = if is_worse { Verdict::Types } else { judged.verdict };
            outcome.failed = judged.failed;
            outcome.uncovered |= judged.uncovered && !is_worse;
        });
        self.broken.lock().unwrap().extend(judged.broken);
        Ok(())
    }

    /// Whether the type check finds something wrong with it.
    fn is_worse(&self, trial: &Arc<Trial>) -> Result<bool> {
        if let Some(known) = self.worse.lock().unwrap().get(&address(trial)) {
            return Ok(*known);
        }
        let is_worse = self.types.get().map_or(Ok(false), |types| types.worsens(&trial.line.file, &trial.mutated()))?;
        self.worse.lock().unwrap().insert(address(trial), is_worse);
        Ok(is_worse)
    }
}

/// Which tests reach what, and how long they take.
struct Found {
    /// Whether it finished within the budget.
    is_complete: bool,
    /// The tests that pass without a change.
    usable: Vec<String>,
    took: HashMap<String, f64>,
    startup: f64,
    workers: usize,
    scale: f64,
    reports: Vec<Probed>,
}

impl Found {
    /// Whether a test reaches the trial, as far as can be told, and the tests that do.
    fn tests_of(&self, trial: &Arc<Trial>) -> (bool, Vec<String>) {
        let each: Option<Vec<&HashSet<String>>> = self.reports.iter().map(|run| run.reached.get(&address(trial))?.as_ref()).collect();
        let reaches = |name: &&String| each.as_ref().is_none_or(|each| each.iter().any(|names| names.contains(*name)));
        let is_reached = each.as_ref().is_none_or(|each| each.iter().any(|names| !names.is_empty()));
        (is_reached, self.usable.iter().filter(reaches).cloned().collect())
    }

    /// About how long a run of the tests takes.
    fn cost(&self, names: &[String]) -> f64 {
        if names.is_empty() {
            return 0.0;
        }
        let each = || names.iter().map(|name| self.took.get(name).copied().unwrap_or(0.0));
        (self.startup + each().fold(each().sum::<f64>() / self.workers as f64, f64::max)) * self.scale
    }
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
