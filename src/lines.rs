use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use indexmap::IndexMap;
use serde::Serialize;

use crate::asked::{Asked, HELP, Target};
use crate::attempts::{Attempts, Options, Scope, runs_vitest};
use crate::batch::batch_of;
use crate::change::{Base, Range, added_lines, committed, in_checkout, moved_lines, read_change};
use crate::checkout::Checkout;
use crate::child::Runner;
use crate::copy::{Copy, Listing};
use crate::describe::{Called, describe, list, notices, untried};
use crate::errors::{Error, Result, log, print};
use crate::files::is_e2e;
use crate::functions::lines_around;
use crate::paths::{is_outside, relative, text as path_text};
use crate::syntax::{Lines, is_parsed, parses};
use crate::trials::{Trial, Tried, Verdict, Wanted, chosen, each_of, replacements_in, trials_in};
use crate::vitest::require_vitest_by_name;

/// The lines to try by file, and the tests to run when no command is given.
#[derive(Default)]
struct Found {
    label: String,
    files: IndexMap<String, Lines>,
    tests: Vec<String>,
    /// The other changed files, such as type tests and helpers of tests, which a type check can need.
    others: Vec<String>,
    moved: HashMap<String, Lines>,
}

/// Try the lines, or the changes to them, that the arguments ask for.
pub fn judge_lines(given: &[String]) -> Result<i32> {
    let Some(asked) = Asked::read(given)? else {
        print(&format!("{HELP}\n"));
        return Ok(0);
    };
    let here = Checkout::current()?;
    if asked.args.has("list") {
        return print_list(&asked, &here);
    }
    // Without a command, it calls `vitest`.
    if asked.given.is_empty() {
        require_vitest_by_name(&here.git.root, &here.cwd)?;
    }
    let listing = Listing::start(&here.git, asked.commits.is_some());
    let commits = commits_of(&asked, &here)?;

    let runner = Arc::new(Runner::new()?);
    let copy = Copy::several(listing, commits.as_ref().map(|range| range.head.as_str()), 1)?.swap_remove(0);
    let options = Options {
        timeout: asked.timeout,
        budget: asked.budget,
        jobs: asked.jobs,
        is_vitest: runs_vitest(&asked.given),
        keep: !asked.args.has("fresh"),
        every_failure: asked.args.has("only"),
        far: asked.args.has("far"),
    };
    let attempts = Attempts::new(Arc::clone(&runner), copy, here.directory(), options);
    let status = judge(&asked, &attempts, &here, commits.map(|range| range.base));
    attempts.close();
    runner.unless_stopped(status)
}

/// Print what there is to try, which takes no run and only the files that it is in.
fn print_list(asked: &Asked, here: &Checkout) -> Result<i32> {
    let commits = commits_of(asked, here)?;
    let runner = Runner::new()?;
    let copy = Copy::to_read(&here.git, commits.as_ref().map(|range| range.head.as_str()))?;
    let chosen = choose(asked, &copy, here, commits.map(|range| range.base));
    copy.remove();
    let Chosen { found, trials, .. } = runner.unless_stopped(chosen)?;
    let listed: Vec<_> = trials.into_iter().filter(|trial| trial.runs() > 0).collect();
    let lines = || listed.iter().flat_map(|trial| untried(trial)).collect::<Vec<_>>();
    print(&if asked.args.has("json") { json(&found.label, &lines()) } else { list(&listed) });
    Ok(0)
}

/// The commits that the arguments name, if they name any. A word that is no commit but starts with the
/// name of a file was meant to be lines of it.
fn commits_of(asked: &Asked, here: &Checkout) -> Result<Option<Range>> {
    let Some(spec) = asked.commits.as_deref() else { return Ok(None) };
    let file = spec.rsplit_once(':').map_or(spec, |(file, _)| file);
    let is_commit = || here.git.attempt(&["rev-parse", "--verify", "-q", &format!("{spec}^{{commit}}")]).is_some();
    let is_lines = || [&here.cwd, &here.git.root].iter().any(|from| from.join(file).is_file()) && !is_commit();
    let expected = || Error::exit(format!("expected <file>:<lines>, such as {file}:3 or {file}:3,10-20, got {spec}"));
    committed(&here.git, Some(spec)).map(Some).map_err(|error| if is_lines() { expected() } else { error })
}

/// What the arguments choose to try.
struct Chosen {
    found: Found,
    /// The ones that take a run, in all batches.
    to_try: Vec<Arc<Trial>>,
    trials: Vec<Arc<Trial>>,
}

/// `committed` is what the change starts from, unless the files in the checkout are to be tried.
fn choose(asked: &Asked, copy: &Copy, here: &Checkout, committed: Option<Base>) -> Result<Chosen> {
    let args = &asked.args;
    log(format!("tree {}", copy.git.run(&["rev-parse", &format!("{}^{{tree}}", copy.commit)])?.trim()));
    let found = lines_to_try(asked, copy, here, committed)?;
    let all = trials_for(asked, copy, here, &found)?;
    let to_try: Vec<Arc<Trial>> = all.iter().filter(|trial| trial.runs() > 0).cloned().collect();
    let trials = if args.has("batch") { batch_of(&to_try, |trial| trial.runs(), asked.batch) } else { all };
    if !to_try.is_empty() && trials.is_empty() {
        return Err(Error::exit(format!("batch {} holds no line of {}", args.get("batch").unwrap_or_default(), found.label)));
    }
    Ok(Chosen { found, to_try, trials })
}

fn judge(asked: &Asked, attempts: &Attempts, here: &Checkout, committed: Option<Base>) -> Result<i32> {
    let command = asked.command(&here.names());
    attempts.prepare(command.as_ref());
    let copy = Arc::clone(&attempts.first()?.copy);
    let Chosen { found, to_try, trials } = choose(asked, &copy, here, committed)?;
    if !to_try.is_empty() {
        let changed: Vec<String> = found.files.keys().chain(&found.tests).chain(&found.others).cloned().collect();
        let scope = Scope { changed: &changed, to_try: &to_try, batch: asked.batch };
        match &command {
            Some(command) => attempts.with_command(command, &trials, &scope)?,
            None => attempts.with_tests(&found.tests, &trials, &scope)?,
        }
    }
    report(asked, &found.label, &trials)
}

/// The lines that the arguments name, or that the change adds.
fn lines_to_try(asked: &Asked, copy: &Copy, here: &Checkout, committed: Option<Base>) -> Result<Found> {
    let is_committed = committed.is_some();
    let found = if asked.targets.is_empty() {
        let base = committed.map_or_else(|| in_checkout(&here.git, asked.args.get("since")), Ok)?;
        changed_lines(asked, copy, here, base)?
    } else {
        given_lines(copy, here, &asked.targets)?
    };
    if is_committed {
        here.log_uncommitted(found.files.keys().chain(&found.tests))?;
    }
    Ok(found)
}

/// The trials on the lines, or the ones among them that the arguments choose.
fn trials_for(asked: &Asked, copy: &Copy, here: &Checkout, found: &Found) -> Result<Vec<Arc<Trial>>> {
    let Asked { args, replacements, .. } = asked;
    let skip = given_lines(copy, here, &asked.skip)?.files;
    let mut trials = Vec::new();
    for (file, wanted) in &found.files {
        let bytes = copy.bytes(file)?;
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            log(format!("not tried, not UTF-8: {file}"));
            continue;
        };
        let none = Lines::new();
        let skip = skip.get(file).unwrap_or(&none);
        let around = if args.has("around") { &(&lines_around(file, &text, wanted) - wanted) - skip } else { Lines::new() };
        let lines = wanted - skip;
        let with_variants = replacements.is_empty() && !args.has("whole-lines");
        if with_variants && parses(file, &text) == Some(false) {
            log(format!("changes inside a line are not tried, the file does not parse: {file}"));
        }
        trials.extend(if replacements.is_empty() {
            trials_in(file, &text, &Wanted { lines, around, moved: found.moved.get(file), with_variants })
        } else {
            replacements_in(file, &text, &(&lines | &around), replacements)
        });
    }
    let trials = match &asked.again {
        Some((file, ids)) => still_there(&trials, ids, file, &found.label)?,
        None if args.has("only") => chosen(&trials, &args.all("only"), &found.label)?,
        None => trials,
    };
    for replacement in replacements.iter().filter(|one| !trials.iter().any(|trial| trial.given.as_ref() == Some(&one.given))) {
        log(format!("nothing to change for {}", replacement.given));
    }
    Ok(trials)
}

/// Print what came of the trials, and give the exit status.
fn report(asked: &Asked, label: &str, trials: &[Arc<Trial>]) -> Result<i32> {
    let Asked { args, replacements, targets, .. } = asked;
    let is_tried = |one: &Tried| one.outcome.verdict != Verdict::Skipped;
    let lines: Vec<Tried> = trials
        .iter()
        .flat_map(|trial| [trial.tried()].into_iter().chain(trial.variants.iter().map(|variant| variant.tried()).filter(is_tried)))
        .collect();
    if !lines.iter().any(is_tried) {
        if !replacements.is_empty() {
            return Err(Error::exit(format!("nothing to change in {label}")));
        }
        if !targets.is_empty() {
            return Err(Error::exit(format!(
                "no line to try in {label}: each is blank, a comment, or one the code does not parse or build without"
            )));
        }
    }
    let called = Called {
        whole: if targets.is_empty() && !args.has("around") { "added line(s) tried" } else { "line(s) tried" },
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

/// The trials that `ids` name, which an earlier run noticed.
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

/// The lines the change up to the copy's commit adds to source files in the current directory.
fn changed_lines(asked: &Asked, copy: &Copy, here: &Checkout, Base { label, base }: Base) -> Result<Found> {
    let change = read_change(&copy.git, &base, &copy.commit, &asked.args.all("source"), &asked.args.all("keep"))?;
    let (sources, outside): (Vec<String>, Vec<String>) = change.reverted.into_iter().partition(|name| here.is_here(name));
    if !outside.is_empty() {
        log(format!("not tried, outside the current directory: {}", outside.join(", ")));
    }
    let helpers: Vec<String> = change.helpers.into_iter().filter(|name| here.is_here(name)).collect();
    if !helpers.is_empty() {
        log(format!("not tried, taken for test helpers: {}; --source <pathspec> tries them", helpers.join(", ")));
    }
    let (e2e, tests): (Vec<String>, Vec<String>) =
        change.added_lines.into_keys().filter(|name| here.is_here(name)).partition(|name| is_e2e(name));
    let others = change.kept.into_iter().filter(|name| here.is_here(name) && is_parsed(name)).chain(e2e).collect();
    let files = copy.files_among(&sources)?.into_iter().map(|name| Ok((name.clone(), added_lines(&copy.git, &base, &copy.commit, &name)?)));
    Ok(Found { label, files: files.collect::<Result<_>>()?, tests, others, moved: moved_lines(&copy.git, &base, &copy.commit)? })
}

/// The lines that the targets name, in files of the copy.
fn given_lines(copy: &Copy, here: &Checkout, targets: &[Target]) -> Result<Found> {
    let mut found = Found::default();
    let mut labels = Vec::new();
    for Target { file, ranges } in targets {
        let Some(name) = file_named(copy, here, file)? else {
            return Err(Error::exit(format!("cannot try {file}: Git ignores it, or it is not a regular file of this repository")));
        };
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

/// The regular file of the copy that a name is of. It counts from the current directory, or else from
/// the root, which is how a result names a file.
fn file_named(copy: &Copy, here: &Checkout, file: &str) -> Result<Option<String>> {
    for from in [&here.cwd, &here.git.root] {
        let within = relative(&here.git.root, &resolved(&from.join(file)));
        let name = path_text(&within);
        if !is_outside(&within) && !name.is_empty() && copy.has_file(&name)? {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// The path with the links in its directory followed, where that is there. The file itself can be a
/// link, which is not to be taken for what it leads to.
fn resolved(path: &Path) -> PathBuf {
    match (path.parent().map(fs::canonicalize), path.file_name()) {
        (Some(Ok(directory)), Some(name)) => directory.join(name),
        _ => path.to_owned(),
    }
}
