use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::child::{Limits, Runner};
use crate::directories::temporary_in;
use crate::errors::{Error, Result};
use crate::paths::{find_up, name_in, on_path, text};
use crate::task::cores;
use crate::text::{distinct, first_line, pattern, tail};

pub struct TestResult {
    pub file: String,
    pub line: usize,
    pub name: String,
    /// The name without those of the suites around it.
    pub title: String,
    /// What Vitest calls it, or `STOPPED`.
    pub status: String,
    /// Why it failed, or did not run.
    pub message: String,
}

/// The status of a test that did not run because a hook failed before it. Vitest calls it skipped.
pub const STOPPED: &str = "stopped";

impl TestResult {
    /// What tells it from other tests, whichever Vitest project runs it: its file, line, and name.
    pub fn key(&self) -> (&str, usize, &str) {
        (&self.file, self.line, &self.name)
    }
}

#[derive(Default)]
pub struct Report {
    pub tests: Vec<TestResult>,
    /// Why each test file that ran no test did not load.
    pub load_errors: IndexMap<String, String>,
    /// The test files in which anything failed.
    pub failed: IndexSet<String>,
    /// How long each test file took, in milliseconds.
    pub took: HashMap<String, f64>,
}

impl Report {
    /// The test files that did not load, or in which anything failed.
    pub fn failing(&self) -> Vec<String> {
        distinct(self.failed.iter().chain(self.load_errors.keys()))
    }

    /// Take what another run says of some files instead.
    pub fn replace(&mut self, files: &[String], other: Self) {
        self.tests.retain(|test| !files.contains(&test.file));
        self.load_errors.retain(|file, _| !files.contains(file));
        self.failed.retain(|file| !files.contains(file));
        self.extend(other);
    }

    /// Add what another run says of other files.
    pub fn extend(&mut self, other: Self) {
        self.tests.extend(other.tests);
        self.load_errors.extend(other.load_errors);
        self.failed.extend(other.failed);
        self.took.extend(other.took);
    }
}

/// A test that failed, or a test file that did not load, which has no line and no name.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Failure {
    pub file: String,
    pub line: usize,
    pub name: String,
    #[serde(deserialize_with = "as_text")]
    pub message: String,
}

/// A message as text, whatever JSON value it is: what a test throws can have a list or an object for one.
fn as_text<'de, D: Deserializer<'de>, T: Default + From<String>>(value: D) -> std::result::Result<T, D::Error> {
    Ok(match Value::deserialize(value)? {
        Value::Null => T::default(),
        Value::String(text) => text.into(),
        other => other.to_string().into(),
    })
}

#[derive(Deserialize)]
struct Message(#[serde(deserialize_with = "as_text")] Option<String>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonReport {
    test_results: Vec<JsonFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonFile {
    name: String,
    status: String,
    #[serde(default, deserialize_with = "as_text")]
    message: Option<String>,
    start_time: f64,
    end_time: f64,
    assertion_results: Vec<JsonTest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonTest {
    full_name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    ancestor_titles: Vec<String>,
    status: String,
    failure_messages: Option<Vec<Message>>,
    location: Option<JsonLocation>,
}

#[derive(Deserialize)]
struct JsonLocation {
    line: usize,
}

impl JsonFile {
    /// Vitest reports its type check of a test file as a suite that is named after the file.
    fn is_type_check(&self) -> bool {
        let is_named = |test: &JsonTest| {
            test.ancestor_titles.first().is_some_and(|title| !title.is_empty() && self.name.ends_with(&format!("/{title}")))
        };
        !self.assertion_results.is_empty() && self.assertion_results.iter().all(is_named)
    }

    /// What a hook said that failed before the tests of the file, so that none of them ran.
    fn hook_error(&self) -> Option<&str> {
        let ran = |test: &JsonTest| test.status == "passed" || test.status == "failed";
        let message = self.message.as_deref().filter(|message| !message.is_empty())?;
        (self.status == "failed" && !self.assertion_results.iter().any(ran)).then_some(message)
    }
}

/// How many workers Vitest starts by default.
pub static WORKERS: LazyLock<usize> = LazyLock::new(|| (cores() - 1).max(1));

/// `maomao` checks the types itself, and only where that matters.
pub const NO_TYPE_CHECK: &str = "--typecheck.enabled=false";

pattern! {
    VITEST = r"^vitest(\.mjs)?$";
    TIMED_OUT = r"timed out in \d+ms";
}

/// Whether a word of a command names Vitest.
pub fn is_vitest(word: &str) -> bool {
    word.rsplit('/').next().is_some_and(|name| VITEST.is_match(name))
}

/// An error unless Vitest is installed in a directory of the checkout at `root` or above it there,
/// which is where a copy has it too.
pub fn require_vitest(root: &Path, directory: &Path) -> Result<()> {
    let mut within = directory.ancestors().take_while(|above| above.starts_with(root));
    if within.any(|above| above.join("node_modules/.bin/vitest").exists()) {
        return Ok(());
    }
    let to_do = "install the packages, or run maomao in the package that has the tests";
    Err(Error::exit(format!("no node_modules/.bin/vitest in {} or above it; {to_do}", directory.display())))
}

/// The same for a run that calls `vitest` by that name, which takes one on the PATH when none is installed.
pub fn require_vitest_by_name(root: &Path, directory: &Path) -> Result<()> {
    if on_path("vitest").is_some() { Ok(()) } else { require_vitest(root, directory) }
}

/// A reporter that writes what went wrong apart from the tests, which the JSON report leaves out, to
/// the file `maomao-errors.json` beside it.
const REPORTER: &str = include_str!("error_reporter.mjs");

/// Run test files, given and reported relative to `root`, which is a copy, with the Vitest nearest
/// `cwd`. None when it goes over the limits.
pub fn run_vitest(runner: &Runner, root: &Path, cwd: &Path, files: &[String], args: &[String], limits: Limits) -> Result<Option<Report>> {
    let bin = find_up(cwd, "node_modules/.bin/vitest")
        .ok_or_else(|| Error::exit(format!("no node_modules/.bin/vitest in {} or above it", cwd.display())))?;
    let out = root.join(".git/maomao-vitest.json");
    let _ = fs::remove_file(&out);
    let reporter = root.join(".git/maomao-errors.mjs");
    fs::write(&reporter, REPORTER)?;
    let _ = fs::remove_file(reporter.with_extension("json"));
    let mut words = vec!["run".to_owned()];
    words.extend(files.iter().map(|name| text(&root.join(name))));
    // Without the name of the reporter, each one that writes a file would write to this one.
    words.extend(["--reporter=json".to_owned(), format!("--outputFile.json={}", out.display()), "--includeTaskLocation".to_owned()]);
    words.push(format!("--reporter={}", reporter.display()));
    words.extend(judging(args));
    let run = runner.run(bin.as_os_str(), &words, cwd, &[temporary_in(root)], limits)?;
    if run.timed_out {
        return Ok(None);
    }
    let report = read_report(&out, root, files, None)?;
    report.map(Some).ok_or_else(|| Error::exit(format!("Vitest wrote no report:\n{}", tail(&run.output))))
}

/// What the Vitest that `run_vitest` started last in `root` says went wrong apart from the tests, which
/// can be why it ran none. Nothing when it started none there.
pub fn run_errors(root: &Path) -> Vec<String> {
    let errors = fs::read(root.join(".git/maomao-errors.json")).ok().and_then(|errors| serde_json::from_slice(&errors).ok());
    let within = format!("{}/", text(root));
    errors.map_or_else(Vec::new, |errors: Vec<String>| errors.iter().map(|error| error.replace(&within, "")).collect())
}

/// The arguments, with those that have each test count, also after a failure where the config would stop.
pub fn judging(args: &[String]) -> Vec<String> {
    let defaults = [("--bail", "--bail=0"), ("--typecheck", NO_TYPE_CHECK)];
    let missing = defaults.iter().filter(|(option, _)| !args.iter().any(|arg| arg.starts_with(option)));
    missing.map(|(_, flag)| (*flag).to_owned()).chain(args.iter().cloned()).collect()
}

/// What the JSON report says of the test files, or None when there is none. `stopped` are the tests that
/// did not run because a hook failed before them, from a Vitest that tells.
pub fn read_report(out: &Path, root: &Path, files: &[String], stopped: Option<&[Failure]>) -> Result<Option<Report>> {
    let Ok(report) = fs::read(out) else { return Ok(None) };
    let files: HashSet<&str> = files.iter().map(String::as_str).collect();
    parse_report(&report, root, Some(&files), stopped).map(Some)
}

/// A test as Vitest lists it.
#[derive(Deserialize)]
pub struct ListedTest {
    name: String,
    file: String,
}

/// The names of the tests of each file, with ` > ` between a suite and what is in it.
pub type Names = HashMap<String, HashSet<String>>;

/// The major version of the Vitest that `bin` starts, which is the one installed beside it.
fn version_of(bin: &Path) -> Option<u32> {
    let package = fs::read(bin.parent()?.with_file_name("vitest/package.json")).ok()?;
    serde_json::from_slice::<Value>(&package).ok()?["version"].as_str()?.split('.').next()?.parse().ok()
}

/// The names of the tests in the files, without running any, or None when Vitest does not tell.
pub fn list_tests(runner: &Runner, root: &Path, cwd: &Path, files: &[String], args: &[String]) -> Result<Option<Names>> {
    let Some(bin) = find_up(cwd, "node_modules/.bin/vitest") else { return Ok(None) };
    let out = root.join(".git/maomao-names.json");
    let _ = fs::remove_file(&out);
    let mut words = vec!["list".to_owned()];
    words.extend(files.iter().map(|name| text(&root.join(name))));
    words.extend([format!("--json={}", out.display()), NO_TYPE_CHECK.to_owned()]);
    // Going by the source alone, Vitest 5 tells one name for all rows of a table. One before it loads the
    // files in any case, and ends at the option when it does not know it.
    if version_of(&bin).is_none_or(|major| major >= 5) {
        words.push("--no-static-parse".to_owned());
    }
    words.extend_from_slice(args);
    runner.run(bin.as_os_str(), &words, cwd, &[temporary_in(root)], Limits::default())?;
    let listed = fs::read(&out).ok().and_then(|listed| serde_json::from_slice(&listed).ok());
    Ok(listed.map(|listed| by_file(root, listed)))
}

pub fn by_file(root: &Path, listed: Vec<ListedTest>) -> Names {
    let mut names = Names::new();
    for ListedTest { name, file } in listed {
        names.entry(name_in(root, &file)).or_default().insert(name);
    }
    names
}

/// A command that runs Vitest, made to write its report to a file as well, or None for another.
pub fn reporting_to(out: &str, command: &[String]) -> Option<Vec<String>> {
    if !command.iter().take(4).any(|word| is_vitest(word)) || command.iter().any(|word| word.starts_with("--outputFile")) {
        return None;
    }
    let shown = (!command.iter().any(|word| word.starts_with("--reporter"))).then(|| "--reporter=default".to_owned());
    let own = ["--reporter=json".to_owned(), format!("--outputFile.json={out}"), "--includeTaskLocation".to_owned()];
    Some(command.iter().cloned().chain(shown).chain(own).collect())
}

/// What failed in the run that wrote the report, and how many tests ran.
pub fn read_run(out: &Path, root: &Path) -> Result<Option<(Vec<Failure>, usize)>> {
    let Ok(report) = fs::read(out) else { return Ok(None) };
    let Report { tests, load_errors, .. } = parse_report(&report, root, None, None)?;
    let ran = tests.iter().filter(|test| test.status == "passed" || test.status == "failed").count();
    let unloaded = load_errors.into_iter().map(|(file, message)| Failure { file, line: 0, name: String::new(), message });
    let failed = tests.into_iter().filter(|test| test.status == "failed").map(|TestResult { file, line, name, message, .. }| Failure {
        file,
        line,
        name,
        message,
    });
    Ok(Some((in_order(unloaded.chain(failed).collect()), ran)))
}

/// Whether nothing else failed, which can be for what runs beside the tests. That a test has nothing left to wait for
/// is not.
pub fn ran_out_of_time(failed: &[Failure]) -> bool {
    let is_slow = |message: &str| TIMED_OUT.is_match(message) && !message.contains("with nothing left to wait for");
    !failed.is_empty() && failed.iter().all(|failure| is_slow(&failure.message))
}

/// Test files end in any order.
pub fn in_order(mut failures: Vec<Failure>) -> Vec<Failure> {
    failures.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    failures
}

/// The report has the tests that a hook stopped as skipped ones. Without `stopped`, they are the skipped
/// tests of a file in which a hook failed before any test ran. That leaves out a hook of a suite, and takes
/// in the tests that were to be skipped anyway.
fn parse_report(report: &[u8], root: &Path, files: Option<&HashSet<&str>>, stopped: Option<&[Failure]>) -> Result<Report> {
    let report: JsonReport =
        serde_json::from_slice(report).map_err(|error| Error::exit(format!("cannot read the report of Vitest: {error}")))?;
    let mut found = Report { tests: Vec::new(), load_errors: IndexMap::new(), failed: IndexSet::new(), took: HashMap::new() };
    let root_name = text(root);
    let told: Option<HashMap<_, _>> =
        stopped.map(|stopped| stopped.iter().map(|one| ((one.file.as_str(), one.line, one.name.as_str()), &one.message)).collect());
    let run: HashSet<&str> =
        report.test_results.iter().filter(|result| !result.is_type_check()).map(|result| result.name.as_str()).collect();
    for result in &report.test_results {
        if result.is_type_check() && run.contains(result.name.as_str()) {
            continue;
        }
        let file = name_in(root, &result.name);
        if files.is_some_and(|files| !files.contains(file.as_str())) {
            continue;
        }
        found.took.insert(file.clone(), result.end_time - result.start_time);
        if result.status == "failed" {
            found.failed.insert(file.clone());
            if result.assertion_results.is_empty() {
                found.load_errors.insert(file.clone(), first_line(result.message.as_deref().unwrap_or_default(), &root_name));
            }
        }
        let first = found.tests.len();
        found.tests.extend(result.assertion_results.iter().map(|test| {
            let message = test.failure_messages.as_ref().and_then(|messages| messages.first()?.0.as_deref()).unwrap_or_default();
            TestResult {
                file: file.clone(),
                line: test.location.as_ref().map_or(0, |location| location.line),
                name: test.full_name.clone(),
                title: test.title.clone(),
                status: test.status.clone(),
                message: first_line(message, &root_name),
            }
        }));
        let by_hook = result.hook_error().map(|message| first_line(message, &root_name));
        for test in found.tests[first..].iter_mut().filter(|test| test.status == "skipped") {
            let why = told.as_ref().map_or(by_hook.as_ref(), |told| told.get(&test.key()).copied());
            if let Some(why) = why {
                (test.status, test.message) = (STOPPED.to_owned(), why.clone());
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn lists_the_tests_with_a_vitest_that_does_not_know_the_option_to_run_the_files() {
        let home = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(home.path()).unwrap();
        for directory in [".git", "node_modules/.bin", "node_modules/vitest"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        // It ends at that option, as Vitest does before 4.1, and lists one test otherwise.
        let vitest = r#"#!/bin/sh
for word; do
  case "$word" in
    --no-static-parse) exit 1 ;;
    --json=*) out=${word#--json=} ;;
  esac
done
echo "[{\"name\":\"adds\",\"file\":\"$PWD/a.test.ts\"}]" > "$out"
"#;
        let bin = root.join("node_modules/.bin/vitest");
        fs::write(&bin, vitest).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let runner = Runner::new().unwrap();
        // Only from version 5 on, it goes by the source alone unless it gets the option.
        for (version, is_listed) in [("3.2.7", true), ("4.0.9", true), ("5.1.2", false)] {
            fs::write(root.join("node_modules/vitest/package.json"), format!(r#"{{"version":"{version}"}}"#)).unwrap();
            let names = list_tests(&runner, &root, &root, &["a.test.ts".to_owned()], &[]).unwrap();
            assert_eq!(names.is_some_and(|names| names["a.test.ts"].contains("adds")), is_listed, "{version}");
        }
    }

    #[test]
    fn takes_a_message_that_is_no_text_for_the_json_it_is() {
        let report = r#"{"testResults":[
            {"name":"/r/a.test.ts","status":"failed","message":"","startTime":0,"endTime":1,"assertionResults":[
                {"fullName":"long","status":"failed","failureMessages":[["too long"],"other"],"location":{"line":3,"column":1}},
                {"fullName":"none","status":"failed","failureMessages":[null],"location":{"line":5,"column":1}}]},
            {"name":"/r/b.test.ts","status":"failed","message":{"code":1},"startTime":0,"endTime":1,"assertionResults":[]}]}"#;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("report.json");
        fs::write(&out, report).unwrap();
        let (failed, _) = read_run(&out, Path::new("/r")).unwrap().unwrap();
        let messages: Vec<(&str, &str)> = failed.iter().map(|failure| (failure.file.as_str(), failure.message.as_str())).collect();
        assert_eq!(messages, [("a.test.ts", r#"["too long"]"#), ("a.test.ts", ""), ("b.test.ts", r#"{"code":1}"#)]);

        let failure: Failure = serde_json::from_str(r#"{"file":"a.test.ts","line":3,"name":"long","message":["too long"]}"#).unwrap();
        assert_eq!(failure.message, r#"["too long"]"#);
    }
}
