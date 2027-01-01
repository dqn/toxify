//! Which tests reach which changes, as far as earlier runs on the same code found.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::files::{FileKind, file_kind, is_fixture};
use crate::paths::node;
use crate::store::digest;
use crate::sweep::spare;
use crate::text::pattern;

/// For how many states of the code it stays.
const STATES: usize = 8;

pattern! {
    SNAPSHOTS = r"(^|/)__snapshots__/([^/]+)\.snap$";
    // Variables that tests and tools often go by.
    TOLD = r"^(NODE_ENV|NODE_OPTIONS|CI|TZ|LANG|LC_ALL|VITEST.*|VITE_.*)$";
}

/// A test that passed, and the changes that it reached.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct KnownTest {
    pub id: String,
    /// In milliseconds.
    pub took: f64,
    pub reached: BTreeSet<String>,
}

/// A test file of which all tests passed.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct KnownFile {
    /// What tells its text, which `Memory::note` fills in.
    pub text: String,
    /// The changes that there were to reach.
    pub known: BTreeSet<String>,
    /// Those that something other than a test reached, such as the loading of the file.
    pub outside: BTreeSet<String>,
    pub tests: Vec<KnownTest>,
}

impl KnownFile {
    /// Add what another run of the same file found. One of them can have left some tests out.
    fn add(&mut self, other: Self) {
        self.known.extend(other.known);
        self.outside.extend(other.outside);
        for test in other.tests {
            match self.tests.iter_mut().find(|own| own.id == test.id) {
                Some(own) => {
                    own.took = test.took;
                    own.reached.extend(test.reached);
                }
                None => self.tests.push(test),
            }
        }
    }
}

/// What is known of one state of everything but the test files.
pub struct Memory {
    file: PathBuf,
    /// What tells the text of each test file, with its snapshots.
    texts: HashMap<String, String>,
    files: Mutex<HashMap<String, KnownFile>>,
}

/// What a run need not do.
#[derive(Debug, Default)]
pub struct Recalled {
    /// The test files that reach no change.
    pub idle: Vec<String>,
    /// Of others, the tests to leave out: they reach none, and take long.
    pub spare: HashMap<String, HashSet<String>>,
    /// What the workers would have noted of all of them.
    pub notes: String,
}

impl Memory {
    /// `tree` has the entries of the commit, as `ls-tree` gives them, and `others` tells of what Git ignores.
    pub fn load(dir: &Path, tree: &[String], directory: &Path, others: &[String]) -> Self {
        let mut texts: HashMap<String, Vec<&str>> = HashMap::new();
        let mut rest: Vec<String> = Vec::new();
        for entry in tree {
            let name = entry.split_once('\t').map_or("", |(_, name)| name);
            let test = SNAPSHOTS.captures(name).map(|found| name.replace(&found[0], &format!("{}{}", &found[1], &found[2])));
            let test = test.unwrap_or_else(|| name.to_owned());
            if file_kind(&test) == FileKind::Test && !is_fixture(&test) {
                texts.entry(test).or_default().push(entry);
            } else {
                rest.push(entry.clone());
            }
        }
        rest.extend_from_slice(others);
        let text = |value: OsString| value.to_string_lossy().into_owned();
        let mut told: Vec<_> =
            env::vars_os().map(|(name, value)| (text(name), text(value))).filter(|(name, _)| TOLD.is_match(name)).collect();
        told.sort();
        rest.push(format!("{} {told:?} {:?}", directory.display(), node().ok()));
        // Another karaburi can put the changes elsewhere.
        rest.extend(env::current_exe().and_then(fs::metadata).map(|own| format!("{} {} {}", own.size(), own.mtime(), own.mtime_nsec())));
        let file = dir.join(format!("{}.json", digest(rest.iter().map(String::as_str))));
        let files = fs::read(&file).ok().and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default();
        Self { file, texts: texts.into_iter().map(|(name, entries)| (name, digest(entries))).collect(), files: Mutex::new(files) }
    }

    /// What is known of these test files, where `changes` are to be tried. `whole` are the ones to run in
    /// whole or not at all, and `path` gives the full path of a file.
    pub fn recall(&self, tests: &[String], changes: &BTreeSet<String>, whole: &[String], path: impl Fn(&str) -> PathBuf) -> Recalled {
        let files = self.files.lock().unwrap();
        let mut found = Recalled::default();
        for name in tests {
            let Some(own) = files.get(name).filter(|own| self.texts.get(name) == Some(&own.text) && changes.is_subset(&own.known)) else {
                continue;
            };
            if !own.outside.is_disjoint(changes) {
                continue;
            }
            let idle: Vec<&KnownTest> = own.tests.iter().filter(|test| test.reached.is_disjoint(changes)).collect();
            let is_idle = idle.len() == own.tests.len();
            let left_out = if is_idle { HashSet::new() } else { spare(idle.iter().map(|test| (test.id.as_str(), test.took)).collect()) };
            if !is_idle && (left_out.is_empty() || whole.contains(name)) {
                continue;
            }
            for test in idle.iter().filter(|test| is_idle || left_out.contains(&test.id)) {
                found.notes += &format!("{}\n", json!(["test", path(name), test.took, [], test.id]));
            }
            if is_idle {
                found.notes += &format!("{}\n", json!(["end", path(name), []]));
                found.idle.push(name.clone());
            } else {
                found.spare.insert(name.clone(), left_out);
            }
        }
        found
    }

    /// Note what a run found of test files.
    pub fn note(&self, found: HashMap<String, KnownFile>) {
        let mut files = self.files.lock().unwrap();
        for (name, mut one) in found {
            let Some(text) = self.texts.get(&name) else { continue };
            one.text.clone_from(text);
            match files.get_mut(&name).filter(|own| own.text == *text) {
                Some(own) => own.add(one),
                None => drop(files.insert(name, one)),
            }
        }
        // The next run does without what cannot be written.
        let _ = self.write(&files);
    }

    fn write(&self, files: &HashMap<String, KnownFile>) -> std::io::Result<()> {
        let dir = self.file.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let new = self.file.with_extension(format!("{}.new", std::process::id()));
        fs::write(&new, serde_json::to_vec(files)?)?;
        fs::rename(&new, &self.file)?;
        let mut states: Vec<_> = fs::read_dir(dir)?
            .filter_map(|entry| Some((entry.as_ref().ok()?.metadata().ok()?.modified().ok()?, entry.ok()?.path())))
            .collect();
        states.sort();
        for (_, old) in &states[..states.len().saturating_sub(STATES)] {
            fs::remove_file(old)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE: [&str; 4] = ["1\tsrc/a.ts", "2\tsrc/a.test.ts", "3\tsrc/__snapshots__/a.test.ts.snap", "4\tsrc/b.test.ts"];

    fn load(dir: &Path, tree: &[&str]) -> Memory {
        Memory::load(dir, &tree.iter().map(|entry| (*entry).to_owned()).collect::<Vec<_>>(), Path::new("src"), &[])
    }

    fn names(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// The test files that reach none of the changes, and the tests to leave out of the others.
    fn recall(memory: &Memory, changes: &[&str], whole: &[&str]) -> (Vec<String>, Vec<String>) {
        let tests = ["src/a.test.ts", "src/b.test.ts"].map(str::to_owned);
        let whole: Vec<String> = whole.iter().map(|name| (*name).to_owned()).collect();
        let found = memory.recall(&tests, &names(changes), &whole, |name| Path::new("/copy").join(name));
        assert_eq!(found.notes.lines().filter(|line| line.starts_with(r#"["end""#)).count(), found.idle.len());
        (found.idle, found.spare.into_values().flatten().collect())
    }

    fn found() -> HashMap<String, KnownFile> {
        let test = |id: &str, took: f64, reached: &[&str]| KnownTest { id: id.to_owned(), took, reached: names(reached) };
        let tests = vec![test("quick", 5.0, &["one"]), test("long", 2000.0, &["two"])];
        let file = KnownFile { known: names(&["one", "two", "three", "four"]), outside: names(&["four"]), tests, ..KnownFile::default() };
        HashMap::from([("src/a.test.ts".to_owned(), file)])
    }

    #[test]
    fn leaves_out_what_reaches_no_change() {
        let dir = tempfile::tempdir().unwrap();
        load(dir.path(), &TREE).note(found());
        let memory = load(dir.path(), &TREE);
        let idle = (vec!["src/a.test.ts".to_owned()], vec![]);
        let all = (vec![], vec![]);
        assert_eq!(recall(&memory, &["three"], &[]), idle);
        assert_eq!(recall(&memory, &["one", "three"], &[]), (vec![], vec!["long".to_owned()]));
        assert_eq!(recall(&memory, &["one"], &["src/a.test.ts"]), all);
        // The one that does not reach it is quick.
        assert_eq!(recall(&memory, &["two"], &[]), all);
        for changes in [["three", "four"], ["three", "new"]] {
            assert_eq!(recall(&memory, &changes, &[]), all);
        }
    }

    #[test]
    fn forgets_a_test_file_when_it_changes_and_all_of_them_with_other_files() {
        let dir = tempfile::tempdir().unwrap();
        load(dir.path(), &TREE).note(found());
        let is_known = |tree: &[&str]| !recall(&load(dir.path(), tree), &["three"], &[]).0.is_empty();
        let with = |at: usize, entry| {
            let mut tree = TREE;
            tree[at] = entry;
            tree
        };
        assert!(is_known(&with(3, "5\tsrc/b.test.ts")));
        assert!(is_known(&[&TREE[..], &["5\tsrc/c.test.ts"]].concat()));
        assert!(!is_known(&with(0, "5\tsrc/a.ts")));
        assert!(!is_known(&with(1, "5\tsrc/a.test.ts")));
        assert!(!is_known(&with(2, "5\tsrc/__snapshots__/a.test.ts.snap")));
        assert!(!is_known(&[&TREE[..], &["5\tsrc/__fixtures__/c.test.ts"]].concat()));
    }

    #[test]
    fn adds_what_a_run_without_some_of_the_tests_found() {
        let dir = tempfile::tempdir().unwrap();
        let memory = load(dir.path(), &TREE);
        memory.note(found());
        let mut later = found();
        let file = later.get_mut("src/a.test.ts").unwrap();
        file.known.insert("five".to_owned());
        file.tests.pop();
        file.tests[0].reached = names(&["five"]);
        memory.note(later);
        let tests = &memory.files.lock().unwrap()["src/a.test.ts"].tests;
        assert_eq!(
            tests.iter().map(|test| (&*test.id, test.reached.clone())).collect::<Vec<_>>(),
            [("quick", names(&["one", "five"])), ("long", names(&["two"]))]
        );
    }
}
