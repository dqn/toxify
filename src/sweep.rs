use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use indexmap::{IndexMap, IndexSet};
use serde::Serialize;

use crate::errors::Result;
use crate::memory::{KnownFile, KnownTest};
use crate::paths::{name_in, text};
use crate::text::{first_line, from_json};
use crate::vitest::{Failure, in_order, ran_out_of_time};

const RUNNER: &str = include_str!("switching_runner.mjs");

/// How long the tests of a file may take for it to be cheap to run all of them again, in milliseconds.
const LONG: f64 = 1000.0;

/// As `SLOW` in the runner.
const SLOW: f64 = 100.0;
const OTHERS: usize = 5;

/// What came of a change in one run of tests that turned on one after another.
#[derive(Clone, Debug)]
pub enum Noticed {
    /// These tests fail with it.
    By(Vec<Failure>),
    /// The tests pass with it. Tells whether any of them reaches it.
    Not { is_reached: bool },
    /// A test does not end with it.
    Late,
    /// What these test files loaded or kept from before can hide it, so they have to load again with it.
    Unsure(Vec<String>),
    /// It has to be tried by itself with these test files, as it cannot be turned on for all that runs.
    Alone(Vec<String>),
}

/// How a test file does without a change.
#[derive(Clone, Copy, Debug)]
pub struct Usual {
    /// How long it takes, in milliseconds, and how often its loops go on.
    pub took: f64,
    pub rounds: u64,
    /// How many workers can run it at once, for the memory that it takes.
    pub fits: usize,
}

/// What a run says of each change, and of the test files.
#[derive(Debug, Default)]
pub struct Swept {
    pub changes: Vec<Noticed>,
    /// The test files that ran, with how long the tests of each took once, in milliseconds.
    pub took: HashMap<String, f64>,
    /// How long they take without their slow tests, as `usualWith` in the runner leaves those out.
    pub quick: HashMap<String, f64>,
    /// The test files in which something fails without a change.
    pub failing: Vec<String>,
    /// How often the loops of each test file go on, in the code that was switched.
    pub rounds: HashMap<String, u64>,
    /// How many of the places the tests of each file reach.
    pub reached: HashMap<String, usize>,
    /// How many tests ran.
    pub ran: usize,
    /// The test files that pass with a change when it is turned on after they loaded. A change is told by
    /// its number, counted from 0, and by the address of its trial once that is known.
    pub passed: HashSet<(usize, String)>,
    /// The tests to leave out when a file loads again with a change: they do not reach it, and take long.
    pub spare: HashMap<(usize, String), HashSet<String>>,
}

/// Where a byte for each change, of which the first is for none, tells whether a test noticed it (1), or
/// it is left out (2).
const NOTICED: &str = "maomao-noticed";

/// That file for the runs that go on in a copy.
pub fn noticed_in(root: &Path) -> PathBuf {
    root.join(".git").join(NOTICED)
}

/// The changes, counted from 0, that no test noticed yet in the run that goes on in the copy.
pub fn unnoticed(root: &Path) -> Vec<usize> {
    let noticed = fs::read(noticed_in(root)).unwrap_or_default();
    noticed.iter().skip(1).enumerate().filter(|(_, byte)| **byte == 0).map(|(index, _)| index).collect()
}

/// Have the run that goes on in the copy leave out these changes, counted from 0.
pub fn leave_out(root: &Path, changes: &[usize]) -> Result<()> {
    let noticed = OpenOptions::new().write(true).open(noticed_in(root))?;
    Ok(changes.iter().try_for_each(|index| noticed.write_all_at(&[2], *index as u64 + 1))?)
}

/// The files by which maomao and the runner in the workers of Vitest talk to each other.
pub struct Plan {
    pub runner: PathBuf,
    /// What the runner reads.
    pub plan: PathBuf,
    log: PathBuf,
    noticed: PathBuf,
    /// Whether that is the file of a run in another copy.
    pub is_shared: bool,
    pub claims: PathBuf,
    /// Where the files are that are to load instead of others.
    pub others: PathBuf,
    /// Whether each worker goes on with other loads after the first one.
    pub reloads: Cell<bool>,
}

/// How many workers share the tests of a file without a change.
const WITHOUT: usize = 4;

/// For how many of its tests each change is expected to need a worker at most. What is left of them has
/// to load again.
const TESTS: usize = 20;

/// The test files whose tests many workers share, each of which has one change on from the start.
#[derive(Serialize)]
pub struct Spread {
    #[serde(skip)]
    pub names: Vec<String>,
    files: Vec<PathBuf>,
    /// The changes to try, which are counted from 1.
    changes: Vec<usize>,
    /// For each change, the line that it is a part of, or 0. The first is for none.
    lines: Vec<usize>,
    before: usize,
}

impl Spread {
    /// `root` is a copy, and `lines` has the line that each change is a part of. They are counted from 0.
    pub fn new(root: &Path, names: Vec<String>, places: &[Option<usize>], lines: &[Option<usize>]) -> Self {
        Self {
            files: names.iter().map(|name| root.join(name)).collect(),
            names,
            changes: places.iter().enumerate().filter(|(_, place)| place.is_some()).map(|(index, _)| index + 1).collect(),
            lines: [0].into_iter().chain(lines.iter().map(|line| line.map_or(0, |line| line + 1))).collect(),
            before: WITHOUT,
        }
    }

    /// How many workers there is something to do for at most, for each of the files.
    pub fn most(&self) -> usize {
        self.before + (self.changes.len() + 2) * TESTS
    }
}

/// Changes, counted from 1, and a test file to load with all of them on.
pub type Pair = (Vec<usize>, String);

/// What a worker loads.
pub struct Load {
    pub pair: Pair,
    /// The tests to leave out.
    pub spare: HashSet<String>,
    /// How long the tests of the file took once, in milliseconds, and how often its loops went on, if all
    /// of them ran.
    pub took: f64,
    pub rounds: Option<u64>,
}

/// The changes to have on, the test file, the tests of it to leave out, how long it takes, and how often its
/// loops go on.
type PlannedLoad<'a> = (&'a [usize], PathBuf, &'a HashSet<String>, f64, Option<u64>);

/// What a run is for.
#[derive(Default)]
pub struct Task<'a> {
    /// Whether to go on with a change that a test noticed.
    pub every: bool,
    /// With any, each run of a test file has the changes on from the start.
    pub loads: &'a [Load],
    pub spread: Option<&'a Spread>,
    /// The tests to leave out when each test tries one change after another.
    pub spare: HashSet<&'a String>,
    /// The places that are each for a file as a whole, with that file.
    pub whole: &'a [(usize, String)],
    /// The test files to leave to workers that share their tests, as soon as those take long.
    pub waits: &'a [String],
    /// Set to go on with what the run before noticed, apart from these changes, which are counted from 1.
    pub doubted: Option<Vec<usize>>,
}

/// What the runner reads.
#[derive(Serialize)]
struct Contents<'a> {
    log: &'a Path,
    noticed: &'a Path,
    /// The place of each change that is to be turned on, which are counted from 1.
    places: Vec<Option<usize>>,
    /// The changes of each place, which are counted from 1 too.
    changes: Vec<Vec<usize>>,
    /// The places that are each for a file as a whole, with that file. A worker loads what is in the directory
    /// `others` instead, by the number of the change.
    whole: Vec<(usize, PathBuf)>,
    others: &'a Path,
    /// Whether to go on with a change that a test noticed.
    every: bool,
    /// When there are any, each worker takes one, of which it notes that in the directory `claims`. Each has
    /// the tests to leave out, and what is usual for the file.
    pairs: Vec<PlannedLoad<'a>>,
    reloads: bool,
    claims: &'a Path,
    spread: Option<&'a Spread>,
    spare: HashSet<&'a String>,
    waits: Vec<PathBuf>,
}

impl Plan {
    /// `root` is a copy. `noticed` is the file of a run in another one with the same changes at the same time.
    pub fn new(root: &Path, noticed: Option<PathBuf>) -> Result<Self> {
        let file = |name: &str| root.join(".git").join(name);
        let own = Self {
            runner: file("maomao-runner.mjs"),
            plan: file("maomao-plan.json"),
            log: file("maomao-log"),
            is_shared: noticed.is_some(),
            noticed: noticed.unwrap_or_else(|| noticed_in(root)),
            claims: file("maomao-claims"),
            others: file("maomao-others"),
            reloads: Cell::new(false),
        };
        fs::write(&own.runner, RUNNER.replace("\"PLAN\"", &serde_json::to_string(&own.plan).expect("a path is JSON")))?;
        Ok(own)
    }

    /// Where code that no test runs notes what it reaches.
    pub fn log(&self) -> &Path {
        &self.log
    }

    /// Get ready for a run. `places` has the place of each change.
    pub fn write<'a>(&self, root: &Path, places: &[Option<usize>], task: Task<'a>) -> Result<()> {
        let Task { every, loads, spread, spare, whole, waits, doubted } = task;
        let most = places.iter().flatten().max().copied().unwrap_or(0);
        let mut changes = vec![Vec::new(); most + 1];
        for (index, place) in places.iter().enumerate() {
            place.iter().for_each(|place| changes[*place].push(index + 1));
        }
        let places = [None].into_iter().chain(places.iter().copied()).collect::<Vec<_>>();
        if let Some(doubted) = doubted {
            let noticed = OpenOptions::new().write(true).open(&self.noticed)?;
            doubted.iter().try_for_each(|id| noticed.write_all_at(&[0], *id as u64))?;
        } else if !(self.is_shared && self.noticed.exists()) {
            fs::write(&self.noticed, vec![0; places.len()])?;
        }
        fs::write(&self.log, "")?;
        let _ = fs::remove_dir_all(&self.claims);
        fs::create_dir(&self.claims)?;
        let pair = |load: &'a Load| (load.pair.0.as_slice(), root.join(&load.pair.1), &load.spare, load.took, load.rounds);
        let pairs = loads.iter().map(pair).collect();
        let contents = Contents {
            log: &self.log,
            noticed: &self.noticed,
            places,
            changes,
            whole: whole.iter().map(|(place, name)| (*place, root.join(name))).collect(),
            others: &self.others,
            every,
            pairs,
            reloads: self.reloads.get(),
            claims: &self.claims,
            spread,
            spare,
            waits: waits.iter().map(|name| root.join(name)).collect(),
        };
        fs::write(&self.plan, serde_json::to_vec(&contents).expect("the plan is JSON"))?;
        Ok(())
    }

    pub fn read(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }
}

/// What the notes of the workers say, where `places` has the place of each change.
#[derive(Default)]
pub struct Notes {
    /// The test files that were to run, unless they run in several projects.
    pub all: Option<Vec<String>>,
    files: HashMap<String, FileNotes>,
    /// The places that something other than a test reached, apart from the loading of test files.
    apart: HashSet<usize>,
    /// The test files that pass when they are loaded with a change on.
    passed: HashSet<(usize, String)>,
    /// The changes that a test file does not reach when it loads without one.
    unreached: HashSet<(usize, String)>,
    /// The test files that passed when they were loaded without a change, each as often as it did.
    pub unchanged: Vec<String>,
    /// What those files did then.
    pub usual: HashMap<String, Usual>,
    /// The changes with which a test does not end.
    pub late: HashSet<usize>,
    spread: HashMap<String, SpreadNotes>,
}

/// What the workers that share the tests of a file say.
#[derive(Default)]
struct SpreadNotes {
    /// How many tests there are.
    tests: Option<usize>,
    /// The places that each test reaches without a change.
    before: HashMap<usize, HashSet<usize>>,
    /// The tests that pass by themselves while another worker runs them too, or "load" for what is
    /// outside of the tests.
    again: HashSet<String>,
    /// The tests that pass with a change.
    with: HashSet<(usize, usize)>,
    /// The places reached outside of the tests, by the change with which nothing failed there.
    whole: HashMap<usize, HashSet<usize>>,
    noticed: HashMap<usize, Vec<(String, Failure)>>,
}

impl SpreadNotes {
    /// Whether every test passed without a change.
    fn is_complete(&self) -> bool {
        self.whole.contains_key(&0) && self.tests == Some(self.before.len())
    }

    /// What the tests notice of a change that need no other test, and do not get in their own way.
    fn failures(&self, id: usize) -> impl Iterator<Item = &Failure> {
        let noticed = self.noticed.get(&id).into_iter().flatten();
        noticed.filter(|(test, _)| self.again.contains(test)).map(|(_, failure)| failure)
    }

    /// Whether the tests reach a place, or None when some of those that do did not pass with the change.
    fn reaches(&self, id: usize, place: usize) -> Option<bool> {
        let is_outside = self.whole.get(&0).is_some_and(|places| places.contains(&place));
        let mut reaching = self.before.iter().filter(|(_, reached)| is_outside || reached.contains(&place)).peekable();
        let is_reached = is_outside || reaching.peek().is_some();
        let passes = reaching.all(|(number, _)| self.with.contains(&(id, *number)));
        (passes && !self.noticed.contains_key(&id) && (!is_outside || self.whole.contains_key(&id))).then_some(is_reached)
    }
}

/// A test that ran without a change.
struct TestNotes {
    took: f64,
    reached: HashSet<usize>,
}

/// What the workers say that ran a test file, each of which runs every test of it until it has to stop.
#[derive(Default)]
struct FileNotes {
    /// By the ID of each.
    tests: IndexMap<String, TestNotes>,
    took: f64,
    rounds: u64,
    /// The projects that it began in, and those in which a worker got to its end.
    started: HashSet<String>,
    ended: HashSet<String>,
    is_failing: bool,
    /// Whether a worker left it to others as it failed without a change, which can be for what that one did before.
    is_stopped: bool,
    /// Whether it is to run once more, by one worker: it fails beside itself.
    is_beside: bool,
    /// Whether it is left to workers that share its tests.
    waits: bool,
    reached: HashSet<usize>,
    outside: HashSet<usize>,
    noticed: HashMap<usize, Vec<Failure>>,
    /// The changes that not every test that reaches them was tried with.
    untried: HashSet<usize>,
}

impl FileNotes {
    fn add(&mut self, id: &str, took: f64, rounds: u64, reached: Vec<usize>) {
        self.reached.extend(&reached);
        if let Some(test) = self.tests.get_mut(id) {
            test.reached.extend(reached);
            return;
        }
        self.took += took;
        self.rounds += rounds;
        self.tests.insert(id.to_owned(), TestNotes { took, reached: reached.into_iter().collect() });
    }

    fn has_ended(&self) -> bool {
        !self.ended.is_empty() && self.started.is_subset(&self.ended) && !self.is_beside && !self.waits
    }

    /// Whether each test that reaches the change, which is at the place, was tried with it.
    fn has_tried(&self, id: usize, place: usize) -> bool {
        self.has_ended() && !self.untried.contains(&id) && !self.outside.contains(&place)
    }

    /// How long the tests take without the slow ones, where there are many times more others.
    fn without_slow(&self) -> f64 {
        let slow: Vec<f64> = self.tests.values().map(|test| test.took).filter(|took| *took > SLOW).collect();
        if slow.len() * (OTHERS + 1) <= self.tests.len() { self.took - slow.iter().sum::<f64>() } else { self.took }
    }

    /// The tests to leave out when the file loads again with a change at the place.
    fn spare(&self, place: usize) -> HashSet<String> {
        if !self.has_ended() || self.is_failing || self.outside.contains(&place) || !self.reached.contains(&place) {
            return HashSet::new();
        }
        spare(self.tests.iter().filter(|(_, test)| !test.reached.contains(&place)).map(|(id, test)| (id.as_str(), test.took)).collect())
    }
}

/// The longest of the tests that do not matter, as long as the others of them take long too.
pub fn spare(mut tests: Vec<(&str, f64)>) -> HashSet<String> {
    tests.sort_by(|(_, one), (_, other)| other.total_cmp(one));
    let mut left: f64 = tests.iter().map(|(_, took)| took).sum();
    let is_over = |(_, took): &&(&str, f64)| {
        left > LONG && {
            left -= took;
            true
        }
    };
    tests.iter().take_while(is_over).map(|(id, _)| (*id).to_owned()).collect()
}

impl Swept {
    /// Add what other test files say, apart from the changes.
    pub fn add(&mut self, other: Self) {
        self.took.extend(other.took);
        self.quick.extend(other.quick);
        self.rounds.extend(other.rounds);
        self.failing.extend(other.failing);
        self.reached.extend(other.reached);
        self.ran += other.ran;
        self.passed.extend(other.passed);
        self.spare.extend(other.spare);
    }
}

/// What two sets of tests say of the same change.
pub fn together(one: Option<&Noticed>, other: Noticed) -> Noticed {
    match (one, other) {
        (None, other) | (_, other @ (Noticed::By(_) | Noticed::Late)) => other,
        (Some(one @ (Noticed::By(_) | Noticed::Late)), _) => one.clone(),
        (Some(Noticed::Unsure(tests)), Noticed::Unsure(others)) => Noticed::Unsure([tests.as_slice(), &others].concat()),
        (Some(Noticed::Unsure(tests) | Noticed::Alone(tests)), Noticed::Unsure(others) | Noticed::Alone(others)) => {
            Noticed::Alone([tests.as_slice(), &others].concat())
        }
        (Some(one @ (Noticed::Unsure(_) | Noticed::Alone(_))), _) => one.clone(),
        (_, other @ (Noticed::Unsure(_) | Noticed::Alone(_))) => other,
        (Some(Noticed::Not { is_reached: one }), Noticed::Not { is_reached: other }) => Noticed::Not { is_reached: *one || other },
    }
}

impl Notes {
    /// `root` is the copy that the tests ran in.
    pub fn read(root: &Path, log: &str) -> Self {
        let mut own = Self::default();
        let within = text(root);
        for line in log.lines() {
            let Ok(entry) = from_json::<serde_json::Value>(line.as_bytes()) else { continue };
            let number = |at: usize| entry[at].as_u64().map(|number| number as usize);
            let numbers =
                |at: usize| entry[at].as_array().into_iter().flatten().filter_map(|one| Some(one.as_u64()? as usize)).collect::<Vec<_>>();
            let project = |at: usize| entry[at].as_str().unwrap_or_default().to_owned();
            let kind = entry[0].as_str().unwrap_or_default();
            if kind == "outside" {
                own.apart.extend(number(1));
                continue;
            }
            if kind == "all" {
                let names = entry[1].as_array().into_iter().flatten().filter_map(|name| Some(name_in(root, name.as_str()?)));
                own.all = Some(names.collect());
                continue;
            }
            let name = name_in(root, entry[1].as_str().unwrap_or_default());
            let spread = own.spread.entry(name.clone()).or_default();
            let notes = own.files.entry(name.clone()).or_default();
            match kind {
                "start" => {
                    notes.rounds += entry[2].as_u64().unwrap_or(0);
                    notes.started.insert(project(3));
                }
                "test" => {
                    let rounds = entry[5].as_u64().unwrap_or(0);
                    notes.add(entry[4].as_str().unwrap_or_default(), entry[2].as_f64().unwrap_or(0.0), rounds, numbers(3));
                }
                "beside" => notes.is_beside = true,
                "waits" => notes.waits = true,
                "untried" => notes.untried.extend(numbers(2)),
                "failing" => notes.is_failing = true,
                "stopped" => notes.is_stopped = true,
                "late" => own.late.extend(number(2)),
                // One that the file does not reach then says nothing.
                "passed" if entry[3] == true => own.passed.extend(number(2).map(|id| (id, name))),
                "unreached" => own.unreached.extend(number(2).map(|id| (id, name))),
                "unchanged" => {
                    own.unchanged.push(name.clone());
                    let usual = entry[2].as_f64().zip(entry[3].as_u64()).zip(number(4));
                    own.usual.extend(usual.map(|((took, rounds), fits)| (name, Usual { took, rounds, fits })));
                }
                "spoilt" => notes.untried.extend(number(2)),
                "doubted" => {
                    notes.untried.extend(number(2));
                    number(2).iter().for_each(|id| drop(notes.noticed.remove(id)));
                }
                "tests" => spread.tests = number(3),
                "before" => {
                    notes.add(entry[6].as_str().unwrap_or_default(), entry[4].as_f64().unwrap_or(0.0), 0, numbers(5));
                    spread.before.extend(number(3).map(|test| (test, numbers(5).into_iter().collect())));
                }
                "again" => spread.again.extend([entry[3].to_string()]),
                "with" if entry[4] == true => spread.with.extend(number(2).zip(number(3))),
                "whole" => {
                    notes.reached.extend(numbers(3));
                    number(2).into_iter().for_each(|id| spread.whole.entry(id).or_default().extend(numbers(3)));
                }
                "noticed" | "fails" => {
                    let is_spread = kind == "fails";
                    let about = &entry[if is_spread { 4 } else { 3 }];
                    let failure = Failure {
                        file: name,
                        line: about["line"].as_u64().unwrap_or(0) as usize,
                        name: about["name"].as_str().unwrap_or_default().to_owned(),
                        message: first_line(about["message"].as_str().unwrap_or_default(), &within),
                    };
                    let Some(id) = number(2) else { continue };
                    if is_spread {
                        spread.noticed.entry(id).or_default().push((entry[3].to_string(), failure));
                    } else {
                        notes.noticed.entry(id).or_default().push(failure);
                    }
                }
                "leaves" | "outside-of" => notes.outside.extend(numbers(2)),
                "end" => {
                    notes.ended.insert(project(3));
                    notes.outside.extend(numbers(2));
                }
                _ => {}
            }
        }
        own
    }

    /// Whether a test file reached the place.
    pub fn reaches(&self, place: usize) -> bool {
        self.files.values().any(|notes| notes.reached.contains(&place) || notes.outside.contains(&place))
    }

    /// Leave out the test files that pass with the changes on that they were loaded with.
    pub fn leave_out_passed(&self, changes: &mut [Noticed]) {
        for (index, noticed) in changes.iter_mut().enumerate() {
            let Noticed::Unsure(tests) = noticed else { continue };
            tests.retain(|name| !self.passed.contains(&(index + 1, name.clone())));
            if tests.is_empty() {
                *noticed = Noticed::Not { is_reached: true };
            }
        }
    }

    /// Add what workers say that loaded the files again and again, and return what passes there, which is
    /// still to be made sure of.
    pub fn add_reloaded(&self, changes: &mut [Noticed]) -> HashSet<(usize, String)> {
        for (index, noticed) in changes.iter_mut().enumerate() {
            let (id, Noticed::Unsure(tests)) = (index + 1, &mut *noticed) else { continue };
            tests.retain(|name| !self.unreached.contains(&(id, name.clone())));
            let is_over = tests.is_empty();
            let failures = distinct(self.files.values().flat_map(|notes| notes.noticed.get(&id)).flatten());
            if self.late.contains(&id) {
                *noticed = Noticed::Late;
            } else if !failures.is_empty() && !ran_out_of_time(&failures) {
                *noticed = Noticed::By(failures);
            } else if is_over {
                *noticed = Noticed::Not { is_reached: true };
            }
        }
        self.passed.iter().map(|(id, name)| (id - 1, name.clone())).collect()
    }

    /// Add what a run with one change for each pair says. `has_ended` tells whether all of them ran.
    pub fn add_loaded(&self, changes: &mut [Noticed], places: &[Option<usize>], has_ended: bool) {
        for (index, noticed) in changes.iter_mut().enumerate() {
            let (id, Noticed::Unsure(tests)) = (index + 1, &*noticed) else { continue };
            let failures = distinct(self.files.values().flat_map(|notes| notes.noticed.get(&id)).flatten());
            let is_apart = places[index].is_none_or(|place| self.apart.contains(&place));
            *noticed = if self.late.contains(&id) {
                Noticed::Late
            // A test can also run out of time as so many run at once.
            } else if !failures.is_empty() && !ran_out_of_time(&failures) {
                Noticed::By(failures)
            } else if !has_ended {
                let left: Vec<String> =
                    tests.iter().filter(|name| is_apart || !self.passed.contains(&(id, (*name).clone()))).cloned().collect();
                if left.is_empty() { Noticed::Not { is_reached: true } } else { Noticed::Unsure(left) }
            } else if failures.is_empty() && !is_apart && tests.iter().all(|name| self.passed.contains(&(id, name.clone()))) {
                Noticed::Not { is_reached: true }
            } else {
                Noticed::Alone(tests.clone())
            };
        }
    }

    /// The test files that failed without a change, where no other worker got to the end to tell whether they always
    /// do, to load as they are.
    pub fn stopped(&self) -> Vec<Load> {
        let is_open = |notes: &FileNotes| notes.is_stopped && !notes.has_ended() && !notes.is_failing && !notes.is_beside && !notes.waits;
        let load = |(name, notes): (&String, &FileNotes)| Load {
            pair: (Vec::new(), name.clone()),
            spare: HashSet::new(),
            took: notes.took,
            rounds: None,
        };
        self.files.iter().filter(|(_, notes)| is_open(notes)).map(load).collect()
    }

    /// Take a test file for one that always fails.
    pub fn leave_out(&mut self, name: &str) {
        self.files.entry(name.to_owned()).or_default().is_failing = true;
    }

    /// Whether all tests of the file passed without a change.
    pub fn is_sure(&self, name: &str) -> bool {
        self.files.get(name).is_some_and(|notes| notes.has_ended() && !notes.is_failing)
    }

    /// The test files that any worker said something of.
    pub fn names(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }

    /// The test files that fail beside themselves, which one worker is to run again.
    pub fn beside(&self) -> Vec<String> {
        let mut names: Vec<_> = self.files.iter().filter(|(_, notes)| notes.is_beside).map(|(name, _)| name.clone()).collect();
        names.sort();
        names
    }

    /// The changes, counted from 1, that none but these files noticed.
    pub fn noticed_by(&self, tests: &[String]) -> Vec<usize> {
        let spread = self.spread.iter().flat_map(|(name, notes)| notes.noticed.keys().map(move |id| (name, *id)));
        let all = self.files.iter().flat_map(|(name, notes)| notes.noticed.keys().map(move |id| (name, *id))).chain(spread);
        let (own, others): (Vec<_>, Vec<_>) = all.partition(|(name, _)| tests.contains(name));
        let others: HashSet<usize> = others.into_iter().map(|(_, id)| id).collect();
        own.into_iter().map(|(_, id)| id).filter(|id| !others.contains(id)).collect::<HashSet<_>>().into_iter().collect()
    }

    /// What is left to run when this run was ended before all was done, with what the workers noted of the other
    /// files. None when that cannot be told.
    pub fn left(&self, root: &Path, log: &str) -> Option<(Vec<String>, String)> {
        let has_ended = |name: &String| self.files.get(name).is_some_and(FileNotes::has_ended);
        let (ended, left): (Vec<_>, Vec<_>) = self.all.clone()?.into_iter().partition(has_ended);
        let is_kept = |line: &&str| {
            let Ok(entry) = from_json::<serde_json::Value>(line.as_bytes()) else { return false };
            let is_over = |name: &str| !left.contains(&name_in(root, name));
            entry[0] == "outside" || (entry[0] != "late" && entry[1].as_str().is_some_and(is_over))
        };
        let kept = log.lines().filter(is_kept).map(|line| format!("{line}\n")).collect();
        (!ended.is_empty() && !left.is_empty()).then_some((left, kept))
    }

    /// The test files that are left to workers that share their tests.
    pub fn waiting(&self) -> Vec<String> {
        let mut names: Vec<_> =
            self.files.iter().filter(|(_, notes)| notes.waits && !notes.is_beside).map(|(name, _)| name.clone()).collect();
        names.sort();
        names
    }

    /// What the tests of these files reach, for later runs. `changes` has the name of each change, and where
    /// it is.
    pub fn known(&self, tests: &[String], changes: &[(String, usize)]) -> HashMap<String, KnownFile> {
        // Nobody can tell which test reached those.
        let changes: Vec<_> = changes.iter().filter(|(_, place)| !self.apart.contains(place)).collect();
        let at =
            |places: &HashSet<usize>| changes.iter().filter(|(_, place)| places.contains(place)).map(|(name, _)| name.clone()).collect();
        let of = |name: &String| {
            let notes = self.files.get(name)?;
            let shared = self.spread.get(name).filter(|shared| shared.is_complete() && !notes.is_failing);
            let outside = shared.and_then(|shared| shared.whole.get(&0)).or_else(|| self.is_sure(name).then_some(&notes.outside))?;
            let known = changes.iter().map(|(name, _)| name.clone()).collect();
            let test = |(id, test): (&String, &TestNotes)| KnownTest { id: id.clone(), took: test.took, reached: at(&test.reached) };
            let own = KnownFile { known, outside: at(outside), tests: notes.tests.iter().map(test).collect(), ..KnownFile::default() };
            Some((name.clone(), own))
        };
        tests.iter().filter_map(of).collect()
    }

    /// What the workers that shared the tests of these files say of the changes, or None when the tests do
    /// not pass that way without a change.
    pub fn sum_up_spread(&self, places: &[Option<usize>], tests: &[String]) -> Option<Vec<Noticed>> {
        let files: Vec<(&String, &SpreadNotes)> = tests.iter().map(|name| Some((name, self.spread.get(name)?))).collect::<Option<_>>()?;
        if files.iter().any(|(name, notes)| self.files[*name].is_failing || !notes.is_complete()) {
            return None;
        }
        let of = |(index, place): (usize, &Option<usize>)| {
            let id = index + 1;
            let failures = distinct(files.iter().flat_map(|(_, notes)| notes.failures(id)));
            if self.late.contains(&id) {
                return Noticed::Late;
            } else if !failures.is_empty() {
                return Noticed::By(failures);
            }
            let Some(place) = place.filter(|place| !self.apart.contains(place)) else { return Noticed::Alone(tests.to_vec()) };
            let reaches: Vec<_> = files.iter().map(|(name, notes)| (*name, notes.reaches(id, place))).collect();
            let unsure: Vec<String> = reaches.iter().filter(|(_, reaches)| reaches.is_none()).map(|(name, _)| (*name).clone()).collect();
            if unsure.is_empty() {
                Noticed::Not { is_reached: reaches.iter().any(|(_, reaches)| *reaches == Some(true)) }
            } else {
                Noticed::Unsure(unsure)
            }
        };
        Some(places.iter().enumerate().map(of).collect())
    }

    /// What it all says of the changes. `tests` are the files that were to run, apart from those that another
    /// run goes on with, and `repeats` tells whether nothing else loads the changed files.
    pub fn sum_up(&self, places: &[Option<usize>], tests: &[String], repeats: bool) -> Swept {
        let failing = |name: &String| self.files.get(name).is_some_and(|notes| notes.is_failing);
        let used: Vec<&String> = tests.iter().filter(|name| !failing(name)).collect();
        let of = |(index, place): (usize, &Option<usize>)| {
            let id = index + 1;
            let noticed =
                self.files.values().filter(|notes| !notes.is_failing && !notes.is_beside).filter_map(|notes| notes.noticed.get(&id));
            let failures = distinct(noticed.flatten());
            if self.late.contains(&id) {
                return Noticed::Late;
            } else if !failures.is_empty() {
                return Noticed::By(failures);
            }
            let Some(place) = place.filter(|place| repeats && !self.apart.contains(place)) else {
                return Noticed::Alone(used.iter().map(|name| (*name).clone()).collect());
            };
            let has_tried = |notes: &FileNotes| notes.has_tried(id, place);
            let reaches = |name: &&String| self.files.get(*name).is_none_or(|notes| !has_tried(notes) || notes.reached.contains(&place));
            let reaching: Vec<&String> = used.iter().copied().filter(reaches).collect();
            if reaching.is_empty() {
                return Noticed::Not { is_reached: false };
            }
            // A test passed with it, but what an earlier run of the test left, such as in a cache, can be why.
            Noticed::Unsure(reaching.into_iter().cloned().collect())
        };
        let mut passed = HashSet::new();
        for (name, notes) in self.files.iter().filter(|(_, notes)| notes.has_ended()) {
            let is_tried = |id: usize, place: usize| notes.reached.contains(&place) && notes.has_tried(id, place);
            let tried = places.iter().enumerate().filter(|(index, place)| place.is_some_and(|place| is_tried(index + 1, place)));
            passed.extend(tried.filter(|(index, _)| !notes.noticed.contains_key(&(index + 1))).map(|(index, _)| (index, name.clone())));
        }
        let mut spare = HashMap::new();
        for (name, notes) in self.files.iter().filter(|(_, notes)| notes.took > LONG) {
            let of = |(index, place): (usize, &Option<usize>)| Some(((index, name.clone()), notes.spare((*place)?)));
            spare.extend(places.iter().enumerate().filter_map(of).filter(|(_, tests)| !tests.is_empty()));
        }
        Swept {
            passed,
            spare,
            changes: places.iter().enumerate().map(of).collect(),
            took: self.files.iter().map(|(name, notes)| (name.clone(), notes.took)).collect(),
            quick: self.files.iter().map(|(name, notes)| (name.clone(), notes.without_slow())).collect(),
            rounds: self.files.iter().filter(|(name, _)| self.is_sure(name)).map(|(name, notes)| (name.clone(), notes.rounds)).collect(),
            failing: tests.iter().filter(|name| failing(name)).cloned().collect(),
            reached: self.files.iter().map(|(name, notes)| (name.clone(), notes.reached.len())).collect(),
            ran: self.files.values().map(|notes| notes.tests.len()).sum(),
        }
    }
}

/// Each of them once, since several workers can notice the same.
fn distinct<'a>(failures: impl Iterator<Item = &'a Failure>) -> Vec<Failure> {
    in_order(failures.collect::<IndexSet<_>>().into_iter().cloned().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swept(log: &str, places: &[Option<usize>]) -> Vec<Noticed> {
        let tests = ["all", "one", "quick"].map(|name| format!("{name}.test.ts"));
        Notes::read(Path::new("/copy"), log).sum_up(places, &tests, true).changes
    }

    #[test]
    fn loads_each_test_file_again_that_reaches_a_change_also_when_it_takes_long() {
        let log = r#"["test","/copy/all.test.ts",1500,[1,2,3]]
["end","/copy/all.test.ts",[]]
["test","/copy/one.test.ts",1500,[1,4]]
["end","/copy/one.test.ts",[]]
["test","/copy/quick.test.ts",10,[1]]
["end","/copy/quick.test.ts",[]]
"#;
        let found = swept(log, &[Some(1), Some(4), Some(5)]);
        assert!(matches!(&found[0], Noticed::Unsure(tests) if tests[..] == ["all.test.ts", "one.test.ts", "quick.test.ts"]), "{found:?}");
        assert!(matches!(&found[1], Noticed::Unsure(tests) if tests[..] == ["one.test.ts"]), "{found:?}");
        assert!(matches!(found[2], Noticed::Not { is_reached: false }), "{found:?}");
    }

    #[test]
    fn tells_once_of_what_two_workers_noticed() {
        let log = r#"["test","/copy/one.test.ts",10,[1]]
["noticed","/copy/one.test.ts",1,{"line":6,"name":"clamp","message":"no"}]
["noticed","/copy/one.test.ts",1,{"line":9,"name":"clamp","message":"no"}]
["noticed","/copy/one.test.ts",1,{"line":6,"name":"clamp","message":"no"}]
["end","/copy/one.test.ts",[]]
"#;
        let found = swept(log, &[Some(1)]);
        assert!(matches!(&found[0], Noticed::By(failures) if failures.iter().map(|one| one.line).eq([6, 9])), "{found:?}");
    }

    #[test]
    fn leaves_out_the_longest_tests_that_do_not_reach_a_change_when_a_file_loads_again() {
        let log = r#"["test","/copy/all.test.ts",900,[1],"reaches"]
["test","/copy/all.test.ts",2000,[2],"long"]
["test","/copy/all.test.ts",700,[],"shorter"]
["test","/copy/all.test.ts",600,[3],"shortest"]
["end","/copy/all.test.ts",[4]]
["test","/copy/one.test.ts",1500,[1],"only"]
["end","/copy/one.test.ts",[]]
["test","/copy/quick.test.ts",5,[1],"one"]
["test","/copy/quick.test.ts",900,[],"two"]
["end","/copy/quick.test.ts",[]]
"#;
        let tests = ["all", "one", "quick"].map(|name| format!("{name}.test.ts"));
        let swept = Notes::read(Path::new("/copy"), log).sum_up(&[Some(1), Some(4), None], &tests, true);
        // What the loading of the file reaches can matter to every test.
        let expected = [((0, tests[0].clone()), HashSet::from(["long", "shorter"].map(str::to_owned)))];
        assert_eq!(swept.spare, HashMap::from(expected));
    }

    #[test]
    fn counts_what_a_shared_test_notices_once_it_also_passes_beside_itself() {
        let log = r#"["tests","/copy/slow.test.ts",0,3]
["before","/copy/slow.test.ts",0,0,1500,[1,2]]
["before","/copy/slow.test.ts",0,1,1500,[1,3]]
["before","/copy/slow.test.ts",0,2,1500,[]]
["whole","/copy/slow.test.ts",0,[]]
["fails","/copy/slow.test.ts",1,"0",{"line":4,"name":"one","message":"wrong"}]
["fails","/copy/slow.test.ts",2,"1",{"line":9,"name":"two","message":"wrong"}]
["again","/copy/slow.test.ts",0,"0"]
["with","/copy/slow.test.ts",3,1,true]
["whole","/copy/slow.test.ts",3,[]]
"#;
        let notes = Notes::read(Path::new("/copy"), log);
        let tests = ["slow.test.ts".to_owned()];
        let found = notes.sum_up_spread(&[Some(1), Some(1), Some(3), Some(2), Some(4)], &tests).unwrap();
        assert!(matches!(&found[0], Noticed::By(failures) if failures[0].name == "one"), "{found:?}");
        assert!(matches!(&found[1], Noticed::Unsure(_)), "{found:?}");
        assert!(matches!(&found[2], Noticed::Not { is_reached: true }), "{found:?}");
        assert!(matches!(&found[3], Noticed::Unsure(_)), "not tried: {found:?}");
        assert!(matches!(&found[4], Noticed::Not { is_reached: false }), "{found:?}");

        let failing = Notes::read(Path::new("/copy"), &format!("{log}[\"failing\",\"/copy/slow.test.ts\"]\n"));
        assert!(failing.sum_up_spread(&[Some(1)], &tests).is_none());
    }

    #[test]
    fn loads_a_test_file_again_however_long_it_takes_when_it_did_not_try_the_change() {
        let log = r#"["test","/copy/all.test.ts",10,[1,2,3]]
["end","/copy/all.test.ts",[]]
["test","/copy/one.test.ts",1500,[2]]
["end","/copy/one.test.ts",[1]]
["test","/copy/quick.test.ts",1500,[2]]
["spoilt","/copy/quick.test.ts",1]
["end","/copy/quick.test.ts",[]]
"#;
        let found = swept(log, &[Some(1)]);
        assert!(matches!(&found[0], Noticed::Unsure(tests) if tests[..] == ["all.test.ts", "one.test.ts", "quick.test.ts"]), "{found:?}");
    }
}
