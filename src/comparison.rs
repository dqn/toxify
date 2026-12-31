use std::collections::{HashMap, HashSet};
use std::ops;
use std::path::Path;

use crate::change::{Change, Range};
use crate::child::Runner;
use crate::copy::Copy;
use crate::declared::edited_tests;
use crate::errors::{Error, Result, log};
use crate::syntax::Lines;
use crate::text::{distinct, pattern};
use crate::typecheck::{TypeError, type_errors};
use crate::verdict::{Judged, Touched, Verdict, doubt, gained, judge, looped, unproved};
use crate::vitest::{Report, list_tests, run_vitest};

pattern! {
    TYPE_ASSERTION = r"\b(expectTypeOf|assertType)\b|@ts-expect-error";
}

/// Runs tests with a change and without it, in a copy of the commit that has it.
pub struct Comparison<'a> {
    pub runner: &'a Runner,
    pub copy: &'a Copy,
    /// Where to run, in the copy.
    pub cwd: &'a Path,
    pub range: &'a Range,
    pub change: &'a Change,
    /// The arguments for Vitest.
    pub args: &'a [String],
}

impl Comparison<'_> {
    /// Judge the tests of these files that the change adds or edits, or that need it. There are none
    /// when no test runs.
    pub fn judge(&self, files: &[String]) -> Result<Vec<Judged>> {
        let Change { reverted, kept, added_lines, .. } = self.change;
        log(format!("running {} test file(s) with {}", files.len(), self.range.base.label));
        self.copy.record()?;
        let with_change = self.run(files)?;
        if !with_change.load_errors.is_empty() {
            let lines: Vec<String> =
                with_change.load_errors.iter().map(|(file, message)| format!("{file} does not load with the change: {message}")).collect();
            return Err(Error::exit(lines.join("\n")));
        }
        if with_change.tests.is_empty() {
            return Ok(Vec::new());
        }
        let edited = self.edited(files, &with_change)?;

        log(format!("running them without the change to {}", reverted.join(", ")));
        if !kept.is_empty() {
            log(format!("left as they are: {}", kept.join(", ")));
        }
        self.revert(&[])?;
        let without = self.run(files)?;
        let touched = Touched { added_lines, edited, gained: self.gained(&with_change)? };
        let mut judged = judge(&touched, &with_change, &without);
        for (file, message) in without.load_errors.iter().filter(|(file, _)| !judged.iter().any(|test| test.file == **file)) {
            log(format!("{file} does not load without the change, which says nothing about its tests: {message}"));
        }
        self.confirm(&mut judged)?;
        self.check_types(&mut judged, &with_change)?;
        Ok(judged)
    }

    fn run(&self, files: &[String]) -> Result<Report> {
        let report = run_vitest(self.runner, &self.copy.dir, self.cwd, files, self.args, None)?;
        report.ok_or_else(|| Error::exit("Vitest ran out of time"))
    }

    /// Revert the change, and these test files too, whatever the last run left.
    fn revert(&self, tests: &[String]) -> Result<()> {
        self.copy.restore()?;
        self.copy.set_files(&self.range.base.base, &[&self.change.reverted, tests].concat())
    }

    /// The lines where the tests are declared whose functions gain lines, by file.
    fn edited(&self, files: &[String], with_change: &Report) -> Result<HashMap<String, Lines>> {
        let edited = files.iter().map(|file| {
            let tests: Lines = with_change.tests.iter().filter(|test| test.file == *file).map(|test| test.line).collect();
            Ok((file.clone(), edited_tests(file, &self.copy.read(file)?, &tests, &self.change.added_lines[file])))
        });
        edited.collect()
    }

    /// The files and names of the tests that a table or a loop gains.
    fn gained(&self, with_change: &Report) -> Result<HashSet<(String, String)>> {
        let in_loops = looped(with_change, &self.change.added_lines);
        if in_loops.is_empty() {
            return Ok(HashSet::new());
        }
        let files = distinct(in_loops.iter().map(|test| &test.file));
        self.revert(&files)?;
        let Some(before) = list_tests(self.runner, &self.copy.dir, self.cwd, &files, self.args)? else {
            log(
                "Vitest does not list the tests from before the change, so a row that it adds to a table counts only when it fails without it",
            );
            return Ok(HashSet::new());
        };
        Ok(gained(&in_loops, &before))
    }

    /// Run what fails without the change once more: a test can fail for another reason, such as the
    /// time it takes.
    fn confirm(&self, judged: &mut [Judged]) -> Result<()> {
        let failing = distinct(judged.iter().filter(|test| test.verdict == Verdict::Proved).map(|test| &test.file));
        if !failing.is_empty() {
            self.revert(&[])?;
            doubt(judged, &self.run(&failing)?);
        }
        Ok(())
    }

    /// Judge the tests that pass without the change by the type errors they have only then.
    fn check_types(&self, judged: &mut [Judged], with_change: &Report) -> Result<()> {
        let passing = distinct(unproved(judged).map(|test| &test.file));
        if passing.is_empty() {
            return Ok(());
        }
        self.revert(&[])?;
        let mut errors = type_errors(self.runner, &self.copy.dir, &passing)?;
        errors.retain(|error| unproved(judged).any(|test| is_error_in(error, test, with_change)));
        if errors.is_empty() {
            return Ok(());
        }
        self.copy.set_files(&self.range.head, &self.change.reverted)?;
        let already: HashSet<TypeError> = type_errors(self.runner, &self.copy.dir, &passing)?.into_iter().collect();
        errors.retain(|error| !already.contains(error));
        self.judge_types(judged, with_change, &errors)
    }

    /// Judge the tests that have a type error only without the change. The error is proof when the test
    /// makes a type assertion. Otherwise it can be the point of the test or a side effect of its calls.
    fn judge_types(&self, judged: &mut [Judged], with_change: &Report, errors: &[TypeError]) -> Result<()> {
        for test in judged.iter_mut().filter(|test| test.verdict == Verdict::Unproved) {
            let Some(error) = errors.iter().find(|error| is_error_in(error, test, with_change)) else { continue };
            let text = self.copy.read(&test.file)?;
            let lines = lines_of(test, with_change);
            let mut own = text.split('\n').skip(lines.start.saturating_sub(1)).take(lines.len());
            test.verdict = if own.any(|line| TYPE_ASSERTION.is_match(line)) { Verdict::Proved } else { Verdict::TypeOnly };
            test.reason.clone_from(&error.message);
        }
        Ok(())
    }
}

/// The lines from a test to the next one of its file.
fn lines_of(test: &Judged, report: &Report) -> ops::Range<usize> {
    let starts = report.tests.iter().filter(|other| other.file == test.file).map(|other| other.line);
    test.line..starts.filter(|line| *line > test.line).min().unwrap_or(usize::MAX)
}

fn is_error_in(error: &TypeError, test: &Judged, report: &Report) -> bool {
    error.file == test.file && lines_of(test, report).contains(&error.line)
}
