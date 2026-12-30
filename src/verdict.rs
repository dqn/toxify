use std::hash::{Hash, Hasher};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::syntax::Lines;
use crate::text::group_by;
use crate::vitest::{Report, TestResult};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// Fails without the change.
    Proved,
    /// Passes without the change.
    Unproved,
    /// Passes without the change, but has a type error then.
    TypeOnly,
    /// Did not run without the change.
    Inconclusive,
    /// Does not pass with the change either.
    Broken,
    /// Does not run with the change.
    Skipped,
}

#[derive(Debug, Serialize)]
pub struct Judged {
    pub file: String,
    pub line: usize,
    pub name: String,
    pub verdict: Verdict,
    pub reason: String,
}

/// A test, whichever Vitest project runs it.
#[derive(Clone, Copy)]
struct Key<'a>(&'a TestResult);

impl Key<'_> {
    fn parts(&self) -> (&str, usize, &str) {
        (&self.0.file, self.0.line, &self.0.name)
    }
}

impl PartialEq for Key<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for Key<'_> {}

impl Hash for Key<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

/// Judge the tests declared on added lines. One that several Vitest projects run is judged once.
pub fn judge(added_lines: &IndexMap<String, Lines>, with_change: &Report, without: &Report) -> Vec<Judged> {
    let before = group_by(&without.tests, |test| Key(test));
    let added = with_change.tests.iter().filter(|test| added_lines.get(&test.file).is_some_and(|lines| lines.contains(&test.line)));
    let judged = group_by(added, |test| Key(test)).into_iter().map(|(key, runs)| {
        let runs_before = before.get(&key).map(Vec::as_slice).unwrap_or_default();
        let with = |runs: &[&'_ TestResult], status: &str| runs.iter().find(|run| run.status == status).map(|run| run.message.clone());
        let (verdict, reason) = if let Some(message) = with(&runs, "failed") {
            (Verdict::Broken, message)
        } else if with(&runs, "passed").is_none() {
            (Verdict::Skipped, String::new())
        } else if let Some(message) = with(runs_before, "failed") {
            (Verdict::Proved, message)
        } else if with(runs_before, "passed").is_some() {
            (Verdict::Unproved, String::new())
        } else {
            (Verdict::Inconclusive, without.load_errors.get(&key.0.file).cloned().unwrap_or_else(|| "the test did not run".to_owned()))
        };
        Judged { file: key.0.file.clone(), line: key.0.line, name: key.0.name.clone(), verdict, reason }
    });
    judged.collect()
}
