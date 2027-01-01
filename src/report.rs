use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;

use indexmap::IndexMap;

use crate::args::{Spec, flag, parse};
use crate::errors::{Error, Result, log, print};
use crate::git::Git;
use crate::log::{LogRecord, LoggedTest};
use crate::tests_added::HELP;
use crate::verdict::Verdict;

const SPECS: &[Spec] = &[flag("help")];

#[derive(Debug, PartialEq)]
struct Followed {
    branch: Option<String>,
    file: String,
    name: String,
    /// Whether the commit of an open one was pushed anyway.
    is_pushed: bool,
}

#[derive(Debug, Default)]
struct Summary {
    judged: usize,
    /// Passed without the change once, and fails without it now.
    fixed: Vec<Followed>,
    /// Passed without the change once, and is no longer added.
    dropped: Vec<Followed>,
    /// Passed without the change in the last run that judged it.
    open: Vec<Followed>,
    /// How long each run took that judged a test or failed, in milliseconds, the shortest first.
    times: Vec<u64>,
    blocked: usize,
    stopped: usize,
    unclear: usize,
}

fn sum_up(mut records: Vec<LogRecord>, is_pushed: impl Fn(&str, &str) -> bool) -> Summary {
    records.sort_by(|a, b| a.at.cmp(&b.at));
    let place = |record: &LogRecord| (record.repository.clone(), record.branch.clone(), record.directory.clone());
    let mut last_finished = HashMap::new();
    let mut histories: IndexMap<_, Vec<(usize, &LoggedTest)>> = IndexMap::new();
    for (index, record) in records.iter().enumerate() {
        if !record.tests.is_empty() || record.exit == 0 {
            last_finished.insert(place(record), index);
        }
        for test in &record.tests {
            histories.entry((&record.repository, &record.branch, &test.file, &test.name)).or_default().push((index, test));
        }
    }

    let mut summary = Summary { judged: histories.len(), ..Summary::default() };
    for history in histories.values().filter(|history| history.iter().any(|(_, test)| test.verdict == Some(Verdict::Unproved))) {
        let (index, test) = history[history.len() - 1];
        let record = &records[index];
        let followed = |is_pushed| Followed { branch: record.branch.clone(), file: test.file.clone(), name: test.name.clone(), is_pushed };
        if matches!(test.verdict, Some(Verdict::Proved | Verdict::TypeOnly)) {
            summary.fixed.push(followed(false));
        } else if last_finished.get(&place(record)) != Some(&index) {
            summary.dropped.push(followed(false));
        } else {
            summary.open.push(followed(is_pushed(&record.repository, &record.head)));
        }
    }

    let runs = || records.iter().filter(|record| !record.tests.is_empty() || record.exit != 0);
    summary.times = runs().map(|record| record.ms).collect();
    summary.times.sort_unstable();
    summary.blocked = runs().filter(|record| record.exit == 1).count();
    summary.stopped = runs().filter(|record| record.exit > 128).count();
    summary.unclear = runs().filter(|record| record.exit == 2).count();
    summary
}

impl Summary {
    fn describe(&self) -> String {
        let seconds = |ms: u64| format!("{:.1}s", ms as f64 / 1000.0);
        let list = |title: &str, tests: &[Followed]| {
            let named = tests.iter().map(|test| {
                let pushed = if test.is_pushed { "  (pushed anyway)" } else { "" };
                format!("  {}  {}  {}{pushed}\n", test.branch.as_deref().unwrap_or("(no branch)"), test.file, test.name)
            });
            format!("{title}: {}\n{}", tests.len(), named.collect::<String>())
        };
        let (median, longest) = (self.times.get(self.times.len() / 2), self.times.last());
        [
            format!("{} added test(s) judged\n\n", self.judged),
            list("Passed without the change, then changed to fail without it", &self.fixed),
            list("Passed without the change, then removed or renamed", &self.dropped),
            list("Still pass without the change", &self.open),
            format!(
                "\n{} run(s) that judged a test: median {}, longest {}, total {}\n",
                self.times.len(),
                seconds(median.copied().unwrap_or(0)),
                seconds(longest.copied().unwrap_or(0)),
                seconds(self.times.iter().sum()),
            ),
            format!(
                "  {} found a test that passes without the change, {} could not tell, {} were stopped\n",
                self.blocked, self.unclear, self.stopped
            ),
        ]
        .concat()
    }
}

/// The records in the text of a log, and what is wrong with each other line, by its number.
fn read_records(text: &str) -> (Vec<LogRecord>, Vec<(usize, serde_json::Error)>) {
    let (mut records, mut others) = (Vec::new(), Vec::new());
    for (index, line) in text.lines().enumerate().filter(|(_, line)| !line.is_empty()) {
        match serde_json::from_str(line) {
            Ok(record) => records.push(record),
            Err(error) => others.push((index + 1, error)),
        }
    }
    (records, others)
}

/// The records in a log. It tells which lines it leaves out: a run that is stopped while it writes
/// can cut one, also within a character.
fn records_in(file: &str) -> Result<Vec<LogRecord>> {
    let text = fs::read(file).map_err(|error| Error::cannot_read(file, error))?;
    let (records, others) = read_records(&String::from_utf8_lossy(&text));
    let Some((first, error)) = others.first() else { return Ok(records) };
    // Each line is read by itself, so the line that the error counts is always the first.
    let why = format!("line {first}: {}", error.to_string().replace(" at line 1 column ", " at column "));
    if records.is_empty() {
        return Err(Error::exit(format!("{file} is not a log that --log wrote: {why}")));
    }
    let numbers: Vec<_> = others.iter().map(|(number, _)| number.to_string()).collect();
    log(format!("left out, not a record that --log wrote: line(s) {} of {file} ({why})", numbers.join(", ")));
    Ok(records)
}

/// Print what came of the tests that the runs in a log judged.
pub fn print_report(given: &[String]) -> Result<i32> {
    let args = parse(SPECS, given)?;
    if args.has("help") {
        print(&format!("{HELP}\n"));
        return Ok(0);
    }
    let files: Vec<_> = args.positionals.iter().chain(args.rest.iter().flatten()).collect();
    let [file] = files[..] else { return Err(Error::Usage("report takes the file that --log wrote".to_owned())) };
    let records = records_in(file)?;
    let known = RefCell::new(HashMap::new());
    let is_pushed = |repository: &str, head: &str| {
        *known.borrow_mut().entry((repository.to_owned(), head.to_owned())).or_insert_with(|| {
            let args = ["--git-dir", repository, "for-each-ref", "--count=1", "--format=1", "--contains", head, "refs/remotes"];
            Git::new(".").attempt(&args).is_some_and(|found| !found.trim().is_empty())
        })
    };
    print(&sum_up(records, is_pushed).describe());
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A branch, and the tests a run on it judges.
    type Given<'a> = (&'a str, &'a [(&'a str, Verdict)]);

    /// Runs one minute after another.
    fn runs(given: &[Given], change: impl Fn(usize, &mut LogRecord)) -> Vec<LogRecord> {
        let run = |(index, (branch, tests)): (usize, &Given)| {
            let mut record = LogRecord {
                at: format!("2026-01-01T00:{index:02}:00.000Z"),
                repository: "/repo/.git".into(),
                branch: Some((*branch).into()),
                directory: String::new(),
                head: format!("head-{index}"),
                exit: i32::from(tests.iter().any(|(_, verdict)| *verdict == Verdict::Unproved)),
                ms: 4000,
                tests: tests
                    .iter()
                    .map(|(name, verdict)| LoggedTest {
                        file: "a.test.ts".into(),
                        name: (*name).into(),
                        verdict: Some(*verdict),
                        reason: None,
                    })
                    .collect(),
            };
            change(index, &mut record);
            record
        };
        given.iter().enumerate().map(run).collect()
    }

    fn names(tests: &[Followed]) -> Vec<String> {
        tests.iter().map(|test| format!("{} {}", test.branch.as_deref().unwrap_or_default(), test.name)).collect()
    }

    use Verdict::{Proved, Unproved};

    #[test]
    fn follows_each_test_through_the_runs_of_its_branch() {
        let records = runs(
            &[
                ("a", &[("fixed", Unproved), ("kept", Unproved), ("dropped", Unproved), ("fine", Proved)]),
                ("a", &[("fixed", Proved), ("kept", Unproved), ("fine", Proved)]),
                ("a", &[("fixed", Proved), ("kept", Unproved), ("fine", Proved)]),
                ("b", &[("fixed", Unproved)]),
            ],
            |_, _| {},
        );
        let found = sum_up(records, |_, _| false);
        assert_eq!(found.judged, 5);
        assert_eq!((names(&found.fixed), names(&found.dropped)), (vec!["a fixed".to_owned()], vec!["a dropped".to_owned()]));
        assert_eq!(names(&found.open), ["a kept", "b fixed"]);
    }

    #[test]
    fn does_not_call_a_test_dropped_for_a_run_elsewhere_or_for_one_that_judged_nothing() {
        let records = runs(&[("a", &[("left", Unproved)]), ("a", &[("other", Proved)]), ("a", &[])], |index, record| {
            record.directory = ["x", "y", "x"][index].into();
            record.exit = [1, 0, 143][index];
        });
        let found = sum_up(records, |_, _| false);
        assert_eq!(names(&found.open), ["a left"]);
        assert!(found.dropped.is_empty());
    }

    #[test]
    fn marks_an_open_test_whose_commit_was_pushed_anyway() {
        let found = sum_up(runs(&[("a", &[("left", Unproved)]), ("b", &[("left", Unproved)])], |_, _| {}), |_, head| head == "head-0");
        assert_eq!(found.open.iter().map(|test| test.is_pushed).collect::<Vec<_>>(), [true, false]);
        assert!(
            found.describe().contains("Still pass without the change: 2\n  a  a.test.ts  left  (pushed anyway)\n  b  a.test.ts  left\n\n")
        );
    }

    #[test]
    fn reads_a_verdict_that_only_an_earlier_version_gives() {
        let line = r#"{"at":"","repository":"","branch":null,"directory":"","head":"","tests":[{"file":"a","name":"b","verdict":"ignored"}],"exit":0,"ms":1}"#;
        let found = sum_up(read_records(&format!("{line}\n")).0, |_, _| false);
        assert_eq!((found.judged, found.open.len(), found.times), (1, 0, vec![1]));
    }

    #[test]
    fn sums_up_the_time_runs_took_and_how_they_ended() {
        let one: &[(&str, Verdict)] = &[("one", Proved)];
        let records = runs(&[("a", one), ("a", one), ("a", one), ("a", &[]), ("a", &[]), ("a", &[])], |index, record| {
            record.ms = [1000, 9000, 2000, 60_000, 3000, 50][index];
            record.exit = [0, 0, 0, 143, 2, 0][index];
        });
        let found = sum_up(records, |_, _| false).describe();
        assert!(found.contains("5 run(s) that judged a test: median 3.0s, longest 60.0s, total 75.0s"), "{found}");
        assert!(found.contains("0 found a test that passes without the change, 1 could not tell, 1 were stopped"), "{found}");
    }
}
