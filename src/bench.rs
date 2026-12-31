use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use indexmap::{IndexMap, IndexSet};

use crate::build_error::build_error;
use crate::child::{Answer, Limits, Runner};
use crate::copy::{Copy, temporary_in};
use crate::describe::{short, summary};
use crate::errors::{Result, log};
use crate::kept_vitest::{KeptVitest, Reply, RunRequest, Start, vitest_arguments};
use crate::paths::{find_up, name_in, text};
use crate::probe::{Probe, probed};
use crate::text::{distinct, group_by, pattern};
use crate::trials::{Line, Trial, Verdict, address};
use crate::vitest::{Failure, read_run, reporting_to, run_vitest};

type Words = dyn Fn(&Path) -> Vec<String> + Send + Sync;

/// The words of a command in a copy, given by its directory, and test files to run with it, relative
/// to the root.
#[derive(Clone)]
pub struct Command {
    pub words: Arc<Words>,
    pub tests: Option<Vec<String>>,
}

/// What came of a trial.
#[derive(Default)]
pub struct Judged {
    pub verdict: Verdict,
    pub failed: Option<Vec<Failure>>,
    pub uncovered: bool,
    /// What the code does not build without or with.
    pub broken: Option<String>,
}

impl Judged {
    pub fn new(verdict: Verdict) -> Self {
        Self { verdict, ..Self::default() }
    }
}

#[derive(Clone, Default)]
pub struct RunOptions {
    /// In milliseconds, as all times here are.
    pub timeout: Option<f64>,
    /// How many share the machine.
    pub workers: Option<usize>,
    /// About how long a run takes without a change, once it is known.
    pub cost: Option<f64>,
    /// Whether it is likely to pass, and so to run twice where a Vitest that stays cannot tell for sure.
    pub is_likely_to_pass: bool,
    pub every_failure: bool,
}

/// What failed, and how many tests ran, are None where the command does not tell.
pub struct Run {
    pub status: Option<i32>,
    pub output: String,
    timed_out: bool,
    failed: Option<Vec<Failure>>,
    pub ran: Option<usize>,
}

pub struct Before {
    pub run: Run,
    pub took: f64,
    /// Whether it ran in a Vitest that stays.
    pub kept: bool,
}

struct Report {
    reply: Reply,
    ms: f64,
}

/// Which test files reach each trial, by its address, or None where that cannot be told.
pub type Reached = HashMap<usize, Option<HashSet<String>>>;

pub struct Probed {
    pub reply: Reply,
    pub ms: f64,
    pub reached: Reached,
}

/// What came of a run that can be stopped.
pub enum Ran<T> {
    Done(T),
    TimedOut,
    /// The command cannot run that way.
    Impossible,
}

impl<T> Ran<T> {
    pub fn done(self) -> Option<T> {
        match self {
            Self::Done(result) => Some(result),
            Self::TimedOut | Self::Impossible => None,
        }
    }
}

impl Ran<Report> {
    /// The report of a run in which nothing failed.
    fn passed(self) -> Option<Report> {
        self.done().filter(|report| report.reply.passed)
    }
}

/// What the benches of a run have in common.
pub struct Shared {
    pub runner: Arc<Runner>,
    /// Where to run, relative to the root of the copy.
    pub directory: PathBuf,
    pub is_vitest: bool,
    /// Whether a Vitest that stays gives the same results as a new one, as far as is known.
    pub keeps: AtomicBool,
    pub known: Mutex<Known>,
    /// How many copies to use at the same time.
    pub jobs: AtomicUsize,
    /// What runs tests while others do reads it, and what has to run alone writes it.
    pub turns: RwLock<()>,
}

/// A turn to run tests: alone, or while others do.
type Turn<'s> = (Option<RwLockWriteGuard<'s, ()>>, Option<RwLockReadGuard<'s, ()>>);

impl Shared {
    pub fn jobs(&self) -> usize {
        self.jobs.load(Ordering::SeqCst)
    }

    /// Use one copy at a time from now on, since the tests fail while another copy runs them, such as
    /// when they need the same port.
    pub fn clash(&self) {
        if self.jobs.swap(1, Ordering::SeqCst) > 1 {
            log("the command fails in several copies at once, so one at a time");
        }
    }

    fn turn(&self) -> Turn<'_> {
        if self.jobs() > 1 {
            let among_others = self.turns.read().unwrap();
            if self.jobs() > 1 {
                return (None, Some(among_others));
            }
        }
        (Some(self.turns.write().unwrap()), None)
    }
}

#[derive(Default)]
pub struct Known {
    /// The files whose changes a Vitest that stays has shown to see, and which nothing but the tests loads.
    pub sure: HashSet<String>,
    /// The test files that pass in a Vitest that stays, without a change.
    pub passing: HashSet<String>,
    /// The trials to run in a new Vitest, since nothing shows that their tests still passed in the one
    /// that noticed them.
    pub afresh: IndexMap<usize, Arc<Trial>>,
    /// The test files that reach each trial, by its address, in the runs that noted it.
    pub reached: Reached,
    /// The trials that something noticed while other copies ran tests too.
    pub among_others: IndexMap<usize, Arc<Trial>>,
}

impl Known {
    /// Which test files noticed the trial, if none of them reaches it. Then it can be another copy that
    /// made them fail.
    pub fn noticed_from_afar(&self, trial: &Arc<Trial>) -> Option<BTreeSet<String>> {
        let reaching = self.reached.get(&address(trial))?.as_ref()?;
        let failed = noticed_by(trial);
        (!failed.is_empty() && failed.is_disjoint(&reaching.iter().cloned().collect())).then_some(failed)
    }
}

/// The test files that fail with the change.
pub fn noticed_by(trial: &Trial) -> BTreeSet<String> {
    trial.tried().outcome.failed.into_iter().flatten().map(|failure| failure.file).collect()
}

/// How long a run may take to be tried in a Vitest that stays when what passes there has to run again
/// in a new one. That saves about half a second a run.
const WORTH_KEEPING: f64 = 3000.0;

pattern! {
    TIMED_OUT = r"timed out in \d+ms";
}

fn ran_out_of_time(failed: &[Failure]) -> bool {
    !failed.is_empty() && failed.iter().all(|failure| TIMED_OUT.is_match(&failure.message))
}

fn ms_since(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

fn duration(ms: f64) -> Duration {
    Duration::try_from_secs_f64(ms / 1000.0).unwrap_or(Duration::MAX)
}

/// What a run in a new process says of the trial.
fn judged_by(run: Run, trial: &Trial) -> Judged {
    if run.timed_out {
        return Judged::new(Verdict::Timeout);
    }
    if run.status == Some(0) {
        return Judged::new(Verdict::Survived);
    }
    if let Some(error) = build_error(&run.output) {
        let Line { file, line, change, .. } = &trial.line;
        let change = change.as_ref().map(|change| format!(" {}", summary(change))).unwrap_or_default();
        let broken = Some(format!("{file}:{line}{change} ({})", short(error)));
        return Judged { broken, ..Judged::new(Verdict::Skipped) };
    }
    Judged { failed: run.failed, ..Judged::new(Verdict::Killed) }
}

/// What a Vitest that stays noticed, and with which test files, unless those passed in it later.
struct Noticed {
    trial: Arc<Trial>,
    tests: Vec<String>,
    command: Command,
    options: RunOptions,
}

#[derive(Default)]
struct State {
    /// The Vitest that stays, with its arguments.
    kept: Option<(Vec<String>, KeptVitest)>,
    /// The files written since it ran last.
    written: IndexSet<String>,
    noticed: Vec<Noticed>,
    is_closed: bool,
}

impl State {
    fn close_kept(&mut self) {
        if let Some((_, vitest)) = self.kept.take() {
            vitest.close();
        }
    }
}

/// The trials in a file, with the calls that note which tests reach them, unless it does not parse.
struct Probing<'a> {
    file: &'a str,
    trials: Vec<&'a Arc<Trial>>,
    text: String,
    probe: Option<Probe>,
}

/// A copy to try things in, one at a time.
pub struct Bench {
    pub copy: Arc<Copy>,
    pub cwd: PathBuf,
    shared: Arc<Shared>,
    env: Vec<(String, String)>,
    state: Mutex<State>,
}

impl Bench {
    pub fn new(copy: Arc<Copy>, shared: Arc<Shared>) -> Result<Self> {
        // Another command can need what it built before to be fast.
        if shared.is_vitest {
            copy.record()?;
        }
        let cwd = copy.dir.join(&shared.directory);
        let bin = find_up(&cwd, "node_modules/.bin");
        let env = bin.map(|bin| ("PATH".to_owned(), format!("{}:{}", bin.display(), env::var("PATH").unwrap_or_default())));
        let env = env.into_iter().chain([temporary_in(&copy.dir)]).collect();
        Ok(Self { copy, cwd, shared, env, state: Mutex::default() })
    }

    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.is_closed = true;
        state.close_kept();
    }

    /// Start the Vitest that stays, if the command can run in one, before there is something to run.
    pub fn prepare(&self, command: &Command, options: &RunOptions) -> Result<()> {
        self.open(&mut self.state.lock().unwrap(), command, options).map(drop)
    }

    /// Run the command without a change, and tell how long that takes. Unless it is alone, it does not
    /// find out whether it fails because the Vitest stays.
    pub fn before(&self, command: &Command, options: &RunOptions, is_alone: bool) -> Result<Before> {
        let mut state = self.state.lock().unwrap();
        let kept = self.run_kept(&mut state, command, options)?;
        let could_keep = !matches!(kept, Ran::Impossible);
        if let Some(Report { reply, ms }) = kept.passed() {
            self.shared.known.lock().unwrap().passing.extend(reply.took.into_keys());
            let run = Run { status: Some(0), output: String::new(), timed_out: false, failed: Some(Vec::new()), ran: Some(reply.ran) };
            return Ok(Before { run, took: ms, kept: true });
        }
        if could_keep && !is_alone {
            let run = Run { status: None, output: String::new(), timed_out: false, failed: None, ran: None };
            return Ok(Before { run, took: 0.0, kept: true });
        }
        let started = Instant::now();
        let run = self.run(&mut state, command, options)?;
        if could_keep && run.status == Some(0) {
            self.keep_no_more(&mut state);
        }
        Ok(Before { run, took: ms_since(started), kept: false })
    }

    /// Run it once more in the Vitest that stays, which shows whether it can stay, and whether it sees
    /// changes to the files of the trials. Returns how long that took.
    pub fn again(&self, command: &Command, trials: &[Arc<Trial>], options: &RunOptions) -> Result<Option<f64>> {
        let turn = self.shared.turn();
        if let Some(probed) = self.probe(command, trials, options)?.done().filter(|probed| probed.reply.passed) {
            return Ok(Some(probed.ms));
        }
        let mut state = self.state.lock().unwrap();
        if let Some(plain) = self.run_kept(&mut state, command, options)?.passed() {
            return Ok(Some(plain.ms));
        }
        drop(turn);
        self.alone(&mut state, command, options)
    }

    /// Run the command again without a change after it failed that way in the Vitest that stays, now
    /// while no other copy runs tests. When it fails again, that Vitest cannot stay. Returns how long
    /// it took otherwise.
    fn alone(&self, state: &mut State, command: &Command, options: &RunOptions) -> Result<Option<f64>> {
        if self.shared.jobs() > 1 {
            let _turn = self.shared.turns.write().unwrap();
            if let Some(passed) = self.run_kept(state, command, options)?.passed() {
                self.shared.clash();
                return Ok(Some(passed.ms));
            }
        }
        self.keep_no_more(state);
        Ok(None)
    }

    /// The test files of a part that import any of the files, or None when this Vitest cannot tell.
    pub fn related(&self, command: &Command, files: &[String], part: (usize, usize), options: &RunOptions) -> Result<Option<Vec<String>>> {
        let mut state = self.state.lock().unwrap();
        self.open(&mut state, command, options)?.map_or(Ok(None), |vitest| vitest.related(files, part))
    }

    /// Run the command without a change, apart from calls in the files of the trials that note which
    /// tests reach them. It is impossible when it names no test files and cannot run in a Vitest that
    /// stays.
    pub fn probe(&self, command: &Command, trials: &[Arc<Trial>], options: &RunOptions) -> Result<Ran<Probed>> {
        let mut state = self.state.lock().unwrap();
        let out = self.copy.dir.join(".git/karaburi-reached");
        let files = group_by(trials, |trial| trial.line.file.as_str()).into_iter().map(|(file, trials)| {
            let text = self.copy.read(file)?;
            let probe = probed(file, &text, &trials.iter().map(|trial| trial.at).collect::<Vec<_>>(), &out);
            Ok(Probing { file, trials, text, probe })
        });
        let files = files.collect::<Result<Vec<_>>>()?;
        let probed = self.run_probes(&mut state, &files, command, options);
        for Probing { file, text, .. } in &files {
            self.write(&mut state, file, text)?;
        }
        let _ = fs::remove_file(out);
        probed
    }

    /// Leaves the calls in the files.
    fn run_probes(&self, state: &mut State, files: &[Probing], command: &Command, options: &RunOptions) -> Result<Ran<Probed>> {
        for Probing { file, probe, .. } in files {
            if let Some(probe) = probe {
                self.write(state, file, &probe.text)?;
            }
        }
        let ran = match self.run_kept(state, command, options)? {
            Ran::Impossible => self.report(command, options)?,
            ran => ran,
        };
        let Report { reply, ms } = match ran {
            Ran::Done(report) => report,
            Ran::TimedOut => return Ok(Ran::TimedOut),
            Ran::Impossible => return Ok(Ran::Impossible),
        };
        let mut known = self.shared.known.lock().unwrap();
        if reply.repeats {
            known.passing.extend(reply.took.keys().filter(|name| !reply.failing.contains(name)).cloned());
        }
        let mut reached = Reached::new();
        for Probing { file, trials, probe, .. } in files {
            if reply.repeats && probe.as_ref().is_some_and(Probe::loaded) {
                known.sure.insert((*file).to_owned());
            }
            let by_trial = probe.as_ref().map_or_else(|| vec![None; trials.len()], Probe::reached);
            let names = |tests: HashSet<String>| tests.iter().map(|test| name_in(&self.copy.dir, test)).collect();
            reached.extend(trials.iter().zip(by_trial).map(|(trial, tests)| (address(trial), tests.map(names))));
        }
        for (trial, tests) in &reached {
            let before = known.reached.entry(*trial).or_insert_with(|| Some(HashSet::new()));
            *before = before.take().zip(tests.clone()).map(|(before, tests)| &before | &tests);
        }
        Ok(Ran::Done(Probed { reply, ms, reached }))
    }

    /// What the tests say of the trial.
    pub fn judge(&self, trial: &Arc<Trial>, command: &Command, options: &RunOptions) -> Result<Judged> {
        let mut state = self.state.lock().unwrap();
        let (alone, _among_others) = self.shared.turn();
        let file = &trial.line.file;
        let text = self.copy.read(file)?;
        let mutated = trial.mutated();
        self.write(&mut state, file, &mutated)?;
        let judged = self.judge_written(&mut state, trial, (&text, &mutated), command, options);
        self.write(&mut state, file, &text)?;
        if alone.is_none() && judged.as_ref().is_ok_and(|judged| matches!(judged.verdict, Verdict::Killed | Verdict::Timeout)) {
            self.shared.known.lock().unwrap().among_others.insert(address(trial), Arc::clone(trial));
        }
        judged
    }

    /// `texts` are the ones of the file without and with the change.
    fn judge_written(
        &self,
        state: &mut State,
        trial: &Arc<Trial>,
        texts: (&str, &str),
        command: &Command,
        options: &RunOptions,
    ) -> Result<Judged> {
        let file = &trial.line.file;
        let kept = if self.is_for_kept(trial, options) { self.run_kept(state, command, options)? } else { Ran::Impossible };
        let kept = match kept {
            Ran::Done(report) => Some(report.reply),
            Ran::TimedOut => return Ok(Judged::new(Verdict::Timeout)),
            Ran::Impossible => None,
        };
        // Otherwise a new Vitest can notice more, such as a change to what the config loads.
        if kept.as_ref().is_some_and(|kept| kept.passed && kept.repeats) && self.shared.known.lock().unwrap().sure.contains(file) {
            return Ok(Judged::new(Verdict::Survived));
        }
        let is_time_out = kept.as_ref().is_some_and(|kept| ran_out_of_time(&kept.failed));
        if let Some(kept) = kept
            && !kept.passed
            && !is_time_out
            && self.passes(state, &kept.failing, file, texts, command, options)?
        {
            state.noticed.push(Noticed {
                trial: Arc::clone(trial),
                tests: kept.failing,
                command: command.clone(),
                options: options.clone(),
            });
            if kept.repeats {
                self.shared.known.lock().unwrap().sure.insert(file.clone());
            }
            return Ok(Judged { failed: Some(kept.failed), ..Judged::new(Verdict::Killed) });
        }
        let mut run = self.run(state, command, options)?;
        // A test under load can run out of time once.
        if !is_time_out && run.failed.as_deref().is_some_and(ran_out_of_time) {
            run = self.run(state, command, options)?;
        }
        Ok(judged_by(run, trial))
    }

    /// Whether to run the tests for the trial in the Vitest that stays first. One to judge afresh is
    /// so only once.
    fn is_for_kept(&self, trial: &Arc<Trial>, options: &RunOptions) -> bool {
        let mut known = self.shared.known.lock().unwrap();
        let is_afresh = known.afresh.shift_remove(&address(trial)).is_some();
        let is_sure = known.sure.contains(&trial.line.file);
        !is_afresh && (is_sure || (!options.is_likely_to_pass && options.cost.unwrap_or(0.0) < WORTH_KEEPING))
    }

    /// Make sure that what the Vitest that stays noticed is not due to an earlier run in it: its tests
    /// still pass without a change. Otherwise, those trials are to be judged again, without it.
    pub fn confirm(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let Some(last) = state.noticed.last() else { return Ok(()) };
        let tests = distinct(state.noticed.iter().flat_map(|one| &one.tests));
        let command = Command { tests: Some(tests), ..last.command.clone() };
        let options = last.options.clone();
        let turn = self.shared.turn();
        let passed = self.run_kept(&mut state, &command, &options)?.passed();
        drop(turn);
        if passed.is_none() {
            self.alone(&mut state, &command, &options)?;
        }
        Ok(())
    }

    fn write(&self, state: &mut State, name: &str, text: &str) -> Result<()> {
        self.copy.write(name, text, self.shared.is_vitest)?;
        state.written.insert(name.to_owned());
        Ok(())
    }

    /// Undo what the tests did to the files, so that each run starts with the same ones.
    fn restore(&self, state: &mut State) -> Result<()> {
        state.written.extend(self.copy.restore()?);
        Ok(())
    }

    fn doubt_noticed(&self, state: &mut State) {
        let doubtful = state.noticed.drain(..).map(|one| (address(&one.trial), one.trial));
        self.shared.known.lock().unwrap().afresh.extend(doubtful);
    }

    /// Whether the test files pass in the Vitest that stays without the change, which it puts back.
    fn passes(
        &self,
        state: &mut State,
        tests: &[String],
        file: &str,
        (text, mutated): (&str, &str),
        command: &Command,
        options: &RunOptions,
    ) -> Result<bool> {
        if tests.is_empty() {
            return Ok(false);
        }
        let unknown: Vec<String> = {
            let known = self.shared.known.lock().unwrap();
            tests.iter().filter(|name| !known.passing.contains(*name)).cloned().collect()
        };
        if unknown.is_empty() {
            return Ok(true);
        }
        self.write(state, file, text)?;
        let kept = self.run_kept(state, &Command { tests: Some(unknown.clone()), ..command.clone() }, options)?;
        let is_done = matches!(kept, Ran::Done(_));
        if kept.passed().is_some() {
            self.shared.known.lock().unwrap().passing.extend(unknown);
            return Ok(true);
        }
        if is_done {
            self.keep_no_more(state);
        }
        self.write(state, file, mutated)?;
        Ok(false)
    }

    fn keep_no_more(&self, state: &mut State) {
        if self.shared.keeps.swap(false, Ordering::SeqCst) {
            log("starting Vitest for each run, since the tests fail in one that keeps running");
        }
        self.doubt_noticed(state);
        state.close_kept();
    }

    /// None when the command cannot run in a Vitest that stays.
    fn open<'s>(&self, state: &'s mut State, command: &Command, options: &RunOptions) -> Result<Option<&'s KeptVitest>> {
        let keeps = self.shared.keeps.load(Ordering::SeqCst) && !state.is_closed;
        let Some(args) = keeps.then(|| vitest_arguments(&self.words(command, options.workers))).flatten() else { return Ok(None) };
        if state.kept.as_ref().is_some_and(|(own, _)| *own != args) {
            state.close_kept();
        }
        if state.kept.is_none() {
            state.written.clear();
            let start = Start { root: &self.copy.dir, cwd: &self.cwd, like: &self.cwd, env: &self.env, report: None, args: &args };
            let vitest = KeptVitest::load(&self.shared.runner, &start)?;
            vitest.open();
            state.kept = Some((args, vitest));
        }
        Ok(state.kept.as_ref().map(|(_, vitest)| vitest))
    }

    /// Run the test files in a new Vitest, which is impossible for a command that names none.
    fn report(&self, command: &Command, options: &RunOptions) -> Result<Ran<Report>> {
        let Some(tests) = &command.tests else { return Ok(Ran::Impossible) };
        let started = Instant::now();
        let args: Vec<String> = options.workers.map(|workers| format!("--maxWorkers={workers}")).into_iter().collect();
        let report = run_vitest(
            &self.shared.runner,
            &self.copy.dir,
            &self.cwd,
            tests,
            &args,
            Limits { time: options.timeout.map(duration), cpu: None },
        )?;
        let ms = ms_since(started);
        self.copy.restore()?;
        let Some(report) = report else { return Ok(Ran::TimedOut) };
        let reply = Reply {
            passed: report.failed.is_empty(),
            took: report.took,
            failing: report.failed.into_iter().collect(),
            failed: Vec::new(),
            ran: report.tests.len(),
            repeats: false,
            hidden: false,
        };
        Ok(Ran::Done(Report { reply, ms }))
    }

    fn run_kept(&self, state: &mut State, command: &Command, options: &RunOptions) -> Result<Ran<Report>> {
        if self.open(state, command, options)?.is_none() {
            return Ok(Ran::Impossible);
        }
        let changed = state.written.drain(..).collect();
        let request = RunRequest { changed, tests: command.tests.clone(), every_failure: options.every_failure, ..RunRequest::default() };
        let limits = Limits { time: options.timeout.map(duration), cpu: self.cpu_limit(command, options).map(duration) };
        let Some((_, vitest)) = &state.kept else { return Ok(Ran::Impossible) };
        let started = Instant::now();
        let answer = vitest.run(&request, limits)?;
        let ms = ms_since(started);
        self.restore(state)?;
        match answer {
            Answer::Reply(reply) => {
                if reply.passed {
                    state.noticed.retain(|one| !one.tests.iter().all(|name| reply.took.contains_key(name)));
                }
                Ok(Ran::Done(Report { reply, ms }))
            }
            stopped => {
                state.kept = None;
                self.doubt_noticed(state);
                if matches!(stopped, Answer::Timeout) {
                    return Ok(Ran::TimedOut);
                }
                self.shared.keeps.store(false, Ordering::SeqCst);
                Ok(Ran::Impossible)
            }
        }
    }

    /// What is far over what the test files compute without a change, which a loop without an end soon is.
    fn cpu_limit(&self, command: &Command, options: &RunOptions) -> Option<f64> {
        let files = command.tests.as_ref().map_or_else(|| self.shared.known.lock().unwrap().passing.len(), Vec::len);
        options.cost.map(|cost| 3000.0 + 3.0 * cost * options.workers.unwrap_or(usize::MAX).min(files) as f64)
    }

    /// The words of the command, with a share of the workers for Vitest.
    fn words(&self, command: &Command, workers: Option<usize>) -> Vec<String> {
        let mut words = (command.words)(&self.copy.dir);
        let is_shared = reporting_to("", &words).is_some() && !words.iter().any(|word| word.starts_with("--maxWorkers"));
        words.extend(workers.filter(|_| is_shared).map(|workers| format!("--maxWorkers={workers}")));
        words
    }

    fn run(&self, state: &mut State, command: &Command, options: &RunOptions) -> Result<Run> {
        let report = self.copy.dir.join(".git/karaburi-report.json");
        let _ = fs::remove_file(&report);
        let mut words = self.words(command, options.workers);
        words.extend(command.tests.iter().flatten().map(|name| text(&self.copy.dir.join(name))));
        let reporting = reporting_to(&text(&report), &words);
        let is_reporting = reporting.is_some();
        let words = reporting.unwrap_or(words);
        let run = self.shared.runner.run(
            OsStr::new(&words[0]),
            &words[1..],
            &self.cwd,
            &self.env,
            Limits { time: options.timeout.map(duration), cpu: None },
        )?;
        self.restore(state)?;
        let read = if is_reporting { read_run(&report, &self.copy.dir)? } else { None };
        let (failed, ran) = read.unzip();
        Ok(Run { status: run.status, output: run.output, timed_out: run.timed_out, failed, ran })
    }
}
