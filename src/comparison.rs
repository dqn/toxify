use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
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
use crate::task::join_all;
use crate::text::{distinct, group_by, pattern};
use crate::typecheck::{Checker, TypeError};
use crate::verdict::{Judged, Touched, Verdict, doubt, gained, judge, looped, unproved};
use crate::vitest::{Names, Report, STOPPED, WORKERS, judging, list_tests, read_report, run_errors, run_vitest};

pattern! {
    TYPE_ASSERTION = r"\b(expectTypeOf|assertType)\b|@ts-expect-error";
    // Why a test file does not load without what the change adds, whatever else runs.
    MISSING = r"Cannot find|Failed to (resolve|load)|does not provide an export";
}

/// Lines by file.
type LinesOf = HashMap<String, Lines>;
/// The files and names of tests.
type NamesOf = HashSet<(String, String)>;

/// Runs tests with a change and without it, in copies of the commit that has it.
pub struct Comparison<'a> {
    pub range: &'a Range,
    pub change: &'a Change,
    /// Where they run with the change.
    pub with: Side<'a>,
    /// Where they run without it meanwhile, or None when they are to do so after that.
    pub without: Option<Side<'a>>,
}

/// A copy of the commit that has the change, in which tests run one time after another.
pub struct Side<'a> {
    runner: &'a Runner,
    copy: Arc<Copy>,
    /// Where to run, in the copy.
    cwd: PathBuf,
    /// The files that are not always as the commit has them.
    reverted: &'a [String],
    /// The arguments for Vitest.
    args: &'a [String],
    kept: Mutex<Option<Kept>>,
    /// The files that are what they were in the first run, although something wrote to them since the
    /// last one.
    restored: Mutex<Vec<String>>,
}

/// The Vitest that stays between the runs, while it tells the same as a new one for each would.
pub struct Kept {
    vitest: KeptVitest,
    has_run: bool,
}

/// Arguments of a run that a Vitest that stays does not do.
const OTHERS: [&str; 3] = ["--typecheck", "--reporter", "--outputFile"];

fn report_in(root: &Path) -> PathBuf {
    root.join(".git/maomao-kept.json")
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

impl<'a> Side<'a> {
    /// `start` has the directory of the copy, and where to run in it.
    pub fn new(runner: &'a Runner, copy: Arc<Copy>, cwd: PathBuf, reverted: &'a [String], args: &'a [String], kept: Option<Kept>) -> Self {
        Self { runner, copy, cwd, reverted, args, kept: Mutex::new(kept), restored: Mutex::default() }
    }

    /// Get ready to run the files, with the changed ones as they are in the commit `before` if it is given.
    fn open(&self, files: &[String], before: Option<&str>) -> Result<()> {
        self.copy.record()?;
        if let Some(before) = before {
            self.copy.set_files(before, self.reverted)?;
        }
        if let Some(kept) = self.kept.lock().unwrap().as_ref() {
            kept.vitest.open(self.copy.modules()?.as_deref());
        }
        self.restored.lock().unwrap().extend_from_slice(files);
        Ok(())
    }

    fn close(&self) {
        if let Some(kept) = self.kept.lock().unwrap().take() {
            kept.vitest.close();
        }
    }

    pub fn remove(&self) {
        self.close();
        self.copy.remove();
    }

    fn run(&self, files: &[String], workers: Option<usize>) -> Result<Report> {
        self.run_within(files, Limits::default(), workers)?.ok_or_else(|| Error::exit("Vitest ran out of time"))
    }

    /// Run the files one after another, as they do not end within the limits. Returns the ones that do not
    /// end that way too: the code can have a loop without an end that the change is there to fix.
    fn run_each_within(&self, files: &[String], limits: Limits) -> Result<(Report, Vec<String>)> {
        let (mut all, mut endless) = (Report::default(), Vec::new());
        if files.len() == 1 {
            return Ok((all, files.to_vec()));
        }
        log("they do not end that way, so one file after another");
        for file in files {
            self.restore()?;
            match self.run_within(std::slice::from_ref(file), limits, None)? {
                Some(report) => all.extend(report),
                None => endless.push(file.clone()),
            }
        }
        Ok((all, endless))
    }

    /// None when it goes over the limits.
    fn run_within(&self, files: &[String], limits: Limits, workers: Option<usize>) -> Result<Option<Report>> {
        let answer = self.run_kept(files, limits, workers)?;
        if let Answer::Reply(report) = answer {
            return Ok(Some(report));
        }
        self.close();
        if matches!(answer, Answer::Timeout) {
            return Ok(None);
        }
        run_vitest(self.runner, &self.copy.dir, &self.cwd, files, self.args, limits)
    }

    /// `Ended` when it takes a new Vitest to tell.
    fn run_kept(&self, files: &[String], limits: Limits, workers: Option<usize>) -> Result<Answer<Report>> {
        let mut kept = self.kept.lock().unwrap();
        let Some(Kept { vitest, has_run }) = kept.as_mut() else { return Ok(Answer::Ended) };
        let out = report_in(&self.copy.dir);
        let _ = fs::remove_file(&out);
        let request = RunRequest {
            changed: self.reverted.to_vec(),
            restored: std::mem::take(&mut *self.restored.lock().unwrap()),
            tests: Some(files.to_vec()),
            every_failure: false,
            workers,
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
        self.restored.lock().unwrap().extend(restored.into_iter().filter(|name| !self.reverted.contains(name)));
        Ok(())
    }

    /// The names of the tests in the files as they are now.
    fn list(&self, files: &[String]) -> Result<Option<Names>> {
        if let Some(kept) = self.kept.lock().unwrap().as_ref()
            && let Some(names) = kept.vitest.list(&[self.reverted, files].concat(), files)?
        {
            return Ok(Some(names));
        }
        list_tests(self.runner, &self.copy.dir, &self.cwd, files, self.args)
    }
}

impl Comparison<'_> {
    /// Judge the tests of these files that the change adds or edits, or that need it. None when Vitest
    /// runs no test of the files.
    pub fn judge(&self, files: &[String]) -> Result<Option<Vec<Judged>>> {
        log(format!("running {} test file(s) with {}", files.len(), self.range.base.label));
        self.with.open(files, None)?;
        let (with_change, took, meanwhile) = self.run_both(files)?;
        if !with_change.load_errors.is_empty() {
            let lines: Vec<String> =
                with_change.load_errors.iter().map(|(file, message)| format!("{file} does not load with the change: {message}")).collect();
            return Err(Error::exit(lines.join("\n")));
        }
        if with_change.tests.is_empty() {
            // A Vitest that stays gives way to a new one when something keeps it from running any test.
            let errors = run_errors(&self.with.copy.dir);
            return if errors.is_empty() { Ok(None) } else { Err(Error::exit(format!("Vitest ran no test: {}", errors.join("\n")))) };
        }
        let is_run = |file: &&String| with_change.tests.iter().any(|test| test.file == **file);
        let left: Vec<String> = files.iter().filter(|file| !is_run(file)).cloned().collect();
        if !left.is_empty() {
            log(left_out(&left));
        }

        let side = self.side_without();
        let ran = if self.without.is_some() {
            meanwhile
        } else {
            self.tell_without();
            side.restore()?;
            side.copy.set_files(&self.range.base.base, &self.change.reverted)?;
            side.run_within(files, within(took, files.len()), None)?
        };
        let (mut without, endless) = match ran {
            Some(report) => (report, Vec::new()),
            None => side.run_each_within(files, within(took, 1))?,
        };
        let (edited, gained, again) = if self.without.is_some() {
            thread::scope(|scope| {
                let again = scope.spawn(|| self.make_sure(&with_change, &mut without, took));
                let touched = self.touched(files, &with_change);
                let again = join_all(vec![again]).swap_remove(0)?;
                touched.map(|(edited, gained)| (edited, gained, again))
            })?
        } else {
            let (edited, gained) = self.touched(files, &with_change)?;
            (edited, gained, self.make_sure(&with_change, &mut without, took)?)
        };
        let added_lines = self.added_lines(&edited);
        let mut judged = judge(&Touched { added_lines: &added_lines, gained, edited }, &with_change, &without);
        for test in judged.iter_mut().filter(|test| test.verdict == Verdict::Inconclusive && endless.contains(&test.file)) {
            test.reason = format!("{} did not end in time without the change", test.file);
        }
        for (file, message) in without.load_errors.iter().filter(|(file, _)| !judged.iter().any(|test| test.file == **file)) {
            log(format!("{file} does not load without the change, which says nothing about its tests: {message}"));
        }
        doubt(&mut judged, &again);
        self.close();
        self.check_types(&mut judged, &with_change)?;
        Ok(Some(judged))
    }

    pub fn close(&self) {
        self.with.close();
        self.without.iter().for_each(Side::close);
    }

    pub fn remove(&self) {
        self.with.remove();
        self.without.iter().for_each(Side::remove);
    }

    /// Where the tests run without the change.
    fn side_without(&self) -> &Side<'_> {
        self.without.as_ref().unwrap_or(&self.with)
    }

    fn tell_without(&self) {
        let Change { reverted, kept, .. } = self.change;
        log(format!("running them without the change to {}", reverted.join(", ")));
        if !kept.is_empty() {
            log(format!("left as they are: {}", kept.join(", ")));
        }
    }

    /// Run the files with the change, and without it at the same time where there is a copy for that. Tells how
    /// long it took with the change, and gives None for the other run when it does not end in time.
    fn run_both(&self, files: &[String]) -> Result<(Report, Duration, Option<Report>)> {
        let Some(other) = &self.without else {
            let started = Instant::now();
            return Ok((self.with.run(files, None)?, started.elapsed(), None));
        };
        self.tell_without();
        let (limit, workers) = (OnceLock::new(), Some((*WORKERS / 2).max(1)));
        let (with_change, took, meanwhile) = thread::scope(|scope| {
            let meanwhile = scope.spawn(|| {
                other.open(files, Some(&self.range.base.base))?;
                other.run_within(files, Limits { later: Some(&limit), ..Limits::default() }, workers)
            });
            let started = Instant::now();
            let with_change = self.with.run(files, workers);
            let took = started.elapsed();
            // Without a test that runs with the change, there is nothing to compare.
            let has_run = with_change.as_ref().is_ok_and(|report| !report.tests.is_empty());
            let _ = limit.set(if has_run { within(took, files.len()).cpu.unwrap_or_default() } else { Duration::ZERO });
            (with_change, took, join_all(vec![meanwhile]).swap_remove(0))
        });
        let (mut with_change, meanwhile) = (with_change?, meanwhile?);
        // A test can fail for the other run alone, such as when both need the same port.
        let failing = with_change.failing();
        if !failing.is_empty() {
            self.with.restore()?;
            with_change.replace(&failing, self.with.run(&failing, None)?);
        }
        Ok((with_change, took, meanwhile))
    }

    /// The lines where the tests from before are declared that the change edits, by file, and the files and names
    /// of the tests that a table or a loop gains.
    fn touched(&self, files: &[String], with_change: &Report) -> Result<(LinesOf, NamesOf)> {
        let edited = self.edited(files, with_change)?;
        let gained = self.gained(with_change, &self.added_lines(&edited))?;
        Ok((edited, gained))
    }

    /// The lines that each file gains. A test from before on one of them is an edited one, and no added one.
    fn added_lines(&self, edited: &LinesOf) -> IndexMap<String, Lines> {
        edited.iter().map(|(file, edited)| (file.clone(), &self.change.added_lines[file] - edited)).collect()
    }

    /// The lines where the tests from before are declared that the change edits, by file.
    fn edited(&self, files: &[String], with_change: &Report) -> Result<LinesOf> {
        let edited = files.iter().map(|file| {
            let tests: Lines = with_change.tests.iter().filter(|test| test.file == *file).map(|test| test.line).collect();
            let added = &self.change.added_lines[file];
            // Only a test on a line that the file gains can be one that it had before on another.
            let is_read = !self.change.created.contains(file) && !tests.is_disjoint(added);
            let copy = &self.with.copy;
            let before = is_read.then(|| copy.git.attempt(&["show", &format!("{}:{file}", self.range.base.base)])).flatten();
            let before = Declarations::of(file, before.as_deref().unwrap_or_default());
            Ok((file.clone(), Declarations::of(file, &copy.read(file)?).edited(&before, &tests, added)))
        });
        edited.collect()
    }

    /// The files and names of the tests that a table or a loop gains.
    fn gained(&self, with_change: &Report, added_lines: &IndexMap<String, Lines>) -> Result<NamesOf> {
        let in_loops = looped(with_change, added_lines);
        if in_loops.is_empty() {
            return Ok(HashSet::new());
        }
        let files = distinct(in_loops.iter().map(|test| &test.file));
        // Where the tests run with the change, the files are as they were before it only for this.
        let changing = if self.without.is_some() { [self.change.reverted.as_slice(), &files].concat() } else { files.clone() };
        let (side, Range { base, head, .. }) = (&self.with, self.range);
        side.restore()?;
        side.copy.set_files(&base.base, &changing)?;
        let listed = side.list(&files)?;
        side.restore()?;
        side.copy.set_files(head, &changing)?;
        side.restored.lock().unwrap().extend_from_slice(&files);
        let Some(before) = listed else {
            log(
                "Vitest does not list the tests from before the change, so a row that it adds to a table counts only when it fails without it",
            );
            return Ok(HashSet::new());
        };
        Ok(gained(&in_loops, &before))
    }

    /// The files that the change adds, and the test files from before that do not load without them.
    fn unloaded(&self, without: &Report) -> (Vec<String>, Vec<String>) {
        let created: Vec<String> = self.change.reverted.iter().filter(|name| self.change.created.contains(*name)).cloned().collect();
        let is_from_before = |file: &&String| !created.is_empty() && !self.change.created.contains(*file);
        let unloaded = without.load_errors.keys().filter(is_from_before).cloned().collect();
        (created, unloaded)
    }

    /// Run what fails without the change once more, where that can be for another reason. Returns what comes of it,
    /// and has `without` tell what the tests do without the change while nothing else runs them.
    fn make_sure(&self, with_change: &Report, without: &mut Report, took: Duration) -> Result<Report> {
        let side = self.side_without();
        if self.without.is_some() {
            let unloaded = without.load_errors.iter().filter(|(_, message)| !MISSING.is_match(message)).map(|(file, _)| file);
            let stopped = without.tests.iter().filter(|test| test.status == STOPPED).map(|test| &test.file);
            let odd = distinct(unloaded.chain(stopped));
            if !odd.is_empty() {
                side.restore()?;
                if let Some(alone) = side.run_within(&odd, within(took, odd.len()), None)? {
                    without.replace(&odd, alone);
                }
            }
        }
        let (created, unloaded) = self.unloaded(without);
        let mut again = self.confirm(with_change, without, |file| !unloaded.contains(file))?;
        if self.without.is_some() {
            self.take_back(with_change, without, &again)?;
        }
        if unloaded.is_empty() {
            return Ok(again);
        }
        log(format!("running {} again with {}, which it does not load without", unloaded.join(", "), created.join(", ")));
        side.restore()?;
        side.copy.set_files(&self.range.head, &created)?;
        // The code from before was never run with those files, so it can take forever.
        let limits = Limits { time: Some(took * 2 + Duration::from_secs(10)), ..Limits::default() };
        if let Some(report) = side.run_within(&unloaded, limits, None)? {
            // What passes can be a test of those files, so it stays unknown.
            without.tests.extend(report.tests.into_iter().filter(|test| test.status == "failed"));
        } else {
            log(format!("{} did not end in time that way, which says nothing about its tests", unloaded.join(", ")));
        }
        again.extend(self.confirm(with_change, without, |file| unloaded.contains(file))?);
        side.restore()?;
        side.copy.set_files(&self.range.base.base, &created)?;
        Ok(again)
    }

    /// Run what fails without the change once more, in the files that `is_wanted` chooses: a test can
    /// fail for another reason, such as the time it takes.
    fn confirm(&self, with_change: &Report, without: &Report, is_wanted: impl Fn(&String) -> bool) -> Result<Report> {
        let failing = failing_only(with_change, without, |test| is_wanted(&test.file));
        self.run_those(&failing)
    }

    /// Have `without` tell that a test passes that failed there for the run with the change alone: then it passed
    /// `again`, and does so once more.
    fn take_back(&self, with_change: &Report, without: &mut Report, again: &Report) -> Result<()> {
        let mut passing = failing_only(with_change, without, |test| passes(test, again));
        let once_more = self.run_those(&passing)?;
        passing.retain(|test| passes(test, &once_more));
        for test in without.tests.iter_mut().filter(|test| passing.iter().any(|one| one.key() == test.key())) {
            (test.status, test.message) = ("passed".to_owned(), String::new());
        }
        Ok(())
    }

    /// Run the files of the tests without the change.
    fn run_those(&self, tests: &[Judged]) -> Result<Report> {
        let side = self.side_without();
        if tests.is_empty() {
            return Ok(Report::default());
        }
        side.restore()?;
        side.run(&distinct(tests.iter().map(|test| &test.file)), None)
    }

    /// Judge the tests that pass without the change by the type errors they have only then.
    fn check_types(&self, judged: &mut [Judged], with_change: &Report) -> Result<()> {
        let passing = distinct(unproved(judged).map(|test| &test.file));
        if passing.is_empty() {
            return Ok(());
        }
        let side = self.side_without();
        side.restore()?;
        let mut checker = Checker::new(side.runner, &side.copy.dir);
        let mut errors = checker.errors(&passing, &[])?;
        errors.retain(|error| unproved(judged).any(|test| is_error_in(error, test, with_change)));
        if errors.is_empty() {
            return Ok(());
        }
        side.copy.set_files(&self.range.head, &self.change.reverted)?;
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
            let text = self.with.copy.read(&file)?;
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

/// How long the processes may compute for so many of the files, which took this long with the change.
fn within(took: Duration, count: usize) -> Limits<'static> {
    Limits { cpu: Some(Duration::from_secs(10) + took * 3 * (*WORKERS).min(count) as u32), ..Limits::default() }
}

/// The tests that fail only without the change.
fn failing_only(with_change: &Report, without: &Report, is_wanted: impl Fn(&Judged) -> bool) -> Vec<Judged> {
    let none = Touched { added_lines: &IndexMap::new(), edited: HashMap::new(), gained: HashSet::new() };
    let mut failing = judge(&none, with_change, without);
    failing.retain(|test| test.verdict == Verdict::Proved && is_wanted(test));
    failing
}

fn passes(test: &Judged, report: &Report) -> bool {
    let mut runs = report.tests.iter().filter(|one| one.key() == test.key()).peekable();
    runs.peek().is_some() && runs.all(|run| run.status == "passed")
}

/// The lines from a test to the next one of its file, which hold those of the test.
fn lines_of(test: &Judged, report: &Report) -> ops::Range<usize> {
    let starts = report.tests.iter().filter(|other| other.file == test.file).map(|other| other.line);
    test.line..starts.filter(|line| *line > test.line).min().unwrap_or(usize::MAX)
}

fn is_error_in(error: &TypeError, test: &Judged, report: &Report) -> bool {
    error.file == test.file && lines_of(test, report).contains(&error.line)
}
