use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use indexmap::{IndexMap, IndexSet};
use serde::Serialize;

use crate::args::{Spec, flag, parse, value};
use crate::change::{Change, Range, committed, read_change, uncommitted};
use crate::child::Runner;
use crate::copy::Copy;
use crate::errors::{Error, Result, log, print};
use crate::files::is_e2e;
use crate::git::{Git, forget_hook_repository};
use crate::lines::is_in;
use crate::log::{LogRecord, append_log, iso, logged_tests};
use crate::paths::{relative, text as path_text};
use crate::text::pattern;
use crate::typecheck::{TypeError, type_errors};
use crate::verdict::{Judged, Verdict, judge};
use crate::vitest::{Report, run_vitest};

pub const HELP: &str = r#"usage: karaburi [options] [<commit> | <base>..<head>] [-- <vitest args>]
       karaburi lines [options] [<commit> | <base>..<head>] [-- <command>]   (see karaburi lines --help)
       karaburi report <log>   (sums up what --log wrote)

Runs the tests a change adds twice, with the change and with its source files reverted, and lists
the ones that pass both times. Without a commit or a range, the change is what HEAD adds since its
merge base with the default branch. Run it in the package that has the tests. It works on a
temporary copy of the commit, so it neither edits the checkout nor sees uncommitted changes.

options:
  --source <pathspec>  also revert the changed files it matches (repeatable)
  --keep <pathspec>    do not revert the changed files it matches (repeatable)
  --e2e                also run the added tests in e2e directories, which may act on real services
  --json               print the result as JSON
  --log <file>         append the verdicts and the time the run took to this file, as a line of JSON
  -h, --help           print this help

exit status:
  0  no added test passes without the change
  1  an added test passes without the change
  2  cannot tell: wrong usage, or an added test that fails with the change"#;

const SPECS: &[Spec] = &[value("source"), value("keep"), flag("e2e"), flag("json"), value("log"), flag("help")];

pattern! {
    TYPE_ASSERTION = r"\b(expectTypeOf|assertType)\b|@ts-expect-error";
}

/// Where to note the run, and what is known of it.
type Logged = Option<(PathBuf, LogRecord)>;

/// Judge the tests a change adds, and note the run, with the status `status_of` gives, where `--log`
/// asks for that.
pub fn judge_and_log(given: &[String], status_of: impl Fn(&Result<i32>) -> i32) -> Result<i32> {
    let (at, started) = (SystemTime::now(), Instant::now());
    let mut logged = None;
    let result = judge_added(given, at, &mut logged);
    let Some((file, mut record)) = logged else { return result };
    let status = status_of(&result);
    (record.exit, record.ms) = (status, started.elapsed().as_millis() as u64);
    if let Err(error) = append_log(&file, &record) {
        log(format!("could not write the log: {error}"));
    }
    Ok(status)
}

fn judge_added(given: &[String], at: SystemTime, logged: &mut Logged) -> Result<i32> {
    let args = parse(SPECS, given)?;
    if args.has("help") {
        print(&format!("{HELP}\n"));
        return Ok(0);
    }
    if args.positionals.len() > 1 {
        return Err(Error::exit(format!("expected one commit or range, got {}", args.positionals.join(" "))));
    }

    forget_hook_repository();
    let cwd = fs::canonicalize(env::current_dir()?)?;
    let git = Git::containing(&cwd)?;
    let range = committed(&git, args.positionals.first().map(String::as_str))?;
    let change = read_change(&git, &range.base.base, &range.head, &args.all("source"), &args.all("keep"))?;
    let label = range.base.label.as_str();
    if let Some(file) = args.get("log") {
        let record = LogRecord {
            at: iso(at),
            repository: git.run(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?.trim().to_owned(),
            branch: git.attempt(&["symbolic-ref", "--short", "-q", "HEAD"]).map(|name| name.trim().to_owned()),
            directory: path_text(&relative(&git.root, &cwd)),
            head: range.head.clone(),
            tests: Vec::new(),
            exit: 0,
            ms: 0,
        };
        *logged = Some((cwd.join(file), record));
    }
    let mut finish = |message: &str, tests: &[Judged]| {
        if let Some((_, record)) = logged {
            record.tests = logged_tests(tests);
        }
        print(&if args.has("json") { json(label, &change, tests) } else { format!("{message}\n") });
    };

    let with_additions = change.added_lines.iter().filter(|(_, lines)| !lines.is_empty()).map(|(name, _)| name.clone());
    let (here, outside): (Vec<String>, Vec<String>) = with_additions.partition(|name| is_in(&cwd, &git, name));
    let (files, e2e): (Vec<String>, Vec<String>) = here.into_iter().partition(|name| args.has("e2e") || !is_e2e(name));
    if !outside.is_empty() {
        log(format!("not run, outside the current directory: {}", outside.join(", ")));
    }
    if !e2e.is_empty() {
        log(format!("not run without --e2e: {}", e2e.join(", ")));
    }
    if change.reverted.is_empty() {
        if !change.helpers.is_empty() {
            log(format!("taken for test helpers: {}; --source <pathspec> reverts them", change.helpers.join(", ")));
        }
        finish(&format!("{label} changes no source file, so there is nothing to revert"), &[]);
        return Ok(0);
    }
    let nothing = format!("{label} has no added test here");
    if files.is_empty() {
        finish(&nothing, &[]);
        return Ok(0);
    }
    let dirty = uncommitted(&git, &change.reverted.iter().chain(&files).collect::<Vec<_>>())?;
    if !dirty.is_empty() {
        log(format!("uncommitted changes are left out: {}", dirty.join(", ")));
    }

    let runner = Runner::new()?;
    let copy = Copy::create(&git, Some(&range.head)).or_else(|error| runner.check().and(Err(error)))?;
    let directory = copy.dir.join(relative(&git.root, &cwd));
    let judged = judge_in(&copy, &directory, &runner, (&range, &change), &files, args.rest.as_deref().unwrap_or_default());
    copy.remove();
    let judged = judged.or_else(|error| runner.check().and(Err(error)))?;
    if judged.is_empty() {
        finish(&nothing, &[]);
        return Ok(0);
    }
    finish(&describe(&judged), &judged);
    let has = |verdict| judged.iter().any(|test| test.verdict == verdict);
    if has(Verdict::Unproved) {
        log("a test that is meant to show the change has to fail without it; one that pins what the change keeps can stay as it is");
        return Ok(1);
    }
    Ok(if has(Verdict::Broken) { 2 } else { 0 })
}

fn judge_in(
    copy: &Copy,
    cwd: &Path,
    runner: &Runner,
    (range, change): (&Range, &Change),
    files: &[String],
    args: &[String],
) -> Result<Vec<Judged>> {
    let vitest = || run_vitest(runner, &copy.dir, cwd, files, args, None)?.ok_or_else(|| Error::exit("Vitest ran out of time"));

    log(format!("running {} test file(s) with {}", files.len(), range.base.label));
    copy.record()?;
    let with_change = vitest()?;
    if !with_change.load_errors.is_empty() {
        let lines: Vec<String> =
            with_change.load_errors.iter().map(|(file, message)| format!("{file} does not load with the change: {message}")).collect();
        return Err(Error::exit(lines.join("\n")));
    }
    if !with_change.tests.iter().any(|test| change.added_lines.get(&test.file).is_some_and(|lines| lines.contains(&test.line))) {
        return Ok(Vec::new());
    }

    log(format!("running them without the change to {}", change.reverted.join(", ")));
    if !change.kept.is_empty() {
        log(format!("left as they are: {}", change.kept.join(", ")));
    }
    copy.restore()?;
    copy.set_files(&range.base.base, &change.reverted)?;
    let mut judged = judge(&change.added_lines, &with_change, &vitest()?);

    let passing: IndexSet<&String> = judged.iter().filter(|test| test.verdict == Verdict::Unproved).map(|test| &test.file).collect();
    let passing: Vec<String> = passing.into_iter().cloned().collect();
    let mut types_without = type_errors(runner, &copy.dir, &passing)?;
    if !types_without.is_empty() {
        copy.set_files(&range.head, &change.reverted)?;
        let already: HashSet<TypeError> = type_errors(runner, &copy.dir, &passing)?.into_iter().collect();
        types_without.retain(|error| !already.contains(error));
        judge_types(copy, &mut judged, &with_change, &types_without)?;
    }
    Ok(judged)
}

/// Judge the tests that have a type error only without the change. The error is proof when the test
/// makes a type assertion. Otherwise it can be the point of the test or a side effect of its calls.
fn judge_types(copy: &Copy, judged: &mut [Judged], report: &Report, errors: &[TypeError]) -> Result<()> {
    for test in judged.iter_mut().filter(|test| test.verdict == Verdict::Unproved) {
        let starts = report.tests.iter().filter(|other| other.file == test.file).map(|other| other.line);
        let end = starts.filter(|line| *line > test.line).min().unwrap_or(usize::MAX);
        let Some(error) = errors.iter().find(|error| error.file == test.file && (test.line..end).contains(&error.line)) else { continue };
        let text = copy.read(&test.file)?;
        let asserts = text.split('\n').skip(test.line.saturating_sub(1)).take(end - test.line).any(|line| TYPE_ASSERTION.is_match(line));
        test.verdict = if asserts { Verdict::Proved } else { Verdict::TypeOnly };
        test.reason.clone_from(&error.message);
    }
    Ok(())
}

fn json(change: &str, Change { reverted, kept, .. }: &Change, tests: &[Judged]) -> String {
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
        Verdict::Inconclusive => ("?", "did not run without the change"),
        Verdict::Broken => ("!", "fails with the change too"),
        Verdict::Skipped => ("-", "is skipped"),
    }
}

fn describe(judged: &[Judged]) -> String {
    let mut not_judged: IndexMap<(&str, &str), Vec<&Judged>> = IndexMap::new();
    for test in judged.iter().filter(|test| test.verdict == Verdict::Inconclusive) {
        not_judged.entry((&test.file, &test.reason)).or_default().push(test);
    }
    let mut lines = Vec::new();
    for test in judged {
        let Judged { file, line, name, verdict, reason } = test;
        let alike = not_judged.get(&(file.as_str(), reason.as_str())).filter(|_| *verdict == Verdict::Inconclusive);
        if alike.is_some_and(|alike| !std::ptr::eq(alike[0], test)) {
            continue;
        }
        let what = match alike.map_or(1, Vec::len) {
            1 => format!("{file}:{line} {name}"),
            many => format!("{file} {many} test(s)"),
        };
        let (mark, meaning) = explained(*verdict);
        lines.push(format!(" {mark} {what}"));
        let detail: Vec<&str> = [meaning, reason].into_iter().filter(|text| !text.is_empty()).collect();
        if !detail.is_empty() {
            lines.push(format!("     {}", detail.join(": ")));
        }
    }
    let count = |verdict| judged.iter().filter(|test| test.verdict == verdict).count();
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
    lines.extend([String::new(), format!("{} added: {proved} fail without the change, {unproved} pass{rest}", judged.len())]);
    if count(Verdict::Inconclusive) > 0 {
        lines.push("Not judged says nothing about a test; karaburi lines tells what it notices.".to_owned());
    }
    lines.join("\n")
}
