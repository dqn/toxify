use std::panic::resume_unwind;
use std::path::PathBuf;
use std::thread;
use std::time::{Instant, SystemTime};

use crate::args::{Spec, flag, parse, value};
use crate::change::{Change, Chosen, committed, read_change};
use crate::checkout::Checkout;
use crate::child::Runner;
use crate::comparison::{Comparison, Kept, Side, left_out};
use crate::copy::{Copy, Listing};
use crate::describe_tests::{describe, json, notices};
use crate::errors::{Error, Result, log, only_print, print};
use crate::files::is_e2e;
use crate::log::{LogRecord, append_log, iso, logged_tests};
use crate::paths::{directory_in, text as path_text};
use crate::verdict::{Judged, Verdict};
use crate::vitest::{WORKERS, require_vitest};

pub const HELP: &str = r#"usage: maomao tests [options] [-- <vitest args>]
       maomao tests report <log>   (sums up what --log wrote)

Runs the tests a change adds or edits with the change and with its source files reverted, and lists
the ones that pass both times. The change is what HEAD adds since its merge base with the default
branch, unless an option says otherwise. Run it in the package that has the tests. It works on
temporary copies of the commit, so it neither edits the checkout nor sees uncommitted changes. The
tests run with the change and without it at the same time, and alone again where that may have made
them fail. Those in e2e directories never run twice at once.

options:
  --since <commit>     take the merge base with this commit, not with the default branch
  --commit <commit>    judge what this commit adds, or a range as <base>..<head>
  --source <pathspec>  also revert the changed files it matches (repeatable)
  --exclude <pathspec> do not revert the changed files it matches (repeatable)
  --e2e                also run the added tests in e2e directories, which may act on real services
  --json               print the result as JSON
  --github             also print a notice for GitHub Actions to show at each test that passes
                       without the change
  --log <file>         append the verdicts on the added tests and the time the run took to this file,
                       as a line of JSON
  -h, --help           print this help

exit status:
  0  no added test passes without the change; an edited one can
  1  an added test passes without the change
  2  cannot tell: wrong usage, or an added test that fails with the change"#;

const SPECS: &[Spec] = &[
    value("since"),
    value("commit"),
    value("source"),
    value("exclude"),
    flag("e2e"),
    flag("json"),
    flag("github"),
    value("log"),
    flag("help"),
];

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
        return only_print(HELP);
    }
    if let Some(name) = args.positionals.first() {
        return Err(Error::exit(format!("maomao tests takes no path, got {name}; a commit goes after --commit")));
    }
    if args.has("since") && args.has("commit") {
        return Err(Error::exit("--since goes without --commit"));
    }
    if args.has("github") && args.has("json") {
        return Err(Error::exit("--github goes without --json"));
    }

    let here = Checkout::current()?;
    let listing = Listing::start(&here.git, true);
    let named = args.get("commit").map(str::to_owned).or_else(|| args.get("since").map(|since| format!("{since}...HEAD")));
    let range = committed(&here.git, named.as_deref())?;
    let chosen = Chosen { directory: &here.directory(), source: &args.all("source"), exclude: &args.all("exclude") };
    let change = read_change(&here.git, &range.base.base, &range.head, &chosen)?;
    let label = range.base.label.as_str();
    if let Some(file) = args.get("log") {
        *logged = Some((here.cwd.join(file), started_record(&here, &range.head, at)?));
    }
    let mut finish = |message: &str, tests: &[Judged]| {
        if let Some((_, record)) = logged {
            record.tests = logged_tests(tests);
        }
        let notices = if args.has("github") { notices(tests) } else { String::new() };
        print(&if args.has("json") { json(label, &change, tests) } else { format!("{message}\n{notices}") });
    };

    let files = files_to_run(&here, &change, args.has("e2e"));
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
    require_vitest(&here.git.root, &here.cwd)?;
    let runner = Runner::new()?;
    let vitest_args = args.rest.as_deref().unwrap_or_default();
    let directory = here.directory();
    // With a copy for each, the tests run with the change and without it at the same time, unless they may act on
    // the same services.
    let count = if *WORKERS > 1 && !files.iter().any(|name| is_e2e(name)) { 2 } else { 1 };
    let roots = (0..count).map(|_| listing.directory(&directory)).collect::<Result<Vec<_>>>()?;
    let cwds: Vec<PathBuf> = roots.iter().map(|root| directory_in(root, &directory)).collect();
    // Without it, each run says what is wrong.
    let load = |(root, cwd): (&PathBuf, &PathBuf)| Kept::load(&runner, (root, cwd), &here.cwd, &change, vitest_args).ok().flatten();
    let kept: Vec<Option<Kept>> = roots.iter().zip(&cwds).map(load).collect();
    let copies = thread::scope(|scope| {
        let telling = scope.spawn(|| here.log_uncommitted(change.reverted.iter().chain(&files)));
        let copies = runner.unless_stopped(Copy::in_each(&roots, listing, Some(&range.head), &directory))?;
        match telling.join().unwrap_or_else(|panic| resume_unwind(panic)) {
            Ok(()) => Ok(copies),
            Err(error) => {
                copies.iter().for_each(|copy| copy.remove());
                Err(error)
            }
        }
    })?;
    let side = |((copy, cwd), kept)| Side::new(&runner, copy, cwd, &change.reverted, vitest_args, kept);
    let mut sides = copies.into_iter().zip(cwds).zip(kept).map(side);
    let with = sides.next().expect("there is at least one copy");
    let comparison = Comparison { range: &range, change: &change, with, without: sides.next() };
    let judged = comparison.judge(&files);
    comparison.remove();
    let Some(judged) = runner.unless_stopped(judged)? else {
        finish(&left_out(&files), &[]);
        return Ok(0);
    };
    if judged.is_empty() {
        finish(&format!("{nothing}, and no test of {} fails without the change", files.join(", ")), &[]);
        return Ok(0);
    }
    finish(&describe(&judged), &judged);
    let has = |verdict| judged.iter().any(|test| test.added && test.verdict == verdict);
    let passes = has(Verdict::Unproved);
    if passes {
        log("a test that is meant to show the change has to fail without it; one that pins what the change keeps can stay as it is");
    }
    Ok(if has(Verdict::Broken) { 2 } else { i32::from(passes) })
}

/// What a run on a commit that starts now is to note.
fn started_record(here: &Checkout, head: &str, at: SystemTime) -> Result<LogRecord> {
    Ok(LogRecord {
        at: iso(at),
        repository: here.git.run(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?.trim().to_owned(),
        branch: here.git.attempt(&["symbolic-ref", "--short", "-q", "HEAD"]).map(|name| name.trim().to_owned()),
        directory: path_text(&here.directory()),
        head: head.to_owned(),
        tests: Vec::new(),
        exit: 0,
        ms: 0,
    })
}

/// The test files in the current directory that the change adds lines to. It tells which it leaves out.
fn files_to_run(here: &Checkout, change: &Change, with_e2e: bool) -> Vec<String> {
    let with_additions = change.added_lines.iter().filter(|(_, lines)| !lines.is_empty()).map(|(name, _)| name.clone());
    let (inside, outside): (Vec<String>, Vec<String>) = with_additions.partition(|name| here.is_here(name));
    let (files, e2e): (Vec<String>, Vec<String>) = inside.into_iter().partition(|name| with_e2e || !is_e2e(name));
    if !outside.is_empty() {
        log(format!("not run, outside the current directory: {}", outside.join(", ")));
    }
    if !e2e.is_empty() {
        log(format!("not run without --e2e: {}", e2e.join(", ")));
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::options_in;

    #[test]
    fn names_in_the_help_the_options_it_takes_and_no_other() {
        assert_eq!(options_in(HELP), SPECS.iter().map(|spec| spec.name).collect());
    }
}
