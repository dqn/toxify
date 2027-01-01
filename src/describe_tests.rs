use std::collections::HashSet;

use indexmap::IndexMap;
use serde::Serialize;

use crate::change::Change;
use crate::github::notice;
use crate::verdict::{Judged, Verdict, unproved};

/// The result for `--json`.
pub fn json(change: &str, Change { reverted, kept, .. }: &Change, tests: &[Judged]) -> String {
    #[derive(Serialize)]
    struct Printed<'a> {
        change: &'a str,
        reverted: &'a [String],
        kept: &'a [String],
        tests: &'a [Judged],
    }
    serde_json::to_string_pretty(&Printed { change, reverted, kept, tests }).expect("the result is JSON") + "\n"
}

/// How a verdict is marked, and what it means.
fn explained(verdict: Verdict) -> (&'static str, &'static str) {
    match verdict {
        Verdict::Proved => ("✓", ""),
        Verdict::Unproved => ("✗", "passes without the change"),
        Verdict::TypeOnly => ("~", "passes without the change, with a type error"),
        Verdict::Inconclusive => ("?", ""),
        Verdict::Broken => ("!", "fails with the change too"),
        Verdict::Skipped => ("-", "is skipped"),
    }
}

/// What to tell once for all tests that have it in common.
fn in_common(test: &Judged) -> Option<(&str, usize, &str, Verdict, bool)> {
    let among = |line, reason| (test.file.as_str(), line, reason, test.verdict, test.added);
    match test.verdict {
        Verdict::Inconclusive => Some(among(0, test.reason.as_str())),
        Verdict::Proved => None,
        _ => (!test.added).then(|| among(test.line, "")),
    }
}

/// A notice for each test that passes without the change.
pub fn notices(judged: &[Judged]) -> String {
    let mut seen = HashSet::new();
    let passing = unproved(judged).filter(|test| in_common(test).is_none_or(|key| seen.insert(key)));
    passing.map(|Judged { file, line, name, .. }| notice(file, *line, &format!("{name} passes without the change"))).collect()
}

/// Each test with its verdict, and how many there are of each.
pub fn describe(judged: &[Judged]) -> String {
    let mut alike: IndexMap<_, Vec<&Judged>> = IndexMap::new();
    for test in judged {
        if let Some(key) = in_common(test) {
            alike.entry(key).or_default().push(test);
        }
    }
    let mut lines = Vec::new();
    for test in judged {
        let Judged { file, line, name, added, verdict, reason } = test;
        let alike = in_common(test).map(|key| &alike[&key]);
        if alike.is_some_and(|alike| !std::ptr::eq(alike[0], test)) {
            continue;
        }
        let what = match alike.map_or(1, Vec::len) {
            1 => format!("{file}:{line} {name}"),
            many if *verdict == Verdict::Inconclusive => format!("{file} {many} test(s)"),
            many => format!("{file}:{line} {many} test(s)"),
        };
        let (mark, meaning) = explained(*verdict);
        lines.push(format!(" {mark} {what}{}", if *added { "" } else { " (edited)" }));
        let detail: Vec<&str> = [meaning, reason].into_iter().filter(|text| !text.is_empty()).collect();
        if !detail.is_empty() {
            lines.push(format!("     {}", detail.join(": ")));
        }
    }
    lines.push(String::new());
    lines.extend(sum("added", judged.iter().filter(|test| test.added).collect()));
    lines.extend(sum("edited", judged.iter().filter(|test| !test.added).collect()));
    if judged.iter().any(|test| test.verdict == Verdict::Inconclusive) {
        lines.push("Not judged says nothing about a test; toxify without `tests` tells what it notices.".to_owned());
    }
    lines.join("\n")
}

fn sum(called: &str, tests: Vec<&Judged>) -> Option<String> {
    let count = |verdict| tests.iter().filter(|test| test.verdict == verdict).count();
    let others = [
        (Verdict::TypeOnly, "type-only"),
        (Verdict::Inconclusive, "not judged"),
        (Verdict::Broken, "broken"),
        (Verdict::Skipped, "skipped"),
    ];
    let rest: String = others
        .iter()
        .filter(|(verdict, _)| count(*verdict) > 0)
        .map(|(verdict, called)| format!(", {} {called}", count(*verdict)))
        .collect();
    let (proved, unproved) = (count(Verdict::Proved), count(Verdict::Unproved));
    (!tests.is_empty()).then(|| format!("{} {called}: {proved} fail without the change, {unproved} pass{rest}", tests.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judged(line: usize, name: &str, added: bool, verdict: Verdict, reason: &str) -> Judged {
        Judged { file: "a.test.ts".into(), line, name: name.into(), added, verdict, reason: reason.into() }
    }

    #[test]
    fn says_each_verdict_that_the_edited_tests_of_one_line_have() {
        let rows = [
            judged(3, "row 2", false, Verdict::Broken, "expected +0 to be 7"),
            judged(3, "row 1", false, Verdict::Unproved, ""),
            judged(3, "row 3", false, Verdict::Unproved, ""),
        ];
        let shown = [
            " ! a.test.ts:3 row 2 (edited)",
            "     fails with the change too: expected +0 to be 7",
            " ✗ a.test.ts:3 2 test(s) (edited)",
            "     passes without the change",
            "",
            "3 edited: 0 fail without the change, 2 pass, 1 broken",
        ];
        assert_eq!(describe(&rows), shown.join("\n"));
    }

    #[test]
    fn does_not_call_an_added_test_edited_that_is_not_judged_for_the_same_reason() {
        let tests = [
            judged(3, "a", false, Verdict::Inconclusive, "did not run without the change"),
            judged(6, "b", true, Verdict::Inconclusive, "did not run without the change"),
        ];
        let shown = describe(&tests);
        assert!(shown.starts_with(" ? a.test.ts:3 a (edited)\n     did not run without the change\n ? a.test.ts:6 b\n"), "{shown}");
    }
}
