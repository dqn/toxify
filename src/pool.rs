use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::thread;

use crate::bench::{Bench, Judged, Shared, noticed_by};
use crate::errors::{Result, log};
use crate::queue::Queue;
use crate::task::{Task, at_once, join_all};
use crate::text::group_by;
use crate::trials::{Trial, Verdict, address};
use crate::types::Types;
use crate::vitest::WORKERS;

pub type Trials<'a> = &'a [Arc<Trial>];
/// How many more TypeScripts at most check beside the tests, and how many while none runs. Each takes much of a core.
static OTHERS_BESIDE: LazyLock<usize> = LazyLock::new(|| (*WORKERS / 4).min(2));
static OTHERS_ALONE: LazyLock<usize> = LazyLock::new(|| (*WORKERS - 1).min(5));
/// How many changes of a file one TypeScript checks at once.
const AT_ONCE: usize = 32;

type Judge<'a> = dyn Fn(&Bench, &Arc<Trial>) -> Result<Judged> + Sync + 'a;
type Next<'a> = dyn Fn(&Arc<Trial>) -> Vec<Arc<Trial>> + Sync + 'a;
/// Whether a trial takes a run of its own, for which those that take none need not wait.
type Runs<'a> = dyn Fn(&Arc<Trial>) -> bool + Sync + 'a;
type JudgeAgain<'a> = dyn Fn(&[Joining], Vec<Arc<Trial>>) -> Result<()> + 'a;
/// A bench that joins the others when it is ready, or not at all.
pub type Joining = Task<Option<Arc<Bench>>>;

/// Judges trials on several benches at once, and notes in each trial what comes of it. What the tests
/// pass with goes through the type check too.
pub struct Pool {
    shared: Arc<Shared>,
    types: OnceLock<Arc<Types>>,
    /// More of them, as long as there is much to check.
    others: Mutex<Vec<Arc<Types>>>,
    /// What the type check said of each trial.
    worse: Mutex<HashMap<usize, bool>>,
    /// What the code does not build without or with.
    broken: Mutex<Vec<String>>,
}

impl Pool {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self { shared, types: OnceLock::new(), others: Mutex::default(), worse: Mutex::default(), broken: Mutex::default() }
    }

    /// Check the types from now on, and get ready for changes to the files.
    pub fn check_types(&self, types: Types, files: Vec<String>) {
        self.types.get_or_init(|| Arc::new(types)).prepare(files);
    }

    pub fn close_types(&self) {
        if let Some(types) = self.types.get() {
            types.close();
        }
        self.others.lock().unwrap().iter().for_each(|types| types.close());
    }

    pub fn log_broken(&self) {
        let broken = self.broken.lock().unwrap();
        if !broken.is_empty() {
            log(format!("not counted, the code does not build: {}", broken.join(", ")));
        }
    }

    /// Check many trials for types at once where that is possible, which takes little longer than one.
    pub fn check_at_once(&self, trials: Trials) -> Result<()> {
        let Some(types) = self.types.get() else { return Ok(()) };
        // One that stays checks them beside the tests.
        let open: Vec<&Arc<Trial>> = {
            let known = self.worse.lock().unwrap();
            trials.iter().filter(|trial| !types.stays_for(&trial.line.file) && !known.contains_key(&address(trial))).collect()
        };
        for (file, trials) in group_by(open, |trial| trial.line.file.clone()) {
            self.check_of_file(types, &file, &trials)?;
        }
        Ok(())
    }

    /// Check several trials of a file for types at once, as far as that tells.
    fn check_of_file(&self, types: &Types, file: &str, trials: &[&Arc<Trial>]) -> Result<()> {
        let own: Vec<String> = trials.iter().map(|trial| trial.mutated()).collect();
        let alike: Vec<(usize, String)> =
            trials.iter().enumerate().filter_map(|(index, trial)| Some((index, trial.mutated_alike()?))).collect();
        let texts: Vec<&str> = own.iter().chain(alike.iter().map(|(_, text)| text)).map(String::as_str).collect();
        let mut found = types.worse_among(file, &texts)?;
        let others = found.split_off(own.len());
        for ((index, _), other) in alike.iter().zip(others) {
            // Both ways to write it have to be wrong.
            found[*index] = match (found[*index], other) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            };
        }
        let known = trials.iter().zip(found).filter_map(|(trial, is_worse)| Some((address(trial), is_worse?)));
        self.worse.lock().unwrap().extend(known);
        Ok(())
    }

    /// Check the trials for types until `is_over`, where a TypeScript stays for that.
    pub fn check_until(&self, trials: Trials, is_over: &AtomicBool) -> Result<()> {
        self.check_with(trials, is_over, *OTHERS_BESIDE)
    }

    /// The same for all of them, while no test runs.
    pub fn check_rest(&self, trials: Trials) -> Result<()> {
        let found = self.check_with(trials, &AtomicBool::new(false), *OTHERS_ALONE);
        // Tests can run again after that.
        let mut others = self.others.lock().unwrap();
        let most = others.len().min(*OTHERS_BESIDE);
        others.drain(most..).for_each(|types| types.close());
        found
    }

    /// `most` is how many more TypeScripts to start at most when that takes long with one.
    fn check_with(&self, trials: Trials, is_over: &AtomicBool, most: usize) -> Result<()> {
        let Some(types) = self.types.get() else { return Ok(()) };
        let open: Vec<&Arc<Trial>> = {
            let known = self.worse.lock().unwrap();
            trials.iter().filter(|trial| types.stays_for(&trial.line.file) && !known.contains_key(&address(trial))).collect()
        };
        let others: Vec<Arc<Types>> = {
            let mut others = self.others.lock().unwrap();
            let wanted = types.others_for(open.len(), others.len(), most);
            others.extend((0..wanted).map(|_| Arc::new(types.another())));
            others.clone()
        };
        // Those of one file go together, since each takes long to check a file for the first time.
        let parts: Vec<Vec<&Arc<Trial>>> = group_by(open, |trial| trial.line.file.clone())
            .into_iter()
            .flat_map(|(_, trials)| trials.chunks(AT_ONCE).map(<[_]>::to_vec).collect::<Vec<_>>())
            .collect();
        let next = AtomicUsize::new(0);
        let check = |types: &Types| -> Result<()> {
            while let Some(part) = parts.get(next.fetch_add(1, Ordering::SeqCst)) {
                if is_over.load(Ordering::SeqCst) {
                    return Ok(());
                }
                self.check_of_file(types, &part[0].line.file, part)?;
                for trial in part {
                    if is_over.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    if !self.worse.lock().unwrap().contains_key(&address(trial)) {
                        self.is_worse_by(types, trial)?;
                    }
                }
            }
            Ok(())
        };
        thread::scope(|scope| {
            let check = &check;
            join_all([types].into_iter().chain(&others).map(|types| scope.spawn(move || check(types))).collect())
        })
        .into_iter()
        .collect()
    }

    /// Whether the type check is known to find something wrong with it.
    pub fn is_known_worse(&self, trial: &Arc<Trial>) -> bool {
        self.worse.lock().unwrap().get(&address(trial)) == Some(&true)
    }

    /// Judge the trials, and then the parts of each that a test needs: a line reported as a whole
    /// needs a test before its parts are worth trying. Each bench joins when it is ready.
    pub fn judge_each(&self, joining: &[Joining], trials: Trials, judge: &Judge, parts_of: &Next, runs: &Runs) -> Result<()> {
        self.shared.known.lock().unwrap().among_others.clear();
        self.run(joining, trials, judge, &|trial| parts_or_skip(trial, parts_of), runs)?;
        let own: HashSet<usize> = trials.iter().map(address).collect();
        let judge_again = |joining: &[Joining], doubtful: Vec<Arc<Trial>>| self.judge_again(joining, doubtful, &own, judge);
        self.confirm(joining, &judge_again)?;

        // What only another copy made fail did not notice anything.
        let among_others: Vec<Arc<Trial>> = self.shared.known.lock().unwrap().among_others.values().cloned().collect();
        if self.shared.jobs() > 1 && !self.is_clashing(&joining[..1], &among_others, &judge_again)? {
            return Ok(());
        }
        judge_again(joining, among_others)?;
        self.confirm(joining, &judge_again)
    }

    /// Judge again what is not sure to have been noticed for the change alone.
    fn confirm(&self, joining: &[Joining], judge_again: &JudgeAgain) -> Result<()> {
        let benches = joining.iter().map(Task::wait).collect::<Result<Vec<_>>>()?;
        at_once(&benches.into_iter().flatten().collect::<Vec<_>>(), |bench| bench.confirm())?;
        let doubtful = self.shared.known.lock().unwrap().afresh.values().cloned().collect();
        judge_again(joining, doubtful)?;
        self.shared.known.lock().unwrap().afresh.clear();
        Ok(())
    }

    /// Whether the copies get in each other's way, as far as the trials tell that only tests noticed
    /// which do not reach them. One for each set of such tests is judged again while no other copy runs.
    fn is_clashing(&self, one: &[Joining], among_others: Trials, judge_again: &JudgeAgain) -> Result<bool> {
        let odd: HashMap<BTreeSet<String>, Arc<Trial>> = {
            let known = self.shared.known.lock().unwrap();
            among_others.iter().filter_map(|trial| Some((known.noticed_from_afar(trial)?, Arc::clone(trial)))).collect()
        };
        judge_again(one, odd.values().cloned().collect())?;
        if odd.iter().any(|(tests, trial)| noticed_by(trial) != *tests) {
            self.shared.clash();
        } else if !odd.is_empty() {
            self.confirm(one, judge_again)?;
        }
        Ok(self.shared.jobs() == 1)
    }

    /// Judge lines and parts of them again, where `lines` has the lines.
    fn judge_again(&self, joining: &[Joining], doubtful: Vec<Arc<Trial>>, lines: &HashSet<usize>, judge: &Judge) -> Result<()> {
        let none = |_: &Arc<Trial>| Vec::new();
        let (lines, parts): (Vec<_>, Vec<_>) = doubtful.into_iter().partition(|trial| lines.contains(&address(trial)));
        self.run(joining, &lines, judge, &|trial| parts_or_skip(trial, &none), &|_| true)?;
        let parts: Vec<_> = parts.into_iter().filter(|trial| trial.verdict() != Verdict::Skipped).collect();
        self.run(joining, &parts, judge, &none, &|_| true)
    }

    /// Judge the trials, each on the next bench that is free, and what `next` gives for each after it.
    fn run(&self, joining: &[Joining], trials: Trials, judge: &Judge, next: &Next, runs: &Runs) -> Result<()> {
        if trials.is_empty() {
            return Ok(());
        }
        let (later, first): (Vec<_>, Vec<_>) = trials.iter().cloned().partition(runs);
        let queue = &Queue::with_later(first, later);
        let (sender, checks) = channel::<(Arc<Trial>, Judged)>();
        let settle = move |trial: &Arc<Trial>, judged: Judged| -> Result<()> {
            self.settle(trial, judged)?;
            let (later, more): (Vec<_>, Vec<_>) = next(trial).into_iter().partition(runs);
            queue.done_with_later(more, later);
            Ok(())
        };
        let is_wanted = move |index: usize| index == 0 || self.shared.jobs() > 1;
        let work = move |index: usize, joined: &Joining, sender: Sender<(Arc<Trial>, Judged)>| -> Result<()> {
            let Some(bench) = joined.wait()? else { return Ok(()) };
            while let Some(trial) = is_wanted(index).then(|| queue.take()).flatten() {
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
        let check = move || checks.iter().try_for_each(|(trial, judged)| settle(&trial, judged));
        thread::scope(|scope| {
            let mut threads: Vec<_> = joining
                .iter()
                .enumerate()
                .map(|(index, joined)| {
                    let sender = sender.clone();
                    scope.spawn(move || work(index, joined, sender).inspect_err(|_| queue.stop()))
                })
                .collect();
            drop(sender);
            threads.push(scope.spawn(move || check().inspect_err(|_| queue.stop())));
            join_all(threads).into_iter().collect()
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

    /// Whether the type check finds something wrong with it, however the change is written.
    fn is_worse(&self, trial: &Arc<Trial>) -> Result<bool> {
        if let Some(known) = self.worse.lock().unwrap().get(&address(trial)) {
            return Ok(*known);
        }
        self.types.get().map_or(Ok(false), |types| self.is_worse_by(types, trial))
    }

    fn is_worse_by(&self, types: &Types, trial: &Arc<Trial>) -> Result<bool> {
        let worsens = |text: String| types.worsens(&trial.line.file, &text);
        let is_worse = worsens(trial.mutated())? && trial.mutated_alike().map_or(Ok(true), worsens)?;
        self.worse.lock().unwrap().insert(address(trial), is_worse);
        Ok(is_worse)
    }
}

/// What to judge after a trial. The parts of one that survived are skipped.
fn parts_or_skip(trial: &Arc<Trial>, parts_of: &Next) -> Vec<Arc<Trial>> {
    if trial.verdict() != Verdict::Survived {
        return parts_of(trial);
    }
    for part in &trial.variants {
        part.update(|outcome| outcome.verdict = Verdict::Skipped);
    }
    Vec::new()
}
