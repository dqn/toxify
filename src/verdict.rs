use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::syntax::Lines;
use crate::text::group_by;
use crate::vitest::{Names, Report, STOPPED, TestResult};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// Fails without the change.
    Proved,
    /// Passes without the change.
    Unproved,
    /// Passes without the change, but has a type error then.
    TypeOnly,
    /// Did not run without the change, or fails then only sometimes.
    Inconclusive,
    /// Does not pass with the change either: it fails, or a hook that fails keeps it from running.
    Broken,
    /// Does not run with the change.
    Skipped,
}

#[derive(Debug, Serialize)]
pub struct Judged {
    pub file: String,
    pub line: usize,
    pub name: String,
    /// Whether the change adds the test, and does not only edit it or what it reads from its file.
    pub added: bool,
    pub verdict: Verdict,
    pub reason: String,
}

impl Judged {
    /// The same as that of its results.
    pub fn key(&self) -> (&str, usize, &str) {
        (&self.file, self.line, &self.name)
    }
}

/// Which tests a change adds or edits.
pub struct Touched<'a> {
    /// The lines each test file gains, without those where it declares a test from before.
    pub added_lines: &'a IndexMap<String, Lines>,
    /// The lines where the tests from before are declared that the change edits, by file.
    pub edited: HashMap<String, Lines>,
    /// The files and names of the tests that a table or a loop gains.
    pub gained: HashSet<(String, String)>,
}

/// The tests that share the line they are declared on, as those for the rows of a table do, unless the
/// change adds them with that line.
pub fn looped<'r>(report: &'r Report, added_lines: &IndexMap<String, Lines>) -> Vec<&'r TestResult> {
    let is_added = |test: &TestResult| added_lines.get(&test.file).is_some_and(|lines| lines.contains(&test.line));
    let declared = group_by(report.tests.iter().filter(|test| !is_added(test)), |test| (&test.file, test.line));
    declared.into_values().filter(|tests| tests.iter().any(|test| test.name != tests[0].name)).flatten().collect()
}

/// Those of the tests that had no such name before, unless as many tests had the same title: then a
/// suite around them has another name now.
pub fn gained(tests: &[&TestResult], before: &Names) -> HashSet<(String, String)> {
    // A report has only a space between a suite and what is in it.
    let plain = |name: &str| name.replace(" > ", " ");
    let none = HashSet::new();
    let mut found = HashSet::new();
    for ((file, title), tests) in group_by(tests, |test| (&test.file, &test.title)) {
        let before = before.get(file).unwrap_or(&none);
        let titled = before.iter().filter(|name| *name == title || name.ends_with(&format!(" > {title}"))).count();
        let now: HashSet<&String> = tests.iter().map(|test| &test.name).collect();
        if now.len() > titled {
            let before: HashSet<String> = before.iter().map(|name| plain(name)).collect();
            found.extend(now.into_iter().filter(|name| !before.contains(&plain(name))).map(|name| (file.clone(), name.clone())));
        }
    }
    found
}

/// Judge the tests that a change adds or edits, and what else fails without it. One that several Vitest
/// projects run is judged once.
pub fn judge(touched: &Touched, with_change: &Report, without: &Report) -> Vec<Judged> {
    let before = group_by(&without.tests, |test| test.key());
    let judged = group_by(&with_change.tests, |test| test.key()).into_iter().filter_map(|(key, runs)| {
        let (file, line, name) = key;
        let has = |lines: Option<&Lines>| lines.is_some_and(|lines| lines.contains(&line));
        let added = has(touched.added_lines.get(file)) || touched.gained.contains(&(file.to_owned(), name.to_owned()));
        let runs_before = before.get(&key).map(Vec::as_slice).unwrap_or_default();
        let with = |runs: &[&'_ TestResult], status: &str| runs.iter().find(|run| run.status == status).map(|run| run.message.clone());
        let (verdict, reason) = if let Some(message) = with(&runs, "failed").or_else(|| with(&runs, STOPPED)) {
            (Verdict::Broken, message)
        } else if with(&runs, "passed").is_none() {
            (Verdict::Skipped, String::new())
        } else if let Some(message) = with(runs_before, "failed") {
            (Verdict::Proved, message)
        } else if with(runs_before, "passed").is_some() {
            (Verdict::Unproved, String::new())
        } else {
            let why = without.load_errors.get(file).cloned().or_else(|| with(runs_before, STOPPED)).filter(|message| !message.is_empty());
            let why = why.map(|message| format!(": {message}")).unwrap_or_default();
            (Verdict::Inconclusive, format!("did not run without the change{why}"))
        };
        let is_judged = added || verdict == Verdict::Proved || has(touched.edited.get(file));
        is_judged.then(|| Judged { file: file.to_owned(), line, name: name.to_owned(), added, verdict, reason })
    });
    let judged: Vec<Judged> = judged.collect();
    // One row of a table shows what an edit of the test is for.
    let proved: HashSet<(String, usize)> =
        judged.iter().filter(|test| test.verdict == Verdict::Proved).map(|test| (test.file.clone(), test.line)).collect();
    let is_shown = |test: &Judged| test.added || test.verdict != Verdict::Unproved || !proved.contains(&(test.file.clone(), test.line));
    judged.into_iter().filter(is_shown).collect()
}

/// The tests that pass without the change.
pub fn unproved(judged: &[Judged]) -> impl Iterator<Item = &Judged> {
    judged.iter().filter(|test| test.verdict == Verdict::Unproved)
}

/// Take back what a test proves that passes in another run without the change.
pub fn doubt(judged: &mut [Judged], again: &Report) {
    let again = group_by(&again.tests, |test| test.key());
    for test in judged.iter_mut().filter(|test| test.verdict == Verdict::Proved) {
        let Some(runs) = again.get(&(test.file.as_str(), test.line, test.name.as_str())) else { continue };
        if runs.iter().all(|run| run.status == "passed") {
            test.verdict = Verdict::Inconclusive;
            "fails only sometimes without the change".clone_into(&mut test.reason);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gains(before: &[&str], now: &[(&str, &str)]) -> Vec<String> {
        let test = |(name, title): &(&str, &str)| TestResult {
            file: "a.test.ts".into(),
            line: 1,
            name: (*name).into(),
            title: (*title).into(),
            status: "passed".into(),
            message: String::new(),
        };
        let tests: Vec<TestResult> = now.iter().map(test).collect();
        let before = Names::from([("a.test.ts".to_owned(), before.iter().map(|name| (*name).to_owned()).collect())]);
        let mut found: Vec<String> = gained(&tests.iter().collect::<Vec<_>>(), &before).into_iter().map(|(_, name)| name).collect();
        found.sort();
        found
    }

    #[test]
    fn finds_the_rows_that_a_table_gains() {
        assert_eq!(gains(&["a > 1"], &[("a 1", "1"), ("a 2", "2")]), ["a 2"]);
        assert_eq!(gains(&["a > 1 > is"], &[("a 1 is", "is"), ("a 2 is", "is")]), ["a 2 is"]);
        assert_eq!(gains(&["1", "2"], &[("1", "1"), ("3", "3")]), ["3"]);
    }

    #[test]
    fn does_not_take_a_test_for_a_new_one_when_a_suite_around_it_is_renamed() {
        assert!(gains(&["a > 1", "a > 2"], &[("b 1", "1"), ("b 2", "2")]).is_empty());
        assert!(gains(&["a > 1 > 2"], &[("a 1 > 2", "1 > 2")]).is_empty());
    }
}
