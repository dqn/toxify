use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use indexmap::{IndexMap, IndexSet};

use crate::build_error::build_error;
use crate::child::{Answer, Limits, Runner};
use crate::copy::Copy;
use crate::describe::{short, summary};
use crate::directories::temporary_in;
use crate::errors::{Result, log};
use crate::kept_vitest::{KeptVitest, Pace, Reply, RunRequest, Start, Sweep, vitest_arguments};
use crate::memory::{Memory, Recalled};
use crate::paths::{directory_in, find_up, name_in, text};
use crate::probe::{Probe, probed};
use crate::sweep::{self, Load, Notes, Pair, Plan, Spread, Swept, Task, Usual, together};
use crate::switched::switched;
use crate::syntax::is_parsed;
use crate::text::{distinct, group_by};
use crate::trials::{Line, Trial, Verdict, address};
use crate::typecheck::is_config;
use crate::uses::Uses;
use crate::vitest::{Failure, WORKERS, ran_out_of_time, read_run, reporting_to, run_vitest};

type Words = dyn Fn(&Path) -> Vec<String> + Send + Sync;

/// The words of a command in a copy, given by its directory, and test files to run with it, relative
/// to the root.
#[derive(Clone)]
pub struct Command {
    pub words: Arc<Words>,
    pub tests: Option<Vec<String>>,
}

impl Command {
    fn without(&self, tests: &[String]) -> Self {
        let others = self.tests.as_ref().map(|own| own.iter().filter(|name| !tests.contains(name)).cloned().collect());
        Self { words: Arc::clone(&self.words), tests: others }
    }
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
    pub timed_out: bool,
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
    /// What earlier runs found, once a bench has asked for it.
    pub memory: OnceLock<Option<Memory>>,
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
    /// The trials, by their addresses, that Vite cannot read.
    pub unread: HashSet<usize>,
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

/// How many times to start over without the changes with which a test does not end. Each time takes some
/// seconds, which is little next to trying all that is left by itself.
const MOST_STARTS: usize = 20;

/// With how many changes on a test file loads at most. With more of them, it is more likely to fail for how
/// they go together.
const MOST_SHARED: usize = 8;

/// From how many milliseconds on a test file takes so much longer than the start of a worker that it is not worth
/// it to first load it in one that stays, where its slow tests are left out: what passes there is to load once more.
const LASTING: f64 = 1000.0;

/// How many workers load a test file at once to see whether it fails beside itself.
const BESIDE: usize = 4;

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

/// The files that have the code of every trial in them, with the place of each trial.
struct Switching {
    places: Vec<Option<usize>>,
    /// The places that are each for a file as a whole, with that file.
    whole: Vec<(usize, String)>,
    files: Vec<SwitchedFile>,
}

impl Switching {
    /// Whether nothing can turn on the trial, counted from 0, in the file that has the code of all of them.
    fn is_whole(&self, index: usize) -> bool {
        self.places[index].is_some_and(|place| self.whole.iter().any(|(whole, _)| *whole == place))
    }
}

struct SwitchedFile {
    file: String,
    /// What it is otherwise.
    text: String,
    places: Vec<usize>,
}

/// The changes that can be turned on, by a name that later runs know them by, with the place of each.
fn placed(trials: &[Arc<Trial>], places: &[Option<usize>]) -> Vec<(String, usize)> {
    let of = |(trial, place): (&Arc<Trial>, &Option<usize>)| Some((format!("{}:{}", trial.line.file, trial.line.id), (*place)?));
    trials.iter().zip(places).filter_map(of).collect()
}

/// How the workers of a run go about its test files.
#[derive(Clone, Copy, Debug)]
enum Way {
    /// Those that have nothing left to do join others.
    Together,
    /// One runs each.
    Apart,
    /// Many share the tests of each, where each of them loads the file with a change on from the start.
    Spread,
}

/// The changes to try one after another, and what need not run for that.
struct Sweeping<'a> {
    plan: &'a Plan,
    switching: &'a Switching,
    trials: &'a [Arc<Trial>],
    recalled: &'a Recalled,
}

/// What test files load with that `swept` is not sure of.
struct Loading<'a> {
    plan: Plan,
    trials: &'a [Arc<Trial>],
    switching: &'a Switching,
    command: &'a Command,
    swept: &'a Swept,
    options: &'a RunOptions,
    /// The trials, counted from 0, and the test files that passed with each of them, but which do not count
    /// until they load in a new worker.
    passed: HashSet<(usize, String)>,
    reloaded: &'a mut Reloaded,
    /// Whether to run every test of a file, also the ones that do not reach the trial.
    is_whole: bool,
}

impl Loading<'_> {
    /// Whether the test file takes so much longer than the start of a worker that only its own time counts.
    fn is_lasting(&self, name: &str) -> bool {
        self.swept.took.get(name).is_some_and(|took| *took >= LASTING)
    }

    /// The tests of the file to leave out with all of the trials on, which are counted from 1.
    fn spare(&self, ids: &[usize], name: &str) -> HashSet<String> {
        let of = |id: &usize| self.swept.spare.get(&(address(&self.trials[id - 1]), name.to_owned())).cloned().unwrap_or_default();
        let all = ids.iter().filter(|_| !self.is_whole).map(of);
        all.reduce(|one, other| &one & &other).unwrap_or_default()
    }
}

/// The changes and test files to load with them, where `may_share` tells for which of them others can be on
/// at the same time. Those files come first whose tests reach the most.
fn pairs_of(
    found: &[sweep::Noticed],
    places: &[Option<usize>],
    reached: &HashMap<String, usize>,
    may_share: &dyn Fn(usize, &str) -> bool,
) -> Vec<Pair> {
    let mut alone: Vec<(usize, Pair)> = Vec::new();
    // For each file, changes of other places at once.
    let mut shared: IndexMap<String, Vec<Vec<usize>>> = IndexMap::new();
    for (index, noticed) in found.iter().enumerate() {
        let sweep::Noticed::Unsure(tests) = noticed else { continue };
        let mut tests = tests.clone();
        tests.sort_by_key(|name| Reverse(reached.get(name).copied().unwrap_or(0)));
        for (rank, name) in tests.into_iter().enumerate() {
            if !may_share(index, &name) {
                alone.push((rank, (vec![index + 1], name)));
                continue;
            }
            let groups = shared.entry(name).or_default();
            match groups.iter_mut().find(|ids| ids.len() < MOST_SHARED && ids.iter().all(|id| places[id - 1] != places[index])) {
                Some(ids) => ids.push(index + 1),
                None => groups.push(vec![index + 1]),
            }
        }
    }
    alone.sort_by_key(|(rank, _)| *rank);
    let shared = shared.into_iter().flat_map(|(name, groups)| groups.into_iter().map(move |ids| (ids, name.clone())));
    shared.chain(alone.into_iter().map(|(_, pair)| pair)).collect()
}

/// The test files that use some code with how many modules each is away, and the files that none of them uses.
pub type Users = (BTreeMap<String, usize>, HashSet<String>);

/// What loading the test files again and again in the same workers told.
#[derive(Default)]
pub struct Reloaded {
    /// The addresses of the trials, and the test files that passed with them.
    passed: HashSet<(usize, String)>,
    /// What is usual for the files.
    usual: HashMap<String, Usual>,
}

/// What to load the test files for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Loads {
    /// To learn what they notice, in workers that stay.
    Staying,
    /// To make sure of the rest, in new ones.
    New,
    Both,
}

/// What the modules of the copy use of each other.
struct Modules {
    uses: Uses,
    /// The file of each module, given with a file that asks for it, where that is one of the repository.
    resolved: HashMap<(String, String), Option<String>>,
}

/// A copy to try things in, one at a time.
pub struct Bench {
    pub copy: Arc<Copy>,
    pub cwd: PathBuf,
    shared: Arc<Shared>,
    env: Vec<(String, String)>,
    state: Mutex<State>,
    modules: Mutex<Option<Modules>>,
}

impl Bench {
    pub fn new(copy: Arc<Copy>, shared: Arc<Shared>) -> Result<Self> {
        // Another command can need what it built before to be fast.
        if shared.is_vitest {
            copy.record()?;
        }
        let cwd = directory_in(&copy.dir, &shared.directory);
        // The commands of the directory come before those of the ones above, as a package manager has them.
        let bins = cwd.ancestors().take_while(|above| above.starts_with(&copy.dir)).map(|above| above.join("node_modules/.bin"));
        let bins: Vec<String> = bins.filter(|bin| bin.exists()).map(|bin| text(&bin)).collect();
        let path = || format!("{}:{}", bins.join(":"), env::var_os("PATH").unwrap_or_default().display());
        let env = (!bins.is_empty()).then(|| ("PATH".to_owned(), path())).into_iter().chain([temporary_in(&copy.dir)]).collect();
        Ok(Self { copy, cwd, shared, env, state: Mutex::default(), modules: Mutex::default() })
    }

    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.is_closed = true;
        state.close_kept();
    }

    /// Start the Vitest that stays, if the command can run in one, before there is something to run.
    pub fn prepare(&self, command: &Command) -> Result<()> {
        self.open(&mut self.state.lock().unwrap(), command).map(drop)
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
    pub fn related(&self, command: &Command, files: &[String], part: (usize, usize)) -> Result<Option<Vec<String>>> {
        let mut state = self.state.lock().unwrap();
        self.open(&mut state, command)?.map_or(Ok(None), |vitest| vitest.related(files, part))
    }

    /// Read the modules of the copy, before it is known what of them changes.
    pub fn read_modules(&self) -> Result<()> {
        self.modules_in(&mut self.modules.lock().unwrap()).map(drop)
    }

    fn modules_in<'m>(&self, modules: &'m mut Option<Modules>) -> Result<&'m mut Modules> {
        Ok(match modules {
            Some(modules) => modules,
            None => {
                let tracked = self.copy.git.names(&["ls-files", "-z"])?;
                let uses = Uses::read(&self.copy.dir, &tracked.into_iter().filter(|name| is_parsed(name)).collect::<Vec<_>>());
                modules.insert(Modules { uses, resolved: HashMap::new() })
            }
        })
    }

    /// The test files that use the code of any of the trials, going by the names in the modules, each with
    /// how many modules it is away, and the files of the trials that none of them uses. None when that cannot
    /// be told.
    pub fn using(&self, command: &Command, trials: &[Arc<Trial>]) -> Result<Option<Users>> {
        let mut modules = self.modules.lock().unwrap();
        let Modules { uses, resolved } = self.modules_in(&mut modules)?;
        let mut state = self.state.lock().unwrap();
        let Some(vitest) = self.open(&mut state, command)? else { return Ok(None) };
        let root = &self.copy.dir;
        loop {
            // A module that a package has a name for is the same from everywhere in the package.
            let wanted: Vec<_> = uses.to_resolve().into_iter().filter(|module| !resolved.contains_key(module)).collect();
            let directories: HashSet<&Path> = wanted.iter().filter_map(|(_, from)| Path::new(from).parent()).collect();
            let packages: HashMap<_, _> =
                directories.into_iter().map(|directory| (directory, find_up(&root.join(directory), "package.json"))).collect();
            let package_of = |from: &str| Path::new(from).parent().and_then(|directory| packages.get(directory).cloned().flatten());
            let alike = group_by(wanted.iter().cloned(), |(name, from)| (name.clone(), package_of(from)));
            if alike.is_empty() {
                break;
            }
            let modules: Vec<_> = alike.values().map(|same| same[0].clone()).collect();
            let Some(files) = vitest.resolve(&modules)? else { return Ok(None) };
            for (same, file) in alike.into_values().zip(files) {
                resolved.extend(same.into_iter().map(|module| (module, file.clone())));
            }
            // What Git ignores can use the code too, such as generated files.
            uses.add(root, &distinct(resolved.values().flatten().filter(|file| !uses.has(file))));
        }
        let resolved = resolved.iter().filter_map(|(module, file)| Some((module.clone(), file.clone()?))).collect();
        let mut found: BTreeMap<String, usize> = BTreeMap::new();
        let mut users: HashMap<String, Vec<String>> = HashMap::new();
        for (file, trials) in group_by(trials, |trial| trial.line.file.clone()) {
            let ranges: Vec<_> = trials.iter().map(|trial| (trial.edit.start, trial.edit.end)).collect();
            let Some(files) = uses.of(&file, &ranges, &resolved) else { return Ok(None) };
            for (name, away) in files {
                users.entry(file.clone()).or_default().push(name.clone());
                found.entry(name).and_modify(|least| *least = away.min(*least)).or_insert(away);
            }
        }
        let tests = vitest.tests_among(&found.keys().cloned().collect::<Vec<_>>())?;
        Ok(tests.map(|tests| {
            let files = trials.iter().map(|trial| &trial.line.file);
            let is_unused = |file: &&String| !users.get(*file).is_some_and(|users| users.iter().any(|name| tests.contains(name)));
            let unused = files.filter(is_unused).cloned().collect();
            (tests.into_iter().map(|name| (name.clone(), found[&name])).collect(), unused)
        }))
    }

    /// Run the command without a change, apart from calls in the files of the trials that note which
    /// tests reach them. It is impossible when it names no test files and cannot run in a Vitest that
    /// stays.
    pub fn probe(&self, command: &Command, trials: &[Arc<Trial>], options: &RunOptions) -> Result<Ran<Probed>> {
        let mut state = self.state.lock().unwrap();
        let out = self.copy.dir.join(".git/maomao-reached");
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

    /// Run the command once, where each test tries the changes that it reaches one after another in the
    /// worker that loaded it. It is impossible when the command cannot run in a Vitest that stays. `beside`
    /// is a bench that sweeps the same trials with other tests at the same time.
    pub fn sweep(&self, command: &Command, trials: &[Arc<Trial>], beside: Option<&Self>, options: &RunOptions) -> Result<Ran<Swept>> {
        let (swept, is_all_read) = self.sweep_once(command, trials, beside, options)?;
        if is_all_read { Ok(swept) } else { Ok(self.sweep_once(command, trials, beside, options)?.0) }
    }

    /// Also returns whether Vite read all that was put in the files. If not, the next time leaves that out.
    fn sweep_once(
        &self,
        command: &Command,
        trials: &[Arc<Trial>],
        beside: Option<&Self>,
        options: &RunOptions,
    ) -> Result<(Ran<Swept>, bool)> {
        let mut state = self.state.lock().unwrap();
        let plan = Plan::new(&self.copy.dir, beside.map(|other| sweep::noticed_in(&other.copy.dir)))?;
        let switching = self.switch(&mut state, &plan, trials)?;
        let recalled = self.recall(command, trials, &switching.places);
        let mut swept = Ran::Impossible;
        // What is known has to do for the tests that run without others, or all of them run.
        for recalled in [&recalled, &Recalled::default()] {
            let without = command.without(&recalled.idle);
            let sweeping = Sweeping { plan: &plan, switching: &switching, trials, recalled };
            swept = self.sweep_switched(&mut state, &sweeping, &without, options)?;
            if !matches!(swept, Ran::Impossible) || (recalled.idle.is_empty() && recalled.spare.is_empty()) {
                break;
            }
        }
        let has_failed = match &swept {
            Ran::Done(swept) => swept.ran == 0 || !swept.failing.is_empty(),
            Ran::TimedOut => false,
            Ran::Impossible => true,
        };
        let is_all_read = !has_failed || self.reads_all(&state, trials, &switching)?;
        self.switch_back(&mut state, &switching)?;
        if let Ran::Done(swept) = &mut swept {
            swept.passed = swept.passed.drain().map(|(index, name)| (address(&trials[index]), name)).collect();
            swept.spare = swept.spare.drain().map(|((index, name), tests)| ((address(&trials[index]), name), tests)).collect();
            self.find_alike(&state, trials, &switching, swept)?;
        }
        Ok((swept, is_all_read))
    }

    /// Whether Vite can read the files as they are with the code of the trials. Those that it cannot read are
    /// to be tried by themselves from now on.
    fn reads_all(&self, state: &State, trials: &[Arc<Trial>], switching: &Switching) -> Result<bool> {
        let Some((_, vitest)) = &state.kept else { return Ok(true) };
        let mut is_all = true;
        for SwitchedFile { file, .. } in &switching.files {
            if vitest.reads(file, &[self.copy.read(file)?])?[0] {
                continue;
            }
            let is_own =
                |index: &usize| switching.places[*index].is_some() && !switching.is_whole(*index) && trials[*index].line.file == *file;
            let own: Vec<&Arc<Trial>> = (0..trials.len()).filter(is_own).map(|index| &trials[index]).collect();
            let texts: Vec<String> = own.iter().map(|trial| trial.mutated()).collect();
            let reads = vitest.reads(file, &texts)?;
            let unread: Vec<usize> = own.iter().zip(reads).filter(|(_, reads)| !reads).map(|(trial, _)| address(trial)).collect();
            is_all &= unread.is_empty();
            self.shared.known.lock().unwrap().unread.extend(unread);
        }
        Ok(is_all)
    }

    fn memory(&self) -> Option<&Memory> {
        self.shared.memory.get_or_init(|| self.copy.memory(&self.shared.directory)).as_ref()
    }

    /// What earlier runs say of the test files that `maomao` chose itself.
    fn recall(&self, command: &Command, trials: &[Arc<Trial>], places: &[Option<usize>]) -> Recalled {
        let Some((tests, memory)) = command.tests.as_deref().zip(self.memory()) else { return Recalled::default() };
        let changes = placed(trials, places).into_iter().map(|(name, _)| name).collect();
        let recalled = memory.recall(tests, &changes, &self.waiting(tests), |name| self.copy.dir.join(name));
        if !recalled.idle.is_empty() {
            log(format!("left out {} test file(s) that reach none of it, as an earlier run found", recalled.idle.len()));
        }
        recalled
    }

    /// The test files whose tests mostly wait for other processes, which many workers can share.
    pub fn waiting(&self, tests: &[String]) -> Vec<String> {
        let modules = self.modules.lock().unwrap();
        let Some(Modules { uses, .. }) = &*modules else { return Vec::new() };
        tests.iter().filter(|name| uses.starts_processes(name)).cloned().collect()
    }

    /// How many workers share the tests of these files.
    fn spread(&self, names: Vec<String>, trials: &[Arc<Trial>], places: &[Option<usize>]) -> Spread {
        let parts = trials.iter().enumerate().flat_map(|(index, trial)| trial.variants.iter().map(move |part| (address(part), index)));
        let line_of: HashMap<usize, usize> = parts.collect();
        let lines: Vec<_> = trials.iter().map(|trial| line_of.get(&address(trial)).copied()).collect();
        Spread::new(&self.copy.dir, names, places, &lines)
    }

    /// Put the code of each trial beside that of its file.
    fn switch(&self, state: &mut State, plan: &Plan, trials: &[Arc<Trial>]) -> Result<Switching> {
        let mut switching = Switching { places: vec![None; trials.len()], whole: Vec::new(), files: Vec::new() };
        let unread = self.shared.known.lock().unwrap().unread.clone();
        let numbered: Vec<(usize, &Arc<Trial>)> =
            trials.iter().enumerate().filter(|(_, trial)| !unread.contains(&address(trial))).collect();
        for (file, trials) in group_by(numbered, |(_, trial)| trial.line.file.clone()) {
            let text = self.copy.read(&file)?;
            let edits: Vec<_> = trials.iter().map(|(_, trial)| &trial.edit).collect();
            let ids: Vec<usize> = trials.iter().map(|(index, _)| index + 1).collect();
            let first = switching.places.iter().flatten().max().copied().unwrap_or(0) + 1;
            if let Some(found) = switched(&file, &text, &edits, &ids, first, plan.log()) {
                trials.iter().zip(&found.places).for_each(|((index, _), place)| switching.places[*index] = Some(*place));
                switching.whole.extend(found.whole.map(|place| (place, file.clone())));
                self.write(state, &file, &found.text)?;
                switching.files.push(SwitchedFile { file, text, places: found.places });
            }
        }
        Ok(switching)
    }

    fn switch_back(&self, state: &mut State, switching: &Switching) -> Result<()> {
        switching.files.iter().try_for_each(|SwitchedFile { file, text, .. }| self.write(state, file, text))
    }

    /// Have each test try the changes that it reaches one after another. What that does not do for some of the
    /// files is left to further runs with only those.
    fn sweep_switched(&self, state: &mut State, sweeping: &Sweeping, command: &Command, options: &RunOptions) -> Result<Ran<Swept>> {
        let Sweeping { plan, switching: switching @ Switching { places, whole, files }, trials, recalled } = sweeping;
        let root = &self.copy.dir;
        let mut late: HashSet<usize> = HashSet::new();
        let mut starts = 0;
        let may_spread = !options.every_failure && options.workers.unwrap_or(*WORKERS) > 1;
        let waits = command.tests.as_deref().filter(|_| may_spread).map(|tests| self.waiting(tests)).unwrap_or_default();
        // The test files of the next run, which are all of them in the first one, and how it goes about them.
        let mut left = vec![(command.clone(), Way::Together)];
        let is_chosen = command.tests.is_some();
        // What the workers said of files that need not run again, and the changes to try although one of the others
        // seemed to notice them.
        let mut noted = recalled.notes.clone();
        let mut idle = recalled.idle.clone();
        let mut doubted: Option<Vec<usize>> = None;
        let mut all: Option<Swept> = None;
        while let Some((command, way)) = left.pop() {
            let open: Vec<_> = places.iter().enumerate().map(|(index, place)| place.filter(|_| !late.contains(&(index + 1)))).collect();
            let names = command.tests.clone().unwrap_or_default();
            // Each of those loads with a change that can be turned on.
            let turned: Vec<_> = open.iter().enumerate().map(|(index, place)| place.filter(|_| !switching.is_whole(index))).collect();
            let spread = matches!(way, Way::Spread).then(|| self.spread(names.clone(), trials, &turned));
            let task = Task {
                every: options.every_failure,
                spread: spread.as_ref(),
                spare: recalled.spare.values().flatten().collect(),
                whole,
                waits: if matches!(way, Way::Together) { &waits } else { &[] },
                doubted: doubted.clone(),
                ..Task::default()
            };
            plan.write(root, &open, task)?;
            let pace = Pace { workers: options.workers.unwrap_or(*WORKERS), patience: 0, usual: 0, helps: matches!(way, Way::Together) };
            let ran = if command.tests.as_ref().is_some_and(Vec::is_empty) {
                Ran::Done(Sweep { tests: Vec::new(), repeats: true, is_outdated: false })
            } else {
                self.run_sweep(state, plan, &pace, spread.as_ref(), &command, options)?
            };
            let known = std::mem::take(&mut noted);
            let logged = known.clone() + &plan.read();
            let mut notes = Notes::read(root, &logged);
            let Sweep { tests, repeats, .. } = match ran {
                Ran::Done(sweep) => sweep,
                // Only what had not ended by then is to run again.
                Ran::Impossible if !notes.late.is_subset(&late) && starts < MOST_STARTS => {
                    starts += 1;
                    late.extend(&notes.late);
                    let (command, again) = match notes.left(root, &logged).filter(|_| spread.is_none()) {
                        Some((again, kept)) => {
                            idle.extend(notes.all.iter().flatten().filter(|name| !again.contains(name)).cloned());
                            noted = kept;
                            doubted.get_or_insert_default();
                            (Command { tests: Some(again.clone()), ..command }, again)
                        }
                        None => {
                            noted = known;
                            (command, notes.names())
                        }
                    };
                    if let Some(doubted) = &mut doubted {
                        doubted.extend(notes.noticed_by(&again));
                    }
                    left.push((command, way));
                    continue;
                }
                Ran::Impossible if spread.is_some() => {
                    left.push((command, Way::Apart));
                    continue;
                }
                Ran::Impossible => return Ok(Ran::Impossible),
                Ran::TimedOut => return Ok(Ran::TimedOut),
            };
            // Those that write to the files of the repository could get in each other's way.
            let has_written = !state.written.iter().all(|name| is_config(name));
            let with_tests = |tests: Vec<String>| Command { tests: Some(tests), ..command.clone() };
            let (mut swept, done): (_, Vec<String>) = if spread.is_some() {
                let shared = |name: &String| notes.sum_up_spread(&open, std::slice::from_ref(name)).filter(|_| repeats && !has_written);
                let (done, apart): (Vec<_>, Vec<_>) =
                    tests.iter().map(|name| (name, shared(name))).partition(|(_, shared)| shared.is_some());
                if !apart.is_empty() {
                    left.push((with_tests(apart.into_iter().map(|(name, _)| name.clone()).collect()), Way::Apart));
                }
                let mut swept = notes.sum_up(&open, &[], repeats);
                for changes in done.iter().filter_map(|(_, shared)| shared.as_ref()) {
                    swept.changes.iter_mut().zip(changes).for_each(|(one, other)| *one = together(Some(one), other.clone()));
                }
                (swept, done.into_iter().map(|(name, _)| name.clone()).collect())
            } else {
                let stopped = notes.stopped();
                if !stopped.is_empty() {
                    let task = Task { loads: &stopped, whole, doubted: Some(Vec::new()), ..Task::default() };
                    let (loaded, _) = self.run_loads(state, plan, places, task, &command, options)?;
                    let names = stopped.iter().map(|load| &load.pair.1);
                    names.filter(|name| !loaded.unchanged.contains(name)).for_each(|name| notes.leave_out(name));
                }
                let beside = notes.beside();
                let waiting = notes.waiting();
                doubted = Some(notes.noticed_by(&beside));
                let mut done = tests;
                done.retain(|name| !beside.contains(name) && !waiting.contains(name));
                // One can need a test that was left out.
                if !recalled.spare.keys().filter(|name| done.contains(name)).all(|name| notes.is_sure(name)) {
                    return Ok(Ran::Impossible);
                }
                if !waiting.is_empty() {
                    log(format!("spreading the tests of {} over many workers, as they wait for processes", waiting.join(", ")));
                    left.push((with_tests(waiting), Way::Spread));
                }
                if !beside.is_empty() {
                    left.push((with_tests(beside), Way::Apart));
                }
                done.append(&mut idle);
                (notes.sum_up(&open, &done, repeats), done)
            };
            if let Some(memory) = self.memory().filter(|_| repeats && is_chosen) {
                memory.note(notes.known(&done, &placed(trials, &open)));
            }
            self.learn(files, &notes, done.into_iter().filter(|name| !swept.failing.contains(name)), repeats);
            if let Some(before) = all.take() {
                swept.changes = before.changes.iter().zip(&swept.changes).map(|(one, other)| together(Some(one), other.clone())).collect();
                let changes = std::mem::take(&mut swept.changes);
                let mut sum = Swept { changes, ..before };
                sum.add(swept);
                swept = sum;
            }
            doubted = doubted.or(Some(Vec::new()));
            all = Some(swept);
        }
        let mut swept = all.expect("the first run is always there");
        late.iter().for_each(|id| swept.changes[id - 1] = sweep::Noticed::Late);
        Ok(Ran::Done(swept))
    }

    /// Load the test files that `swept` is not sure of again with each trial on from the start. Returns what
    /// comes of each, where `found` is what is known. `reloaded` goes from loads that stay to the new ones.
    pub fn load(
        &self,
        command: &Command,
        trials: &[Arc<Trial>],
        mut found: Vec<sweep::Noticed>,
        (swept, reloaded): (&Swept, &mut Reloaded),
        loads: Loads,
        options: &RunOptions,
    ) -> Result<Vec<sweep::Noticed>> {
        let mut state = self.state.lock().unwrap();
        let plan = Plan::new(&self.copy.dir, None)?;
        let switching = self.switch(&mut state, &plan, trials)?;
        let index_of: HashMap<usize, usize> = trials.iter().enumerate().map(|(index, trial)| (address(trial), index)).collect();
        let passed_in = |passed: &HashSet<(usize, String)>| {
            passed.iter().filter_map(|(trial, name)| Some((*index_of.get(trial)?, name.clone()))).collect::<HashSet<_>>()
        };
        let passed = passed_in(&swept.passed);
        let mut loading = Loading { plan, trials, switching: &switching, command, swept, options, passed, reloaded, is_whole: false };
        self.put_others(&state, &loading, &mut found)?;
        let workers = options.workers.unwrap_or(*WORKERS);
        if loads != Loads::New {
            let is_shared = |loading: &Loading, index: usize, name: &str| {
                !loading.is_lasting(name) && loading.passed.contains(&(index, name.to_owned()))
            };
            // What does not pass with others on is told sooner by workers that stay than in halves, each in a new one.
            let pairs = pairs_of(&found, &switching.places, &swept.reached, &|index, name| is_shared(&loading, index, name));
            self.load_together(&mut state, &loading, &pairs, &mut found)?;
            self.reload(&mut state, &mut loading, workers, &mut found)?;
            let may_share = |index: usize, name: &str| is_shared(&loading, index, name) && !loading.reloaded.usual.contains_key(name);
            self.load_shared(&mut state, &loading, &mut found, &may_share, &pairs)?;
        }
        if loads == Loads::Staying {
            self.switch_back(&mut state, &switching)?;
            return Ok(found);
        }
        let again = passed_in(&loading.reloaded.passed);
        // What a long file passed with in the sweep did not load with it since then.
        loading.passed.retain(|(_, name)| loading.swept.took.get(name).is_some_and(|took| *took >= LASTING));
        loading.passed.extend(again);
        if !loading.passed.is_empty() {
            self.load_shared(&mut state, &loading, &mut found, &|index, name| loading.passed.contains(&(index, name.to_owned())), &[])?;
        }
        let unsure = found.clone();
        self.load_lasting(&mut state, &loading, workers, &mut found)?;
        while self.load_with(&mut state, &loading, workers, &mut found)? {}
        // A test can need those before it. So what fails without some of the others has to fail with all.
        let is_in_part =
            |index: usize, failures: &[Failure]| failures.iter().any(|failure| !loading.spare(&[index + 1], &failure.file).is_empty());
        let in_part: Vec<usize> = (0..found.len())
            .filter(|index| matches!(&found[*index], sweep::Noticed::By(failures) if is_in_part(*index, failures)))
            .collect();
        loading.is_whole = true;
        if !in_part.is_empty() {
            in_part.iter().for_each(|index| found[*index] = unsure[*index].clone());
            while self.load_with(&mut state, &loading, workers, &mut found)? {}
        }

        // A test file can also fail for running beside itself, such as when it needs a port. So what
        // failed has to fail again, while nothing else runs unless the files pass beside themselves.
        let failed = |(before, now): (&sweep::Noticed, &sweep::Noticed)| match (before, now) {
            (sweep::Noticed::Unsure(_), sweep::Noticed::By(failures)) => {
                sweep::Noticed::Unsure(distinct(failures.iter().map(|failure| &failure.file)))
            }
            _ => sweep::Noticed::Not { is_reached: true },
        };
        let mut again: Vec<_> = unsure.iter().zip(&found).map(failed).collect();
        let doubtful: Vec<usize> = (0..again.len()).filter(|index| matches!(again[*index], sweep::Noticed::Unsure(_))).collect();
        if !doubtful.is_empty() {
            let mut pairs = pairs_of(&again, &switching.places, &swept.reached, &|_, _| false);
            // Or for having run before in the same Vitest, when it does so without a change too.
            let names = if self.pass_beside(&mut state, &loading, workers, &again)? {
                HashSet::new()
            } else {
                pairs.iter().map(|(_, name)| name.clone()).collect()
            };
            pairs.extend(names.iter().map(|name| (Vec::new(), name.clone())));
            let (loaded, ran) = self.run_pairs(&mut state, &loading, if names.is_empty() { workers } else { 1 }, pairs)?;
            loaded.add_loaded(&mut again, &switching.places, matches!(ran, Ran::Done(_)));
            let is_sure = |failure: &Failure| !names.contains(&failure.file) || loaded.unchanged.contains(&failure.file);
            for index in doubtful {
                found[index] = match (&again[index], &unsure[index]) {
                    (sweep::Noticed::By(failures), _) if failures.iter().any(is_sure) => again[index].clone(),
                    (sweep::Noticed::Late, _) => sweep::Noticed::Late,
                    (_, sweep::Noticed::Unsure(tests)) => sweep::Noticed::Alone(tests.clone()),
                    (_, known) => known.clone(),
                };
            }
        }
        self.switch_back(&mut state, &switching)?;
        Ok(found)
    }

    /// Write what is to load instead of a file with each change that nothing can turn on in it. Those that this
    /// Vitest cannot read are to be tried by themselves.
    fn put_others(&self, state: &State, loading: &Loading, found: &mut [sweep::Noticed]) -> Result<()> {
        let Loading { plan, trials, switching, .. } = loading;
        let Some((_, vitest)) = &state.kept else { return Ok(()) };
        let _ = fs::remove_dir_all(&plan.others);
        fs::create_dir(&plan.others)?;
        let whole = (0..trials.len()).filter(|index| switching.is_whole(*index) && matches!(found[*index], sweep::Noticed::Unsure(_)));
        for (file, indexes) in group_by(whole, |index| trials[*index].line.file.clone()) {
            let texts: Vec<(PathBuf, String)> =
                indexes.iter().map(|index| (plan.others.join((index + 1).to_string()), trials[*index].mutated())).collect();
            for (index, can_load) in indexes.iter().zip(vitest.put(&file, &texts)?) {
                if let (false, sweep::Noticed::Unsure(tests)) = (can_load, &found[*index]) {
                    found[*index] = sweep::Noticed::Alone(tests.clone());
                }
            }
        }
        Ok(())
    }

    /// Load the test files that take long with several changes on at once, after the others, which notice most of
    /// what there is to notice.
    fn load_lasting(&self, state: &mut State, loading: &Loading, workers: usize, found: &mut [sweep::Noticed]) -> Result<()> {
        let is_lasting = |name: &str| loading.is_lasting(name);
        let (places, reached) = (&loading.switching.places, &loading.swept.reached);
        let pairs = pairs_of(found, places, reached, &|_, _| false);
        let (lasting, quick): (Vec<Pair>, Vec<Pair>) = pairs.into_iter().partition(|(_, name)| is_lasting(name));
        if loading.options.every_failure || distinct(lasting.iter().map(|(_, name)| name)).len() == lasting.len() {
            return Ok(());
        }
        if !quick.is_empty() {
            let (loaded, _) = self.run_pairs(state, loading, workers, quick)?;
            // The others are still to come.
            loaded.add_loaded(found, places, false);
        }
        // Those are left out that did not pass with others on before.
        let may_share = |index: usize, name: &str| is_lasting(name) && !loading.passed.contains(&(index, name.to_owned()));
        self.load_shared(state, loading, found, &may_share, &[])
    }

    /// Load the test files with all changes of each pair on at once, and leave out what passes.
    fn load_together(&self, state: &mut State, loading: &Loading, pairs: &[Pair], found: &mut [sweep::Noticed]) -> Result<()> {
        let pairs: Vec<Pair> = pairs.iter().filter(|(ids, _)| ids.len() > 1).cloned().collect();
        if !pairs.is_empty() && !loading.options.every_failure {
            let workers = loading.options.workers.unwrap_or(*WORKERS);
            self.run_pairs(state, loading, workers, pairs)?.0.leave_out_passed(found);
        }
        Ok(())
    }

    /// Load the test files with all changes on at once that `may_share` tells of, which are those that they most likely
    /// pass with. One that keeps another from being reached is to be tried without that. They did not pass with those
    /// together that are in `tried`.
    fn load_shared(
        &self,
        state: &mut State,
        loading: &Loading,
        found: &mut [sweep::Noticed],
        may_share: &dyn Fn(usize, &str) -> bool,
        tried: &[Pair],
    ) -> Result<()> {
        let Loading { switching: Switching { places, .. }, swept, options, .. } = loading;
        let mut pairs = pairs_of(found, places, &swept.reached, may_share);
        loop {
            pairs.retain(|(ids, _)| ids.len() > 1);
            if pairs.is_empty() || options.every_failure {
                return Ok(());
            }
            let untried: Vec<Pair> = pairs.iter().filter(|pair| !tried.contains(pair)).cloned().collect();
            self.load_together(state, loading, &untried, found)?;
            let is_left = |id: &usize, name: &String| matches!(&found[id - 1], sweep::Noticed::Unsure(tests) if tests.contains(name));
            let mut unreached: HashSet<(usize, String)> = HashSet::new();
            let halves = |(ids, name): Pair| {
                let left: Vec<usize> = ids.iter().copied().filter(|id| is_left(id, &name)).collect();
                if left.len() < ids.len() {
                    unreached.extend(left.iter().map(|id| (id - 1, name.clone())));
                    return Vec::new();
                }
                // One of them can be noticed, or how they go together. Each of those that take long takes less in a worker
                // of its own than in halves, one after another.
                if loading.is_lasting(&name) {
                    return Vec::new();
                }
                left.chunks(ids.len().div_ceil(2)).map(|ids| (ids.to_vec(), name.clone())).collect::<Vec<_>>()
            };
            pairs = pairs.into_iter().flat_map(halves).collect();
            // What one of them kept the tests from reaching goes together without that, unless there is a worker for each.
            if unreached.len() > options.workers.unwrap_or(*WORKERS) {
                pairs.extend(pairs_of(found, places, &swept.reached, &|index, name| unreached.contains(&(index, name.to_owned()))));
            }
        }
    }

    /// Load the test files that `found` is not sure of again and again in the same workers, which takes much
    /// less for each than a worker of its own, and keep what passes there.
    fn reload(&self, state: &mut State, loading: &mut Loading, workers: usize, found: &mut [sweep::Noticed]) -> Result<()> {
        let mut passed: HashSet<(usize, String)> = HashSet::new();
        loop {
            let mut pairs = pairs_of(found, &loading.switching.places, &loading.swept.reached, &|_, _| false);
            let is_quick = |name: &String| loading.swept.quick.get(name).is_none_or(|took| *took < LASTING);
            let is_passed =
                |pair: &(usize, String)| passed.contains(pair) || (loading.is_lasting(&pair.1) && loading.passed.contains(pair));
            pairs.retain(|(ids, name)| is_quick(name) && !is_passed(&(ids[0] - 1, name.clone())));
            if loading.options.every_failure || pairs.len() < 2 * workers {
                return Ok(());
            }
            // Each file first runs without a change, and then several times at once if it is going to.
            let counts = group_by(pairs.iter(), |(_, name)| name.clone());
            let first = counts.keys().map(|name| (Vec::new(), name.clone()));
            let beside = counts.iter().flat_map(|(name, pairs)| {
                let times = pairs.len().min(workers).min(BESIDE);
                vec![(Vec::new(), name.clone()); if times > 1 { times } else { 0 }]
            });
            let pairs: Vec<Pair> = first.chain(beside).chain(pairs.iter().cloned()).collect();
            loading.plan.reloads.set(true);
            let ran = self.run_pairs(state, loading, workers, pairs);
            loading.plan.reloads.set(false);
            let (notes, ran) = ran?;
            let now = notes.add_reloaded(found);
            loading.reloaded.passed.extend(now.iter().map(|(index, name)| (address(&loading.trials[*index]), name.clone())));
            passed.extend(now);
            loading.reloaded.usual.extend(notes.usual);
            // A test that does not end with a change ends the run for the others too.
            if !matches!(ran, Ran::Impossible) || notes.late.is_empty() {
                return Ok(());
            }
        }
    }

    /// Whether the test files that `found` is not sure of pass without a change while several workers load
    /// the same one. This only looks when it takes fewer loads than there are to do after it.
    fn pass_beside(&self, state: &mut State, loading: &Loading, workers: usize, found: &[sweep::Noticed]) -> Result<bool> {
        let pairs = pairs_of(found, &loading.switching.places, &loading.swept.reached, &|_, _| false);
        let names = distinct(pairs.iter().map(|(_, name)| name));
        let times = workers.min(BESIDE);
        if times < 2 || names.len() * times >= pairs.len() {
            return Ok(false);
        }
        let unchanged: Vec<Pair> = names.into_iter().flat_map(|name| vec![(Vec::new(), name); times]).collect();
        let wanted = unchanged.len();
        let (notes, ran) = self.run_pairs(state, loading, workers, unchanged)?;
        Ok(matches!(ran, Ran::Done(_)) && notes.unchanged.len() == wanted)
    }

    /// Load the test files that `found` is not sure of, and note there what comes of it. Returns whether
    /// to do so again, without a trial that a test does not end with.
    fn load_with(&self, state: &mut State, loading: &Loading, workers: usize, found: &mut [sweep::Noticed]) -> Result<bool> {
        let pairs = pairs_of(found, &loading.switching.places, &loading.swept.reached, &|_, _| false);
        if pairs.is_empty() {
            return Ok(false);
        }
        let (loaded, ran) = self.run_pairs(state, loading, workers, pairs)?;
        loaded.add_loaded(found, &loading.switching.places, matches!(ran, Ran::Done(_)));
        Ok(matches!(ran, Ran::Impossible) && !loaded.late.is_empty())
    }

    fn run_pairs(&self, state: &mut State, loading: &Loading, workers: usize, pairs: Vec<Pair>) -> Result<(Notes, Ran<Sweep>)> {
        let Loading { plan, switching: Switching { places, whole, .. }, command, swept, options, .. } = loading;
        let load = |pair: Pair| {
            let known = loading.reloaded.usual.get(&pair.1).map(|usual| (usual.took, Some(usual.rounds)));
            let (took, rounds) =
                known.unwrap_or_else(|| (swept.took.get(&pair.1).copied().unwrap_or(0.0), swept.rounds.get(&pair.1).copied()));
            Load { spare: loading.spare(&pair.0, &pair.1), took, rounds, pair }
        };
        let loads: Vec<Load> = pairs.into_iter().map(load).collect();
        let fits = loads.iter().filter_map(|load| loading.reloaded.usual.get(&load.pair.1)).map(|usual| usual.fits).min();
        let options = RunOptions { workers: Some(workers.min(fits.unwrap_or(workers))), ..(*options).clone() };
        let task = Task { every: options.every_failure, loads: &loads, whole, ..Task::default() };
        self.run_loads(state, plan, places, task, command, &options)
    }

    fn run_loads(
        &self,
        state: &mut State,
        plan: &Plan,
        places: &[Option<usize>],
        task: Task,
        command: &Command,
        options: &RunOptions,
    ) -> Result<(Notes, Ran<Sweep>)> {
        let took = task.loads.iter().map(|load| load.took).fold(0.0, f64::max);
        let names: Vec<String> = task.loads.iter().map(|load| load.pair.1.clone()).collect();
        let names = if plan.reloads.get() { distinct(&names) } else { names };
        plan.write(&self.copy.dir, places, task)?;
        let command = Command { tests: Some(names), ..command.clone() };
        let pace = Pace {
            workers: options.workers.unwrap_or(*WORKERS),
            patience: (took * 10.0) as usize + 15_000,
            usual: took as usize,
            helps: false,
        };
        let ran = self.run_sweep(state, plan, &pace, None, &command, options)?;
        Ok((Notes::read(&self.copy.dir, &plan.read()), ran))
    }

    /// Note what the run of the tests without a change tells for later ones.
    fn learn(&self, files: &[SwitchedFile], notes: &Notes, passing: impl Iterator<Item = String>, repeats: bool) {
        let mut known = self.shared.known.lock().unwrap();
        known.passing.extend(passing);
        if repeats {
            let seen = files.iter().filter(|file| file.places.iter().any(|place| notes.reaches(*place)));
            known.sure.extend(seen.map(|file| file.file.clone()));
        }
    }

    /// No test can tell a change that leaves the code as it is, such as one to a type.
    fn find_alike(&self, state: &State, trials: &[Arc<Trial>], switching: &Switching, swept: &mut Swept) -> Result<()> {
        let Some((_, vitest)) = &state.kept else { return Ok(()) };
        let is_apart = |index: usize| switching.places[index].is_none() || switching.is_whole(index);
        let without_place: Vec<(usize, &Arc<Trial>)> = trials.iter().enumerate().filter(|(index, _)| is_apart(*index)).collect();
        for (file, trials) in group_by(without_place, |(_, trial)| trial.line.file.clone()) {
            let texts: Vec<String> = trials.iter().map(|(_, trial)| trial.mutated()).collect();
            let alike = vitest.alike(&file, trials[0].1.original(), &texts)?;
            for ((index, _), is_alike) in trials.iter().zip(alike) {
                if is_alike && matches!(swept.changes[*index], sweep::Noticed::Alone(_) | sweep::Noticed::Unsure(_)) {
                    swept.changes[*index] = sweep::Noticed::Not { is_reached: true };
                }
            }
        }
        Ok(())
    }

    fn run_sweep(
        &self,
        state: &mut State,
        plan: &Plan,
        pace: &Pace,
        spread: Option<&Spread>,
        command: &Command,
        options: &RunOptions,
    ) -> Result<Ran<Sweep>> {
        if self.open(state, command)?.is_none() {
            return Ok(Ran::Impossible);
        }
        let changed: Vec<String> = state.written.drain(..).collect();
        let sweep = |state: &State| -> Result<Answer<Option<Sweep>>> {
            let Some((_, vitest)) = &state.kept else { return Ok(Answer::Reply(None)) };
            let limits = Limits { time: options.timeout.map(duration), cpu: None, ..Limits::default() };
            vitest.sweep(&changed, command.tests.as_deref(), plan, pace, spread, limits)
        };
        let mut answer = sweep(state)?;
        if matches!(&answer, Answer::Reply(Some(swept)) if swept.is_outdated) {
            state.kept = None;
            self.open(state, command)?;
            answer = sweep(state)?;
        }
        self.restore(state)?;
        Ok(match answer {
            Answer::Reply(Some(sweep)) if !sweep.is_outdated => Ran::Done(sweep),
            Answer::Reply(_) => Ran::Impossible,
            stopped => {
                state.kept = None;
                if matches!(stopped, Answer::Timeout) { Ran::TimedOut } else { Ran::Impossible }
            }
        })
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
    fn open<'s>(&self, state: &'s mut State, command: &Command) -> Result<Option<&'s KeptVitest>> {
        let keeps = self.shared.keeps.load(Ordering::SeqCst) && !state.is_closed;
        let Some(args) = keeps.then(|| vitest_arguments(&(command.words)(&self.copy.dir))).flatten() else { return Ok(None) };
        if state.kept.as_ref().is_some_and(|(own, _)| *own != args) {
            state.close_kept();
        }
        if state.kept.is_none() {
            state.written.clear();
            let start = Start { root: &self.copy.dir, cwd: &self.cwd, like: &self.cwd, env: &self.env, report: None, args: &args };
            let vitest = KeptVitest::load(&self.shared.runner, &start)?;
            vitest.open(self.copy.modules()?.as_deref());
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
            Limits { time: options.timeout.map(duration), cpu: None, ..Limits::default() },
        )?;
        let ms = ms_since(started);
        self.copy.restore()?;
        let Some(report) = report else { return Ok(Ran::TimedOut) };
        let reply = Reply {
            passed: report.failed.is_empty(),
            took: report.took,
            failing: report.failed.into_iter().collect(),
            failed: Vec::new(),
            stopped: Vec::new(),
            ran: report.tests.len(),
            repeats: false,
            hidden: false,
        };
        Ok(Ran::Done(Report { reply, ms }))
    }

    fn run_kept(&self, state: &mut State, command: &Command, options: &RunOptions) -> Result<Ran<Report>> {
        if self.open(state, command)?.is_none() {
            return Ok(Ran::Impossible);
        }
        let changed = state.written.drain(..).collect();
        let workers = self.workers_for(command, options.workers);
        let request =
            RunRequest { changed, tests: command.tests.clone(), every_failure: options.every_failure, workers, ..RunRequest::default() };
        let limits =
            Limits { time: options.timeout.map(duration), cpu: self.cpu_limit(command, options).map(duration), ..Limits::default() };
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

    /// The share of the workers for a command that is Vitest, unless it says itself how many it takes.
    fn workers_for(&self, command: &Command, workers: Option<usize>) -> Option<usize> {
        let words = (command.words)(&self.copy.dir);
        let is_shared = reporting_to("", &words).is_some() && !words.iter().any(|word| word.starts_with("--maxWorkers"));
        workers.filter(|_| is_shared)
    }

    fn run(&self, state: &mut State, command: &Command, options: &RunOptions) -> Result<Run> {
        let report = self.copy.dir.join(".git/maomao-report.json");
        let _ = fs::remove_file(&report);
        let mut words = (command.words)(&self.copy.dir);
        words.extend(self.workers_for(command, options.workers).map(|workers| format!("--maxWorkers={workers}")));
        words.extend(command.tests.iter().flatten().map(|name| text(&self.copy.dir.join(name))));
        let reporting = reporting_to(&text(&report), &words);
        let is_reporting = reporting.is_some();
        let words = reporting.unwrap_or(words);
        let run = self.shared.runner.run(
            OsStr::new(&words[0]),
            &words[1..],
            &self.cwd,
            &self.env,
            Limits { time: options.timeout.map(duration), cpu: None, ..Limits::default() },
        )?;
        self.restore(state)?;
        let read = if is_reporting { read_run(&report, &self.copy.dir)? } else { None };
        let (failed, ran) = read.unzip();
        Ok(Run { status: run.status, output: run.output, timed_out: run.timed_out, failed, ran })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_a_file_once_with_changes_of_other_places_that_it_passes_with() {
        let unsure = |tests: &[&str]| sweep::Noticed::Unsure(tests.iter().map(|name| (*name).to_owned()).collect());
        let found = [unsure(&["a", "b"]), unsure(&["a"]), sweep::Noticed::Late, unsure(&["a"]), unsure(&["a"])];
        let places = [Some(1), Some(2), Some(3), Some(1), Some(4)];
        // The last one was never on in a run of the file.
        let pairs = pairs_of(&found, &places, &HashMap::new(), &|index, _| index != 4);
        let expected = [(vec![1, 2], "a"), (vec![4], "a"), (vec![1], "b"), (vec![5], "a")];
        assert_eq!(pairs, expected.map(|(ids, name)| (ids, name.to_owned())));
    }
}
