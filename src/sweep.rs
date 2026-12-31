use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::errors::Result;
use crate::paths::{name_in, text};
use crate::text::first_line;
use crate::vitest::{Failure, in_order, ran_out_of_time};

const RUNNER: &str = include_str!("switching_runner.mjs");

/// How long the tests of a file may take for it to be cheap to load again, in milliseconds.
const LONG: f64 = 1000.0;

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

/// What a run says of each change, and of the test files.
#[derive(Debug, Default)]
pub struct Swept {
    pub changes: Vec<Noticed>,
    /// The test files that ran, with how long the tests of each took once, in milliseconds.
    pub took: HashMap<String, f64>,
    /// The test files in which something fails without a change.
    pub failing: Vec<String>,
    /// How many of the places the tests of each file reach.
    pub reached: HashMap<String, usize>,
    /// How many tests ran.
    pub ran: usize,
}

/// Where a byte for each change, of which the first is for none, tells whether a test noticed it (1), or
/// it is left out (2).
const NOTICED: &str = "karaburi-noticed";

/// The changes, counted from 0, that no test noticed yet in the run that goes on in the copy.
pub fn unnoticed(root: &Path) -> Vec<usize> {
    let noticed = fs::read(root.join(".git").join(NOTICED)).unwrap_or_default();
    noticed.iter().skip(1).enumerate().filter(|(_, byte)| **byte == 0).map(|(index, _)| index).collect()
}

/// Have the run that goes on in the copy leave out these changes, counted from 0.
pub fn leave_out(root: &Path, changes: &[usize]) -> Result<()> {
    let noticed = OpenOptions::new().write(true).open(root.join(".git").join(NOTICED))?;
    Ok(changes.iter().try_for_each(|index| noticed.write_all_at(&[2], *index as u64 + 1))?)
}

/// The files by which karaburi and the runner in the workers of Vitest talk to each other.
pub struct Plan {
    pub runner: PathBuf,
    plan: PathBuf,
    log: PathBuf,
    noticed: PathBuf,
    claims: PathBuf,
}

/// A change, counted from 1, and a test file to load with it on.
pub type Pair = (usize, String);

/// What the runner reads.
#[derive(Serialize)]
struct Contents<'a> {
    log: &'a Path,
    noticed: &'a Path,
    /// The place of each change that is to be turned on, which are counted from 1.
    places: Vec<Option<usize>>,
    /// The changes of each place, which are counted from 1 too.
    changes: Vec<Vec<usize>>,
    /// Whether to go on with a change that a test noticed.
    every: bool,
    /// When there are any, each worker takes one, of which it notes that in the directory `claims`.
    pairs: Vec<(usize, PathBuf)>,
    claims: &'a Path,
}

impl Plan {
    /// `root` is a copy.
    pub fn new(root: &Path) -> Result<Self> {
        let file = |name: &str| root.join(".git").join(name);
        let own = Self {
            runner: file("karaburi-runner.mjs"),
            plan: file("karaburi-plan.json"),
            log: file("karaburi-log"),
            noticed: file(NOTICED),
            claims: file("karaburi-claims"),
        };
        fs::write(&own.runner, RUNNER.replace("\"PLAN\"", &serde_json::to_string(&own.plan).expect("a path is JSON")))?;
        Ok(own)
    }

    /// Where code that no test runs notes what it reaches.
    pub fn log(&self) -> &Path {
        &self.log
    }

    /// Get ready for a run. `places` has the place of each change. With `pairs`, each run of a test file
    /// has the change on from the start.
    pub fn write(&self, root: &Path, places: &[Option<usize>], every: bool, pairs: &[Pair]) -> Result<()> {
        let most = places.iter().flatten().max().copied().unwrap_or(0);
        let mut changes = vec![Vec::new(); most + 1];
        for (index, place) in places.iter().enumerate() {
            place.iter().for_each(|place| changes[*place].push(index + 1));
        }
        let places = [None].into_iter().chain(places.iter().copied()).collect::<Vec<_>>();
        fs::write(&self.noticed, vec![0; places.len()])?;
        fs::write(&self.log, "")?;
        let _ = fs::remove_dir_all(&self.claims);
        fs::create_dir(&self.claims)?;
        let pairs = pairs.iter().map(|(id, name)| (*id, root.join(name))).collect();
        let contents = Contents { log: &self.log, noticed: &self.noticed, places, changes, every, pairs, claims: &self.claims };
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
    files: HashMap<String, FileNotes>,
    /// The places that something other than a test reached, apart from the loading of test files.
    apart: HashSet<usize>,
    /// The test files that pass when they are loaded with a change on.
    passed: HashSet<Pair>,
    /// The changes with which a test does not end.
    pub late: HashSet<usize>,
}

#[derive(Default)]
struct FileNotes {
    took: f64,
    ran: usize,
    has_ended: bool,
    is_failing: bool,
    reached: HashSet<usize>,
    outside: HashSet<usize>,
    noticed: HashMap<usize, Vec<Failure>>,
    /// Whether a test failed without a change after it had passed.
    spoilt: bool,
}

impl Notes {
    /// `root` is the copy that the tests ran in.
    pub fn read(root: &Path, log: &str) -> Self {
        let mut own = Self::default();
        let within = text(root);
        for line in log.lines() {
            let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else { continue };
            let number = |at: usize| entry[at].as_u64().map(|number| number as usize);
            let numbers =
                |at: usize| entry[at].as_array().into_iter().flatten().filter_map(|one| Some(one.as_u64()? as usize)).collect::<Vec<_>>();
            let kind = entry[0].as_str().unwrap_or_default();
            if kind == "outside" {
                own.apart.extend(number(1));
                continue;
            }
            let name = name_in(root, entry[1].as_str().unwrap_or_default());
            let notes = own.files.entry(name.clone()).or_default();
            match kind {
                "test" => {
                    notes.took += entry[2].as_f64().unwrap_or(0.0);
                    notes.ran += 1;
                    notes.reached.extend(numbers(3));
                }
                "failing" => notes.is_failing = true,
                "late" => own.late.extend(number(2)),
                // One that the file does not reach then says nothing.
                "passed" if entry[3] == true => own.passed.extend(number(2).map(|id| (id, name))),
                "spoilt" => notes.spoilt = true,
                "noticed" => {
                    let failure = Failure {
                        file: name,
                        line: entry[3]["line"].as_u64().unwrap_or(0) as usize,
                        name: entry[3]["name"].as_str().unwrap_or_default().to_owned(),
                        message: first_line(entry[3]["message"].as_str().unwrap_or_default(), &within),
                    };
                    number(2).into_iter().for_each(|id| notes.noticed.entry(id).or_default().push(failure.clone()));
                }
                "end" => {
                    notes.has_ended = true;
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

    /// Add what a run with pairs says. `has_ended` tells whether all of them ran.
    pub fn add_loaded(&self, changes: &mut [Noticed], places: &[Option<usize>], has_ended: bool) {
        for (index, noticed) in changes.iter_mut().enumerate() {
            let (id, Noticed::Unsure(tests)) = (index + 1, &*noticed) else { continue };
            let failures = in_order(self.files.values().flat_map(|notes| notes.noticed.get(&id)).flatten().cloned().collect());
            let is_apart = places[index].is_none_or(|place| self.apart.contains(&place));
            *noticed = if self.late.contains(&id) {
                Noticed::Late
            // A test can also run out of time as so many run at once.
            } else if !failures.is_empty() && !ran_out_of_time(&failures) {
                Noticed::By(failures)
            } else if !has_ended {
                continue;
            } else if failures.is_empty() && !is_apart && tests.iter().all(|name| self.passed.contains(&(id, name.clone()))) {
                Noticed::Not { is_reached: true }
            } else {
                Noticed::Alone(tests.clone())
            };
        }
    }

    /// What it all says of the changes. `tests` are the files that were to run, and `repeats` tells
    /// whether nothing else loads the changed files.
    pub fn sum_up(&self, places: &[Option<usize>], tests: &[String], repeats: bool) -> Swept {
        let failing = |name: &String| self.files.get(name).is_some_and(|notes| notes.is_failing);
        let used: Vec<&String> = tests.iter().filter(|name| !failing(name)).collect();
        let of = |(index, place): (usize, &Option<usize>)| {
            let id = index + 1;
            let noticed = used.iter().filter_map(|name| self.files.get(*name)?.noticed.get(&id));
            let failures: Vec<Failure> = noticed.flatten().cloned().collect();
            if self.late.contains(&id) {
                return Noticed::Late;
            } else if !failures.is_empty() {
                return Noticed::By(in_order(failures));
            }
            let Some(place) = place.filter(|place| repeats && !self.apart.contains(place)) else {
                return Noticed::Alone(used.iter().map(|name| (*name).clone()).collect());
            };
            let has_tried = |notes: &FileNotes| notes.has_ended && !notes.spoilt && !notes.outside.contains(&place);
            let reaches = |name: &&String| self.files.get(*name).is_none_or(|notes| !has_tried(notes) || notes.reached.contains(&place));
            let reaching: Vec<&String> = used.iter().copied().filter(reaches).collect();
            if reaching.is_empty() {
                return Noticed::Not { is_reached: false };
            }
            // A test passed with it, but what an earlier run of the test left can be why. For a file that
            // takes long, that has to do, unless no other one runs more of the code.
            let most = reaching.iter().filter_map(|name| Some((self.files.get(*name)?.reached.len(), *name))).max().map(|(_, name)| name);
            let is_wanted =
                |name: &&String| Some(*name) == most || self.files.get(*name).is_none_or(|notes| !has_tried(notes) || notes.took < LONG);
            Noticed::Unsure(reaching.into_iter().filter(is_wanted).cloned().collect())
        };
        Swept {
            changes: places.iter().enumerate().map(of).collect(),
            took: self.files.iter().map(|(name, notes)| (name.clone(), notes.took)).collect(),
            failing: tests.iter().filter(|name| failing(name)).cloned().collect(),
            reached: self.files.iter().map(|(name, notes)| (name.clone(), notes.reached.len())).collect(),
            ran: self.files.values().map(|notes| notes.ran).sum(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swept(log: &str, places: &[Option<usize>]) -> Vec<Noticed> {
        let tests = ["all", "one", "quick"].map(|name| format!("{name}.test.ts"));
        Notes::read(Path::new("/copy"), log).sum_up(places, &tests, true).changes
    }

    #[test]
    fn loads_a_test_file_that_takes_long_again_only_when_no_other_runs_more_of_the_code() {
        let log = r#"["test","/copy/all.test.ts",1500,[1,2,3]]
["end","/copy/all.test.ts",[]]
["test","/copy/one.test.ts",1500,[1,4]]
["end","/copy/one.test.ts",[]]
["test","/copy/quick.test.ts",10,[1]]
["end","/copy/quick.test.ts",[]]
"#;
        let found = swept(log, &[Some(1), Some(4), Some(5)]);
        assert!(matches!(&found[0], Noticed::Unsure(tests) if tests[..] == ["all.test.ts", "quick.test.ts"]), "{found:?}");
        assert!(matches!(&found[1], Noticed::Unsure(tests) if tests[..] == ["one.test.ts"]), "{found:?}");
        assert!(matches!(found[2], Noticed::Not { is_reached: false }), "{found:?}");
    }

    #[test]
    fn loads_a_test_file_again_however_long_it_takes_when_it_did_not_try_the_change() {
        let log = r#"["test","/copy/all.test.ts",10,[1,2,3]]
["end","/copy/all.test.ts",[]]
["test","/copy/one.test.ts",1500,[2]]
["end","/copy/one.test.ts",[1]]
["test","/copy/quick.test.ts",1500,[2]]
["spoilt","/copy/quick.test.ts",9]
["end","/copy/quick.test.ts",[]]
"#;
        let found = swept(log, &[Some(1)]);
        assert!(matches!(&found[0], Noticed::Unsure(tests) if tests[..] == ["all.test.ts", "one.test.ts", "quick.test.ts"]), "{found:?}");
    }
}
