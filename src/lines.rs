use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;

use crate::args::{Args, Spec, flag, parse, value};
use crate::attempts::{Attempts, Options, Scope, copies_for, runs_vitest};
use crate::batch::{Batch, batch_of};
use crate::bench::Command;
use crate::change::{Base, added_lines, committed, in_checkout, moved_lines, read_change, uncommitted};
use crate::child::Runner;
use crate::copy::Copy;
use crate::describe::{Called, describe, list, notices, untried};
use crate::errors::{Error, Result, log, print};
use crate::files::is_e2e;
use crate::git::{Git, forget_hook_repository};
use crate::paths::{is_outside, relative, text as path_text};
use crate::replace::{Replacement, read_replacements};
use crate::syntax::Lines;
use crate::text::pattern;
use crate::trials::{Trial, Tried, Verdict, Wanted, chosen, each_of, replacements_in, trials_in};
use crate::variants::lines_around;

pub const HELP: &str = r#"usage: karaburi lines [options] [<commit> | <base>..<head>] [-- <command>]
       karaburi lines [options] <file>:<lines>... [-- <command>]

Removes each line a change adds to a source file, one at a time, runs the command each time, and
lists the lines it still passes without. In JavaScript and TypeScript it then changes the parts of
the lines the command needs, such as a condition, an argument, or an await, one at a time, and lists
the changes it still passes with.

Without a command, it runs Vitest: first the tests the change adds or edits, and then, for what those
do not notice, the other tests that import the file and run the line. It never runs a test in an e2e
directory by itself.

Without a commit or a range, the change is what the files in the checkout, committed or not, add
since the merge base with the default branch. With <file>:<lines>, such as src/a.ts:3,10-20, it
tries those lines of the file in the checkout, changed or not.

It works on a temporary copy, and tries the changed files in the current directory. The command runs
in the copy, also where it names the checkout by its full path, and must read those files, not a
build of them. It first prints the Git tree of the files in the copy to stderr, which tells what the
result is for.

options:
  --since <commit>     take the merge base with this commit, not with the default branch
  --source <pathspec>  also try the changed files it matches, such as .github (repeatable)
  --keep <pathspec>    do not try the changed files it matches (repeatable)
  --skip <file>:<lines>
                       do not try these lines (repeatable)
  --around             in JavaScript and TypeScript, also try the other lines of each function of at
                       most 60 lines that the change adds to
  --whole-lines        only remove lines
  --sub <regex>        only try the lines without each match of this (repeatable)
  --sub-literal <text> the same, for plain text
  --to <text>          put this in place of the matches of the --sub before it; after a --sub,
                       $1 and $<name> stand for its groups
  --list               show what it would try, and the ID of each, without a run
  --only <id>          try only this one, whatever the rest of its line does, and show the tests that
                       fail (repeatable; the start of the ID is enough)
  --again <file>       try only what an earlier run, whose --json output the file holds, says that the
                       command notices, such as one from before a change to the tests
  --timeout <seconds>  stop a run after this long, and count it as one that fails
                       (default: twice the time the command takes, plus 10)
  --budget <seconds>   stop before the runs when they would take longer, and name the batches
                       that would not
  --batch <k>/<n>      only try the k-th of n parts of the lines
  --jobs <n>           try this many at once, each in a copy of its own (default: 2 with Vitest, or 3
                       for a long run of a few test files, and otherwise 1)
  --fresh              start Vitest anew for each run, instead of keeping one running in each copy
  --json               print the result as JSON
  --github             also print a notice for GitHub Actions to show at each line that is listed
  -h, --help           print this help

exit status:
  0  the command fails without each line and with each change
  1  it passes without a line or with a change
  2  cannot tell: wrong usage, or a command that fails with every line in place"#;

const SPECS: &[Spec] = &[
    value("since"),
    value("source"),
    value("keep"),
    value("skip"),
    flag("around"),
    flag("whole-lines"),
    value("sub"),
    value("sub-literal"),
    value("to"),
    flag("list"),
    value("only"),
    value("again"),
    value("timeout"),
    value("budget"),
    value("batch"),
    value("jobs"),
    flag("fresh"),
    flag("json"),
    flag("github"),
    flag("help"),
];

pattern! {
    TARGET = r"^(.+):([0-9]+(?:-[0-9]+)?(?:,[0-9]+(?:-[0-9]+)?)*)$";
    BATCH = r"^([0-9]+)/([0-9]+)$";
}

/// The lines to try by file, and the tests to run when no command is given.
#[derive(Default)]
struct Found {
    label: String,
    files: IndexMap<String, Lines>,
    tests: Vec<String>,
    moved: HashMap<String, Lines>,
}

/// What the arguments ask for.
struct Asked {
    args: Args,
    replacements: Vec<Replacement>,
    /// Whether they name lines of files.
    has_targets: bool,
    /// The words of the command, if there is one.
    given: Vec<String>,
    timeout: Option<f64>,
    budget: Option<f64>,
    jobs: Option<usize>,
    /// The IDs of what an earlier run noticed.
    again: Option<HashSet<String>>,
    batch: Batch,
}

impl Asked {
    fn read(args: Args) -> Result<Self> {
        let of_change: Vec<_> = args.options.iter().filter(|(name, _)| matches!(*name, "sub" | "sub-literal" | "to")).cloned().collect();
        let replacements = read_replacements(&of_change)?;
        if args.has("whole-lines") && !replacements.is_empty() {
            return Err(Error::exit("--whole-lines goes without --sub"));
        }
        let targets = args.positionals.iter().filter(|name| TARGET.is_match(name)).count();
        if args.positionals.len() > targets.max(1) {
            return Err(Error::exit(format!("expected one commit or range, or lines of files, got {}", args.positionals.join(" "))));
        }
        let has_targets = targets > 0;
        if args.has("since") && !args.positionals.is_empty() {
            return Err(Error::exit("--since goes without a commit, a range, or lines"));
        }
        if has_targets && (args.has("source") || args.has("keep")) {
            return Err(Error::exit("--source and --keep choose among changed files, not lines"));
        }
        if let Some(name) = args.all("skip").iter().find(|name| !TARGET.is_match(name)) {
            return Err(Error::exit(format!("--skip takes <file>:<lines>, got {name}")));
        }
        if has_targets && args.has("around") {
            return Err(Error::exit("--around goes with a change, not with lines"));
        }
        if let Some(other) = ["json", "list"].iter().find(|other| args.has("github") && args.has(other)) {
            return Err(Error::exit(format!("--github goes without --{other}")));
        }
        if args.rest.as_ref().is_some_and(Vec::is_empty) {
            return Err(Error::exit("expected a command after --"));
        }
        let timeout = milliseconds("--timeout", args.get("timeout"))?;
        let budget = milliseconds("--budget", args.get("budget"))?;
        let jobs = args.get("jobs").map(|given| match number(given) {
            jobs if jobs >= 1.0 && jobs.fract() == 0.0 => Ok(jobs as usize),
            _ => Err(Error::exit(format!("--jobs takes a whole number from 1, got {given}"))),
        });
        let jobs = jobs.transpose()?;
        let again = args.get("again").map(noticed_in).transpose()?;
        if again.is_some() && args.has("only") {
            return Err(Error::exit("--again goes without --only"));
        }
        let batch = read_batch(args.get("batch").unwrap_or("1/1"))?;
        let given = args.rest.clone().unwrap_or_default();
        Ok(Self { args, replacements, has_targets, given, timeout, budget, jobs, again, batch })
    }
}

pub fn judge_lines(given: &[String]) -> Result<i32> {
    let args = parse(SPECS, given)?;
    if args.has("help") {
        print(&format!("{HELP}\n"));
        return Ok(0);
    }
    let asked = Asked::read(args)?;
    let args = &asked.args;

    forget_hook_repository();
    let cwd = fs::canonicalize(env::current_dir()?)?;
    let git = Git::containing(&cwd)?;
    let spec = args.positionals.first().filter(|_| !asked.has_targets);
    let commits = spec.map(|spec| committed(&git, Some(spec))).transpose()?;

    let runner = Arc::new(Runner::new()?);
    let copies = if args.has("list") { 1 } else { copies_for(&asked.given, asked.jobs) };
    let copies = Copy::several(&git, commits.as_ref().map(|range| range.head.as_str()), copies)?;
    let options = Options {
        timeout: asked.timeout,
        budget: asked.budget,
        jobs: asked.jobs,
        // Without a run, nothing changes the files that a run of Vitest has put back.
        is_vitest: runs_vitest(&asked.given) && !args.has("list"),
        keep: !args.has("fresh"),
        every_failure: args.has("only"),
    };
    let attempts = Attempts::new(Arc::clone(&runner), copies, relative(&git.root, &cwd), options);
    let status = judge(&asked, &attempts, &git, &cwd, commits.map(|range| range.base));
    attempts.close();
    // What fails can be due to the signal.
    status.or_else(|error| runner.check().and(Err(error)))
}

/// `committed` is what the change starts from, unless the files in the checkout are to be tried.
fn judge(asked: &Asked, attempts: &Attempts, git: &Git, cwd: &Path, committed: Option<Base>) -> Result<i32> {
    let Asked { args, replacements, given, .. } = asked;
    let (root, words) = (path_text(&git.root), given.clone());
    let command = Command {
        words: Arc::new(move |copy| words.iter().map(|word| in_copy(word, &root, &path_text(&copy.dir))).collect()),
        tests: None,
    };
    let command = (!given.is_empty()).then_some(command);
    if !args.has("list") {
        attempts.prepare(command.as_ref());
    }
    let copy = Arc::clone(&attempts.first()?.copy);
    log(format!("tree {}", copy.git.run(&["rev-parse", &format!("{}^{{tree}}", copy.commit)])?.trim()));
    let is_committed = committed.is_some();
    let scope = if asked.has_targets {
        given_lines(&copy, git, cwd, &args.positionals)?
    } else {
        let base = committed.map_or_else(|| in_checkout(git, args.get("since")), Ok)?;
        changed_lines(&copy, git, cwd, base, args)?
    };
    let label = &scope.label;
    if is_committed {
        let dirty = uncommitted(git, &scope.files.keys().chain(&scope.tests).collect::<Vec<_>>())?;
        if !dirty.is_empty() {
            log(format!("uncommitted changes are left out: {}", dirty.join(", ")));
        }
    }
    let skip = given_lines(&copy, git, cwd, &args.all("skip"))?.files;
    let mut found = Vec::new();
    for (file, wanted) in &scope.files {
        let text = copy.read(file)?;
        if text.contains('\0') {
            continue;
        }
        let kept =
            |lines: Lines| -> Lines { skip.get(file).map_or_else(|| lines.clone(), |skip| lines.difference(skip).copied().collect()) };
        let around = if args.has("around") { &lines_around(file, &text, wanted) - wanted } else { Lines::new() };
        let (lines, around) = (kept(wanted.clone()), kept(around));
        found.extend(if replacements.is_empty() {
            trials_in(file, &text, &Wanted { lines, around, moved: scope.moved.get(file), with_variants: !args.has("whole-lines") })
        } else {
            replacements_in(file, &text, &(&lines | &around), replacements)
        });
    }
    let all = match (&asked.again, args.get("again")) {
        (Some(again), Some(file)) => still_there(&found, again, file, label)?,
        _ if args.has("only") => chosen(&found, &args.all("only"), label)?,
        _ => found,
    };
    for replacement in replacements.iter().filter(|one| !all.iter().any(|trial| trial.given.as_ref() == Some(&one.given))) {
        log(format!("nothing to change for {}", replacement.given));
    }
    let to_try: Vec<Arc<Trial>> = all.iter().filter(|trial| trial.runs() > 0).cloned().collect();
    let trials = if args.has("batch") { batch_of(&to_try, |trial| trial.runs(), asked.batch) } else { all };
    if !to_try.is_empty() && trials.is_empty() {
        return Err(Error::exit(format!("batch {} holds no line of {label}", args.get("batch").unwrap_or_default())));
    }
    if args.has("list") {
        let listed: Vec<_> = trials.iter().filter(|trial| trial.runs() > 0).cloned().collect();
        let lines = || listed.iter().flat_map(|trial| untried(trial)).collect::<Vec<_>>();
        print(&if args.has("json") { json(label, &lines()) } else { list(&listed) });
        return Ok(0);
    }
    if !to_try.is_empty() {
        let changed: Vec<String> = scope.files.keys().chain(&scope.tests).cloned().collect();
        let of = Scope { changed: &changed, to_try: &to_try, batch: asked.batch };
        match &command {
            Some(command) => attempts.with_command(command, &trials, &of)?,
            None => attempts.with_tests(&scope.tests, &trials, &of)?,
        }
    }
    let is_tried = |one: &Tried| one.outcome.verdict != Verdict::Skipped;
    let lines: Vec<Tried> = trials
        .iter()
        .flat_map(|trial| [trial.tried()].into_iter().chain(trial.variants.iter().map(|variant| variant.tried()).filter(is_tried)))
        .collect();
    if !lines.iter().any(is_tried) {
        if !replacements.is_empty() {
            return Err(Error::exit(format!("nothing to change in {label}")));
        }
        if asked.has_targets {
            return Err(Error::exit(format!(
                "no line to try in {label}: each is blank, a comment, or one the code does not parse or build without"
            )));
        }
    }
    let called = Called {
        whole: if asked.has_targets || args.has("around") { "line(s) tried" } else { "added line(s) tried" },
        changed: if replacements.is_empty() { "change(s) inside a line" } else { "change(s) tried" },
    };
    let shown = if args.has("json") { json(label, &lines) } else { describe(&lines, args.has("only"), &called) };
    print(&if shown.is_empty() { format!("{label} adds no line to try here\n") } else { shown });
    if args.has("github") {
        print(&notices(&lines));
    }
    Ok(i32::from(lines.iter().any(|one| one.outcome.verdict == Verdict::Survived)))
}

fn json(change: &str, lines: &[impl Serialize]) -> String {
    #[derive(Serialize)]
    struct Printed<'a, T> {
        change: &'a str,
        lines: &'a [T],
    }
    serde_json::to_string_pretty(&Printed { change, lines }).expect("the result is JSON") + "\n"
}

/// The number that a text is as a whole, or NaN.
fn number(text: &str) -> f64 {
    let is_plain = !text.contains(|c: char| c.is_ascii_alphabetic() && !matches!(c, 'e' | 'E'));
    text.trim().parse().ok().filter(|_| is_plain).unwrap_or(f64::NAN)
}

fn milliseconds(option: &str, seconds: Option<&str>) -> Result<Option<f64>> {
    let Some(given) = seconds else { return Ok(None) };
    match number(given) {
        seconds if seconds > 0.0 => Ok(Some(seconds * 1000.0)),
        _ => Err(Error::exit(format!("{option} takes seconds, got {given}"))),
    }
}

/// The IDs of what an earlier run says that the command notices.
fn noticed_in(file: &str) -> Result<HashSet<String>> {
    let cannot = |error: &dyn std::fmt::Display| Error::exit(format!("cannot read {file}: {error}"));
    let result: Value = serde_json::from_slice(&fs::read(file).map_err(|error| cannot(&error))?).map_err(|error| cannot(&error))?;
    let lines = result["lines"].as_array().ok_or_else(|| Error::exit(format!("{file} is not a result of karaburi lines --json")))?;
    let is_noticed = |line: &&Value| !matches!(line["verdict"].as_str(), Some("survived" | "skipped"));
    Ok(lines.iter().filter(is_noticed).filter_map(|line| line["id"].as_str().map(str::to_owned)).collect())
}

fn still_there(trials: &[Arc<Trial>], ids: &HashSet<String>, file: &str, label: &str) -> Result<Vec<Arc<Trial>>> {
    let found: Vec<_> = each_of(trials).into_iter().filter(|trial| ids.contains(&trial.line.id)).collect();
    if found.len() < ids.len() {
        log(format!("{} of the {} that {file} noticed are not in {label} any more", ids.len() - found.len(), ids.len()));
    }
    if found.is_empty() {
        return Err(Error::exit(format!("nothing that {file} noticed is in {label}")));
    }
    Ok(found)
}

fn read_batch(given: &str) -> Result<Batch> {
    let batch = BATCH.captures(given).and_then(|found| Some(Batch { k: found[1].parse().ok()?, n: found[2].parse().ok()? }));
    batch.filter(|Batch { k, n }| (1..=*n).contains(k)).ok_or_else(|| Error::exit(format!("--batch takes <k>/<n>, got {given}")))
}

/// Whether a file, given relative to the root, is in the current directory.
pub fn is_in(cwd: &Path, git: &Git, name: &str) -> bool {
    !is_outside(&relative(cwd, &git.root.join(name)))
}

/// The lines the change up to the copy's commit adds to source files in `cwd`.
fn changed_lines(copy: &Copy, git: &Git, cwd: &Path, Base { label, base }: Base, args: &Args) -> Result<Found> {
    let change = read_change(&copy.git, &base, &copy.commit, &args.all("source"), &args.all("keep"))?;
    let in_cwd = |name: &String| is_in(cwd, git, name);
    let (sources, outside): (Vec<String>, Vec<String>) = change.reverted.into_iter().partition(in_cwd);
    if !outside.is_empty() {
        log(format!("not tried, outside the current directory: {}", outside.join(", ")));
    }
    let helpers: Vec<String> = change.helpers.into_iter().filter(in_cwd).collect();
    if !helpers.is_empty() {
        log(format!("not tried, taken for test helpers: {}; --source <pathspec> tries them", helpers.join(", ")));
    }
    let files = copy.files_among(&sources)?.into_iter().map(|name| Ok((name.clone(), added_lines(&copy.git, &base, &copy.commit, &name)?)));
    Ok(Found {
        label,
        files: files.collect::<Result<_>>()?,
        tests: change.added_lines.into_keys().filter(|name| in_cwd(name) && !is_e2e(name)).collect(),
        moved: moved_lines(&copy.git, &base, &copy.commit)?,
    })
}

fn given_lines(copy: &Copy, git: &Git, cwd: &Path, targets: &[String]) -> Result<Found> {
    let mut found = Found::default();
    let mut labels = Vec::new();
    for target in targets.iter().filter_map(|target| TARGET.captures(target)) {
        let (given, ranges) = (&target[1], &target[2]);
        let within = relative(&git.root, &cwd.join(given));
        let name = path_text(&within);
        if is_outside(&within) || !copy.has_file(&name)? {
            return Err(Error::exit(format!("cannot try {given}: Git ignores it, or it is not a regular file of this repository")));
        }
        let text = copy.read(&name)?;
        let count = text.strip_suffix('\n').unwrap_or(&text).split('\n').count();
        let lines = found.files.entry(name.clone()).or_default();
        for range in ranges.split(',') {
            let number = |text: &str| text.parse().unwrap_or(usize::MAX);
            let (start, end) =
                range.split_once('-').map_or_else(|| (number(range), number(range)), |(start, end)| (number(start), number(end)));
            if start < 1 || end < start || end > count {
                return Err(Error::exit(format!("{name} has {count} line(s), not {range}")));
            }
            lines.extend(start..=end);
        }
        labels.push(format!("{name}:{ranges}"));
    }
    Ok(Found { label: labels.join(" "), ..found })
}

/// `word` of a command, with the full path of the checkout replaced by that of its copy.
fn in_copy(word: &str, root: &str, copy: &str) -> String {
    let mut parts = word.split(root);
    let first = parts.next().unwrap_or_default().to_owned();
    parts.fold(first, |before, after| {
        let goes_on = after.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
        before + if goes_on { root } else { copy } + after
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_the_checkout_in_a_word_of_a_command() {
        for (word, replaced) in
            [("/a/b", "/c"), ("--x=/a/b/d:/a/b", "--x=/c/d:/c"), ("/a/b-old/x", "/a/b-old/x"), ("/a/b.x /a/b", "/a/b.x /c"), ("x", "x")]
        {
            assert_eq!(in_copy(word, "/a/b", "/c"), replaced);
        }
    }

    #[test]
    fn reads_numbers() {
        assert_eq!([number("1.5"), number("1e1"), number("20")], [1.5, 10.0, 20.0]);
        assert!(["", "x", "inf", "1s"].iter().all(|text| number(text).is_nan()));
    }
}
