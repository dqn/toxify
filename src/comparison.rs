use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use indexmap::IndexMap;

use crate::change::{Change, Range};
use crate::child::{Answer, Limits, Runner};
use crate::copy::Copy;
use crate::declared::Declarations;
use crate::directories::temporary_in;
use crate::errors::{Error, Result, log};
use crate::files::{FileKind, file_kind};
use crate::kept_vitest::{KeptVitest, RunRequest, Start};
use crate::syntax::Lines;
use crate::text::{distinct, group_by, pattern};
use crate::typecheck::{Checker, TypeError};
use crate::verdict::{Judged, Touched, Verdict, doubt, gained, judge, looped, unproved};
use crate::vitest::{Names, Report, WORKERS, judging, list_tests, read_report, run_errors, run_vitest};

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
    pub kept: RefCell<Option<Kept>>,
    /// The files that are what they were in the first run, although something wrote to them since the
    /// last one.
    pub restored: RefCell<Vec<String>>,
}

/// The Vitest that stays between the runs, while it tells the same as a new one for each would.
pub struct Kept {
    vitest: KeptVitest,
    has_run: bool,
}

/// Arguments of a run that a Vitest that stays does not do.
const OTHERS: [&str; 3] = ["--typecheck", "--reporter", "--outputFile"];

fn report_in(root: &Path) -> PathBuf {
    root.join(".git/karaburi-kept.json")
}

/// What to say of test files that Vitest runs no test of, while nothing went wrong.
pub fn left_out(files: &[String]) -> String {
    let them = if files.len() == 1 { "it" } else { "them" };
    format!("Vitest runs no test of {}: its config or the arguments after -- leave {them} out", files.join(", "))
}

impl Kept {
    /// Have one load, for a copy that is to be in `root`, unless a new one for each run could tell
    /// something else, such as when the change is to a config. `here` is the current directory, which
    /// is `cwd` in the copy.
    pub fn load(runner: &Runner, (root, cwd): (&Path, &Path), here: &Path, change: &Change, args: &[String]) -> Result<Option<Self>> {
        let is_other = |arg: &String| OTHERS.iter().any(|other| arg.starts_with(other));
        if change.reverted.iter().any(|name| file_kind(name) == FileKind::Other) || args.iter().any(is_other) {
            return Ok(None);
        }
        let args: Vec<String> = ["run".to_owned()].into_iter().chain(judging(args)).collect();
        let start = Start { root, cwd, like: here, env: &[temporary_in(root)], report: Some(&report_in(root)), args: &args };
        Ok(Some(Self { vitest: KeptVitest::load(runner, &start)?, has_run: false }))
    }
}

impl Comparison<'_> {
    /// Judge the tests of these files that the change adds or edits, or that need it. None when Vitest
    /// runs no test of the files.
    pub fn judge(&self, files: &[String]) -> Result<Option<Vec<Judged>>> {
        let Change { reverted, kept, added_lines, .. } = self.change;
        log(format!("running {} test file(s) with {}", files.len(), self.range.base.label));
        if let Some(kept) = self.kept.borrow().as_ref() {
            kept.vitest.open(self.copy.modules()?.as_deref());
        }
        self.copy.record()?;
        self.restored.borrow_mut().extend_from_slice(files);
        let started = Instant::now();
        let with_change = self.run(files)?;
        let took = started.elapsed();
        if !with_change.load_errors.is_empty() {
            let lines: Vec<String> =
                with_change.load_errors.iter().map(|(file, message)| format!("{file} does not load with the change: {message}")).collect();
            return Err(Error::exit(lines.join("\n")));
        }
        if with_change.tests.is_empty() {
            // A Vitest that stays gives way to a new one when something keeps it from running any test.
            let errors = run_errors(&self.copy.dir);
            return if errors.is_empty() { Ok(None) } else { Err(Error::exit(format!("Vitest ran no test: {}", errors.join("\n")))) };
        }
        let is_run = |file: &&String| with_change.tests.iter().any(|test| test.file == **file);
        let left: Vec<String> = files.iter().filter(|file| !is_run(file)).cloned().collect();
        if !left.is_empty() {
            log(left_out(&left));
        }
        let edited = self.edited(files, &with_change)?;

        log(format!("running them without the change to {}", reverted.join(", ")));
        if !kept.is_empty() {
            log(format!("left as they are: {}", kept.join(", ")));
        }
        self.restore()?;
        self.copy.set_files(&self.range.base.base, reverted)?;
        let within = |count: usize| Limits { time: None, cpu: Some(Duration::from_secs(10) + took * 3 * (*WORKERS).min(count) as u32) };
        let (mut without, endless) = self.run_each_within(files, within)?;
        // A test from before on a line that its file gains is an edited one, and no added one.
        let added_lines: IndexMap<String, Lines> =
            edited.iter().map(|(file, edited)| (file.clone(), &added_lines[file] - edited)).collect();
        let touched = Touched { added_lines: &added_lines, gained: self.gained(&with_change, &added_lines)?, edited };
        let (created, unloaded) = self.unloaded(&without);
        if !unloaded.is_empty() {
            log(format!("running {} again with {}, which it does not load without", unloaded.join(", "), created.join(", ")));
            self.restore()?;
            self.copy.set_files(&self.range.head, &created)?;
            // The code from before was never run with those files, so it can take forever.
            if let Some(report) = self.run_within(&unloaded, Limits { time: Some(took * 2 + Duration::from_secs(10)), cpu: None })? {
                // What passes can be a test of those files, so it stays unknown.
                without.tests.extend(report.tests.into_iter().filter(|test| test.status == "failed"));
            } else {
                log(format!("{} did not end in time that way, which says nothing about its tests", unloaded.join(", ")));
            }
        }
        let mut judged = judge(&touched, &with_change, &without);
        for test in judged.iter_mut().filter(|test| test.verdict == Verdict::Inconclusive && endless.contains(&test.file)) {
            test.reason = format!("{} did not end in time without the change", test.file);
        }
        for (file, message) in without.load_errors.iter().filter(|(file, _)| !judged.iter().any(|test| test.file == **file)) {
            log(format!("{file} does not load without the change, which says nothing about its tests: {message}"));
        }
        if !unloaded.is_empty() {
            self.confirm(&mut judged, |file| unloaded.contains(file))?;
            self.restore()?;
            self.copy.set_files(&self.range.base.base, &created)?;
        }
        self.confirm(&mut judged, |file| !unloaded.contains(file))?;
        self.close();
        self.check_types(&mut judged, &with_change)?;
        Ok(Some(judged))
    }

    pub fn close(&self) {
        if let Some(kept) = self.kept.take() {
            kept.vitest.close();
        }
    }

    fn run(&self, files: &[String]) -> Result<Report> {
        self.run_within(files, Limits::default())?.ok_or_else(|| Error::exit("Vitest ran out of time"))
    }

    /// Run the files, one after another when they do not end within the limits, which `within` gives for
    /// a number of files. Returns the ones that do not end as well: the code can have a loop without an
    /// end that the change is there to fix.
    fn run_each_within(&self, files: &[String], within: impl Fn(usize) -> Limits) -> Result<(Report, Vec<String>)> {
        if let Some(report) = self.run_within(files, within(files.len()))? {
            return Ok((report, Vec::new()));
        }
        let (mut all, mut endless) = (Report::default(), Vec::new());
        if files.len() == 1 {
            return Ok((all, files.to_vec()));
        }
        log("they do not end that way, so one file after another");
        for file in files {
            self.restore()?;
            match self.run_within(std::slice::from_ref(file), within(1))? {
                Some(report) => all.extend(report),
                None => endless.push(file.clone()),
            }
        }
        Ok((all, endless))
    }

    /// None when it goes over the limits.
    fn run_within(&self, files: &[String], limits: Limits) -> Result<Option<Report>> {
        let answer = self.run_kept(files, limits)?;
        if let Answer::Reply(report) = answer {
            return Ok(Some(report));
        }
        self.close();
        if matches!(answer, Answer::Timeout) {
            return Ok(None);
        }
        run_vitest(self.runner, &self.copy.dir, self.cwd, files, self.args, limits)
    }

    /// `Ended` when it takes a new Vitest to tell.
    fn run_kept(&self, files: &[String], limits: Limits) -> Result<Answer<Report>> {
        let mut kept = self.kept.borrow_mut();
        let Some(Kept { vitest, has_run }) = kept.as_mut() else { return Ok(Answer::Ended) };
        let out = report_in(&self.copy.dir);
        let _ = fs::remove_file(&out);
        let request = RunRequest {
            changed: self.change.reverted.clone(),
            restored: self.restored.take(),
            tests: Some(files.to_vec()),
            every_failure: false,
            workers: None,
        };
        let reply = match vitest.run(&request, limits)? {
            Answer::Reply(reply) => reply,
            Answer::Timeout => return Ok(Answer::Timeout),
            Answer::Ended => return Ok(Answer::Ended),
        };
        let report = read_report(&out, &self.copy.dir, files, Some(&reply.stopped))?;
        // The first run is right in any case, since nothing has changed since it started.
        let is_first = !std::mem::replace(has_run, true);
        let is_same = reply.repeats && !reply.hidden;
        if !is_same {
            vitest.close();
            *kept = None;
        }
        Ok(report.filter(|_| is_first || is_same).map_or(Answer::Ended, Answer::Reply))
    }

    /// Undo what the last run did to the files.
    fn restore(&self) -> Result<()> {
        let restored = self.copy.restore()?;
        self.restored.borrow_mut().extend(restored.into_iter().filter(|name| !self.change.reverted.contains(name)));
        Ok(())
    }

    /// The lines where the tests from before are declared that the change edits, by file.
    fn edited(&self, files: &[String], with_change: &Report) -> Result<HashMap<String, Lines>> {
        let edited = files.iter().map(|file| {
            let tests: Lines = with_change.tests.iter().filter(|test| test.file == *file).map(|test| test.line).collect();
            let added = &self.change.added_lines[file];
            // Only a test on a line that the file gains can be one that it had before on another.
            let is_read = !self.change.created.contains(file) && !tests.is_disjoint(added);
            let before = is_read.then(|| self.copy.git.attempt(&["show", &format!("{}:{file}", self.range.base.base)])).flatten();
            let before = Declarations::of(file, before.as_deref().unwrap_or_default());
            Ok((file.clone(), Declarations::of(file, &self.copy.read(file)?).edited(&before, &tests, added)))
        });
        edited.collect()
    }

    /// The files and names of the tests that a table or a loop gains.
    fn gained(&self, with_change: &Report, added_lines: &IndexMap<String, Lines>) -> Result<HashSet<(String, String)>> {
        let in_loops = looped(with_change, added_lines);
        if in_loops.is_empty() {
            return Ok(HashSet::new());
        }
        let files = distinct(in_loops.iter().map(|test| &test.file));
        self.restore()?;
        self.copy.set_files(&self.range.base.base, &files)?;
        let listed = self.list(&files)?;
        self.restore()?;
        self.copy.set_files(&self.range.head, &files)?;
        self.restored.borrow_mut().extend_from_slice(&files);
        let Some(before) = listed else {
            log(
                "Vitest does not list the tests from before the change, so a row that it adds to a table counts only when it fails without it",
            );
            return Ok(HashSet::new());
        };
        Ok(gained(&in_loops, &before))
    }

    /// The names of the tests in the files as they are now.
    fn list(&self, files: &[String]) -> Result<Option<Names>> {
        if let Some(kept) = self.kept.borrow().as_ref()
            && let Some(names) = kept.vitest.list(&[&self.change.reverted, files].concat(), files)?
        {
            return Ok(Some(names));
        }
        list_tests(self.runner, &self.copy.dir, self.cwd, files, self.args)
    }

    /// The files that the change adds, and the test files from before that do not load without them.
    fn unloaded(&self, without: &Report) -> (Vec<String>, Vec<String>) {
        let created: Vec<String> = self.change.reverted.iter().filter(|name| self.change.created.contains(*name)).cloned().collect();
        let is_from_before = |file: &&String| !created.is_empty() && !self.change.created.contains(*file);
        let unloaded = without.load_errors.keys().filter(is_from_before).cloned().collect();
        (created, unloaded)
    }

    /// Run what fails without the change once more, in the files that `is_wanted` chooses: a test can
    /// fail for another reason, such as the time it takes.
    fn confirm(&self, judged: &mut [Judged], is_wanted: impl Fn(&String) -> bool) -> Result<()> {
        let proved = judged.iter().filter(|test| test.verdict == Verdict::Proved).map(|test| &test.file);
        let failing = distinct(proved.filter(|file| is_wanted(file)));
        if !failing.is_empty() {
            self.restore()?;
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
        self.restore()?;
        let mut checker = Checker::new(self.runner, &self.copy.dir);
        let mut errors = checker.errors(&passing, &[])?;
        errors.retain(|error| unproved(judged).any(|test| is_error_in(error, test, with_change)));
        if errors.is_empty() {
            return Ok(());
        }
        self.copy.set_files(&self.range.head, &self.change.reverted)?;
        let already: HashSet<TypeError> = checker.errors(&passing, &self.change.reverted)?.into_iter().collect();
        errors.retain(|error| !already.contains(error));
        self.judge_types(judged, with_change, &errors)
    }

    /// Judge the tests that have a type error only without the change. The error is proof when the test
    /// makes a type assertion. Otherwise it can be the point of the test or a side effect of its calls.
    fn judge_types(&self, judged: &mut [Judged], with_change: &Report, errors: &[TypeError]) -> Result<()> {
        let has_error = |test: &Judged| errors.iter().any(|error| is_error_in(error, test, with_change));
        let near = judged.iter_mut().filter(|test| test.verdict == Verdict::Unproved && has_error(test));
        for (file, tests) in group_by(near, |test| test.file.clone()) {
            let text = self.copy.read(&file)?;
            let declared = Declarations::of(&file, &text);
            for test in tests {
                let lines = lines_of(test, with_change);
                // What comes after the call that declares the test belongs to others, such as a helper of the next one.
                let lines = lines.start..declared.end_of(test.line).map_or(lines.end, |end| lines.end.min(end + 1));
                let Some(error) = errors.iter().find(|error| error.file == file && lines.contains(&error.line)) else { continue };
                let mut own = text.split('\n').skip(lines.start.saturating_sub(1)).take(lines.len());
                test.verdict = if own.any(|line| TYPE_ASSERTION.is_match(line)) { Verdict::Proved } else { Verdict::TypeOnly };
                test.reason.clone_from(&error.message);
            }
        }
        Ok(())
    }
}

/// The lines from a test to the next one of its file, which hold those of the test.
fn lines_of(test: &Judged, report: &Report) -> ops::Range<usize> {
    let starts = report.tests.iter().filter(|other| other.file == test.file).map(|other| other.line);
    test.line..starts.filter(|line| *line > test.line).min().unwrap_or(usize::MAX)
}

fn is_error_in(error: &TypeError, test: &Judged, report: &Report) -> bool {
    error.file == test.file && lines_of(test, report).contains(&error.line)
}
