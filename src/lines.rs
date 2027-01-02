use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use indexmap::IndexMap;
use serde::Serialize;

use crate::asked::{Asked, HELP, LIST_HELP, Target};
use crate::attempts::{Attempts, Options, Scope, runs_vitest};
use crate::batch::batch_of;
use crate::change::{Base, Chosen as ChosenFiles, Range, added_lines, committed, in_checkout, moved_lines, read_change, sources};
use crate::checkout::Checkout;
use crate::child::Runner;
use crate::copy::{Copy, Listing};
use crate::describe::{Called, describe, list, notices, ranges, untried};
use crate::errors::{Error, Result, log, only_print, print};
use crate::files::{is_declaration, is_e2e};
use crate::functions::lines_around;
use crate::paths::{is_outside, relative, text as path_text};
use crate::syntax::{Lines, is_parsed, parses};
use crate::task::{cores, spread};
use crate::trials::{Trial, Tried, Verdict, Wanted, chosen, each_of, replacements_in, trials_in};
use crate::type_lines::type_lines;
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
pub fn run(given: &[String]) -> Result<i32> {
    let Some(asked) = Asked::read(given, true)? else { return only_print(HELP) };
    let here = Checkout::current()?;
    // Without a command, it calls `vitest`.
    if asked.given.is_empty() {
        require_vitest_by_name(&here.git.root, &here.cwd)?;
    }
    let listing = Listing::start(&here.git, asked.args.has("commit"));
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
pub fn print_list(given: &[String]) -> Result<i32> {
    let Some(asked) = Asked::read(given, false)? else { return only_print(LIST_HELP) };
    let here = Checkout::current()?;
    let commits = commits_of(&asked, &here)?;
    let runner = Runner::new()?;
    let copy = Copy::to_read(&here.git, commits.as_ref().map(|range| range.head.as_str()))?;
    // Pathspecs count from there.
    fs::create_dir_all(copy.dir.join(here.directory()))?;
    let chosen = choose(&asked, &copy, &here, commits.map(|range| range.base));
    copy.remove();
    let Chosen { found, trials, .. } = runner.unless_stopped(chosen)?;
    let listed: Vec<_> = trials.into_iter().filter(|trial| trial.runs() > 0).collect();
    let lines = || listed.iter().flat_map(|trial| untried(trial)).collect::<Vec<_>>();
    print(&if asked.args.has("json") { json(&found.label, &lines()) } else { list(&listed) });
    Ok(0)
}

/// The commits that the arguments name, if they name any, so that its files are tried.
fn commits_of(asked: &Asked, here: &Checkout) -> Result<Option<Range>> {
    asked.args.get("commit").map(|spec| committed(&here.git, Some(spec))).transpose()
}

/// What the arguments choose to try.
struct Chosen {
    found: Found,
    /// The ones that take a run, in all shards.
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
    let trials = if args.has("shard") { batch_of(&to_try, |trial| trial.runs(), asked.batch) } else { all };
    if !to_try.is_empty() && trials.is_empty() {
        return Err(Error::exit(format!("shard {} holds no line of {}", args.get("shard").unwrap_or_default(), found.label)));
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

/// The lines that the change adds, or those in what the arguments name.
fn lines_to_try(asked: &Asked, copy: &Copy, here: &Checkout, committed: Option<Base>) -> Result<Found> {
    let places = asked.targets.iter().map(|target| Place::of(target, copy, here)).collect::<Result<Vec<_>>>()?;
    let is_committed = committed.is_some();
    let found = match (committed, asked.args.get("since")) {
        (Some(base), _) => changed_lines(asked, copy, here, base, &places)?,
        (None, Some(since)) => changed_lines(asked, copy, here, in_checkout(&here.git, since)?, &places)?,
        (None, None) => lines_in(asked, copy, here, places)?,
    };
    if is_committed {
        here.log_uncommitted(found.files.keys().chain(&found.tests))?;
    }
    Ok(found)
}

/// The trials on the lines, or the ones among them that the arguments choose.
fn trials_for(asked: &Asked, copy: &Copy, here: &Checkout, found: &Found) -> Result<Vec<Arc<Trial>>> {
    let Asked { args, replacements, .. } = asked;
    let excluded = excluded_lines(asked, copy, here)?;
    let trials_of = |(file, wanted): &(&String, &Lines)| -> Result<(Vec<Arc<Trial>>, Option<String>)> {
        let bytes = copy.bytes(file)?;
        if bytes.contains(&0) {
            return Ok((Vec::new(), None));
        }
        let Ok(text) = String::from_utf8(bytes) else {
            return Ok((Vec::new(), Some(format!("not tried, not UTF-8: {file}"))));
        };
        let none = Lines::new();
        let excluded = excluded.get(*file).unwrap_or(&none);
        let around = if args.has("around") { &(&lines_around(file, &text, wanted) - wanted) - excluded } else { Lines::new() };
        let lines = *wanted - excluded;
        let with_variants = replacements.is_empty() && !args.has("whole-lines");
        let is_broken = with_variants && parses(file, &text) == Some(false);
        let broken = is_broken.then(|| format!("changes inside a line are not tried, the file does not parse: {file}"));
        let trials = if replacements.is_empty() {
            trials_in(file, &text, &Wanted { lines, around, moved: found.moved.get(*file), with_variants })
        } else {
            replacements_in(file, &text, &(&lines | &around), replacements)
        };
        Ok((trials, broken))
    };
    // Replacements log what they leave out, in the order of the files.
    let workers = if replacements.is_empty() { cores() } else { 1 };
    let mut trials = Vec::new();
    for of_file in spread(&found.files.iter().collect::<Vec<_>>(), workers, trials_of) {
        let (found, message) = of_file?;
        message.into_iter().for_each(log);
        trials.extend(found);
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
    let Asked { args, replacements, .. } = asked;
    let is_tried = |one: &Tried| one.outcome.verdict != Verdict::Skipped;
    let lines: Vec<Tried> = trials
        .iter()
        .flat_map(|trial| [trial.tried()].into_iter().chain(trial.variants.iter().map(|variant| variant.tried()).filter(is_tried)))
        .collect();
    if !lines.iter().any(is_tried) {
        if !replacements.is_empty() {
            return Err(Error::exit(format!("nothing to change in {label}")));
        }
        if !asked.is_of_change() {
            let types = if asked.has_whole() { " only a type," } else { "" };
            return Err(Error::exit(format!(
                "no line to try in {label}: each is blank, a comment,{types} or one the code does not parse or build without"
            )));
        }
    }
    let called = Called {
        whole: if asked.is_of_change() && !args.has("around") { "added line(s) tried" } else { "line(s) tried" },
        changed: if replacements.is_empty() { "change(s) inside a line" } else { "change(s) tried" },
        by_file: !asked.is_of_change() && asked.has_whole(),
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

/// Part of the copy, by what it is relative to the root.
enum Place {
    /// It is empty for the root.
    Directory(String),
    File(String),
    Lines(String, Lines),
}

impl Place {
    fn of(Target { path, ranges }: &Target, copy: &Copy, here: &Checkout) -> Result<Self> {
        let ignored = || Error::exit(format!("cannot try {path}: Git ignores it, or it is not a regular file of this repository"));
        if let Some(name) = file_named(copy, here, path)? {
            let Some(ranges) = ranges else { return Ok(Self::File(name)) };
            let lines = lines_within(&name, &copy.read(&name)?, ranges)?;
            return Ok(Self::Lines(name, lines));
        }
        if ranges.is_some() {
            return Err(ignored());
        }
        for from in [&here.cwd, &here.git.root] {
            let within = relative(&here.git.root, &resolved(&from.join(path)));
            let name = path_text(&within);
            if !is_outside(&within) && (name.is_empty() || !copy.files_in(&name)?.is_empty()) {
                return Ok(Self::Directory(name));
            }
        }
        let is_there = |file: &str| [&here.cwd, &here.git.root].iter().any(|from| from.join(file).exists());
        if is_there(path) {
            return Err(ignored());
        }
        if let Some((file, _)) = path.rsplit_once(':').filter(|(file, _)| is_there(file)) {
            return Err(Error::exit(format!("expected <path>:<lines>, such as {file}:3 or {file}:3,10-20, got {path}")));
        }
        let is_commit = here.git.attempt(&["rev-parse", "--verify", "-q", &format!("{path}^{{commit}}")]).is_some();
        let hint = if is_commit { "; a commit goes after --commit, or after --since for what changed since then" } else { "" };
        Err(Error::exit(format!("there is no {path} here{hint}")))
    }

    /// The lines that it has of a file.
    fn lines_of(&self, file: &str, lines: &Lines) -> Lines {
        match self {
            Self::Directory(name) if name.is_empty() || file.strip_prefix(name.as_str()).is_some_and(|rest| rest.starts_with('/')) => {
                lines.clone()
            }
            Self::File(name) if name == file => lines.clone(),
            Self::Lines(name, own) if name == file => lines & own,
            _ => Lines::new(),
        }
    }

    /// How a label names it.
    fn name(&self) -> String {
        match self {
            Self::Directory(name) if name.is_empty() => ".".to_owned(),
            Self::Directory(name) | Self::File(name) => name.clone(),
            Self::Lines(name, lines) => format!("{name}:{}", ranges(lines.iter().copied().collect())),
        }
    }
}

/// The lines the change up to the copy's commit adds to source files in the current directory, and in
/// the places if there are any.
fn changed_lines(asked: &Asked, copy: &Copy, here: &Checkout, Base { label, base }: Base, places: &[Place]) -> Result<Found> {
    // A file that is named is one to try, whatever it looks like.
    let named = places.iter().filter_map(|place| match place {
        Place::File(name) | Place::Lines(name, _) => Some(format!(":(top,literal){name}")),
        Place::Directory(_) => None,
    });
    let source: Vec<String> = asked.args.all("source").into_iter().chain(named).collect();
    let chosen = ChosenFiles { directory: &here.directory(), source: &source, exclude: &asked.excluded_files() };
    let change = read_change(&copy.git, &base, &copy.commit, &chosen)?;
    let is_in = |name: &String| here.is_here(name) || !places.is_empty();
    let (sources, outside): (Vec<String>, Vec<String>) = change.reverted.into_iter().partition(is_in);
    if !outside.is_empty() {
        log(format!("not tried, outside the current directory: {}", outside.join(", ")));
    }
    let all = Lines::from([1]);
    let is_asked = |name: &String| is_in(name) && (places.is_empty() || places.iter().any(|place| !place.lines_of(name, &all).is_empty()));
    let helpers: Vec<String> = change.helpers.into_iter().filter(is_asked).collect();
    if !helpers.is_empty() {
        log(format!("not tried, taken for test helpers: {}; --source <pathspec> tries them", helpers.join(", ")));
    }
    let (e2e, tests): (Vec<String>, Vec<String>) =
        change.added_lines.into_keys().filter(|name| here.is_here(name)).partition(|name| is_e2e(name));
    let others = change.kept.into_iter().filter(|name| here.is_here(name) && is_parsed(name)).chain(e2e).collect();
    let mut files = IndexMap::new();
    for name in copy.files_among(&sources)? {
        let added = added_lines(&copy.git, &base, &copy.commit, &name)?;
        let lines = if places.is_empty() { added } else { places.iter().flat_map(|place| place.lines_of(&name, &added)).collect() };
        if places.is_empty() || !lines.is_empty() {
            files.insert(name, lines);
        }
    }
    Ok(Found { label, files, tests, others, moved: moved_lines(&copy.git, &base, &copy.commit)? })
}

/// The lines in the places, or else in the current directory: of its source files, which a parser has to
/// read when no command is given, and apart from types, unless they are lines that are named.
fn lines_in(asked: &Asked, copy: &Copy, here: &Checkout, places: Vec<Place>) -> Result<Found> {
    let places = if places.is_empty() { vec![Place::Directory(path_text(&here.directory()))] } else { places };
    let label = places.iter().map(Place::name).collect::<Vec<_>>().join(" ");
    let chosen = ChosenFiles { directory: &here.directory(), source: &asked.args.all("source"), exclude: &asked.excluded_files() };
    let mut whole = Vec::new();
    let mut files: IndexMap<String, Lines> = IndexMap::new();
    for place in places {
        let found = match place {
            Place::Lines(name, lines) => {
                files.entry(name).or_default().extend(lines);
                continue;
            }
            Place::File(name) => vec![name],
            Place::Directory(name) => {
                let is_wanted = |name: &String| !asked.given.is_empty() || (is_parsed(name) && !is_declaration(name));
                sources(&copy.git, &copy.commit, copy.files_in(&name)?.into_iter().filter(is_wanted).collect(), &chosen)?
            }
        };
        for name in &found {
            files.entry(name.clone()).or_default();
        }
        whole.extend(found);
    }
    if files.is_empty() {
        let what = if asked.given.is_empty() { "JavaScript or TypeScript source file" } else { "source file" };
        return Err(Error::exit(format!("there is no {what} to try in {label}")));
    }
    let mut types = Vec::new();
    for name in copy.files_among(&whole)? {
        let text = copy.read(&name)?;
        let of_types = type_lines(&name, &text);
        let others = (1..=lines_of(&text)).filter(|line| !of_types.contains(line));
        files.entry(name).or_default().extend(others);
        types.extend(Some(of_types.len()).filter(|count| *count > 0));
    }
    if !types.is_empty() {
        let (count, of) = (types.iter().sum::<usize>(), types.len());
        log(format!("not tried, as they hold only types: {count} line(s) of {of} file(s); --since tries those of a change"));
    }
    Ok(Found { label, files, ..Found::default() })
}

/// How many lines a text has.
fn lines_of(text: &str) -> usize {
    text.strip_suffix('\n').unwrap_or(text).split('\n').count()
}

/// The lines that ranges name in the text of a file.
fn lines_within(name: &str, text: &str, ranges: &str) -> Result<Lines> {
    let count = lines_of(text);
    let mut lines = Lines::new();
    for range in ranges.split(',') {
        let number = |text: &str| text.parse().unwrap_or(usize::MAX);
        let (start, end) =
            range.split_once('-').map_or_else(|| (number(range), number(range)), |(start, end)| (number(start), number(end)));
        if start < 1 || end < start || end > count {
            return Err(Error::exit(format!("{name} has {count} line(s), not {range}")));
        }
        lines.extend(start..=end);
    }
    Ok(lines)
}

/// The lines to leave out, by file.
fn excluded_lines(asked: &Asked, copy: &Copy, here: &Checkout) -> Result<HashMap<String, Lines>> {
    let mut found: HashMap<String, Lines> = HashMap::new();
    for target in asked.exclude.iter().filter(|target| target.ranges.is_some()) {
        if let Place::Lines(name, lines) = Place::of(target, copy, here)? {
            found.entry(name).or_default().extend(lines);
        }
    }
    Ok(found)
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
