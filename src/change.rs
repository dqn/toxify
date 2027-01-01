use std::collections::{HashMap, HashSet};
use std::path::Path;

use indexmap::{IndexMap, IndexSet};

use crate::errors::{Error, Result};
use crate::files::{FileKind, file_kind, mocks_dir};
use crate::git::Git;
use crate::syntax::Lines;
use crate::task::{cores, spread};
use crate::text::pattern;

/// The commit a change starts from, by its ID.
pub struct Base {
    pub label: String,
    pub base: String,
}

pub struct Range {
    pub base: Base,
    /// A commit ID.
    pub head: String,
}

pub struct Change {
    /// Files to revert, relative to the repository root.
    pub reverted: Vec<String>,
    /// Changed files left as they are, other than tests.
    pub kept: Vec<String>,
    /// Those of them that no option keeps, but that look like helpers of tests.
    pub helpers: Vec<String>,
    /// Line numbers each changed test file gains.
    pub added_lines: IndexMap<String, Lines>,
    /// The files that are not there without the change.
    pub created: HashSet<String>,
}

pattern! {
    RANGE = r"^(.*?)\.\.\.?(.*)$";
    HUNK = r"(?m)^@@ -\S+ \+(\d+)(?:,(\d+))? @@";
    COLOR = r"\x1b\[[\d;]*m";
}

fn default_base(git: &Git) -> Result<String> {
    let remote_head = git.attempt(&["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).map(|name| name.trim().to_owned());
    let candidates = remote_head.into_iter().chain(["origin/main", "origin/master", "main", "master"].map(str::to_owned));
    let mut found = candidates.filter(|name| git.attempt(&["rev-parse", "--verify", "-q", &format!("{name}^{{commit}}")]).is_some());
    found.next().ok_or_else(|| Error::exit("no default branch found; name a commit with --since or --commit"))
}

fn merge_base(git: &Git, a: &str, b: &str) -> Result<String> {
    let found = git.run(&["merge-base", a, b]);
    // Git says nothing when there is none.
    let is_commit = |name: &str| git.attempt(&["rev-parse", "--verify", "-q", &format!("{name}^{{commit}}")]).is_some();
    if found.is_err() && is_commit(a) && is_commit(b) {
        return Err(Error::exit(format!("{a} and {b} have no commit in common here; in a shallow clone, fetch more history")));
    }
    Ok(found?.trim().to_owned())
}

/// The base and the head.
fn endpoints(git: &Git, spec: &str) -> Result<(String, String)> {
    let or_head = |name: &str| if name.is_empty() { "HEAD".to_owned() } else { name.to_owned() };
    if let Some(range) = RANGE.captures(spec) {
        let head = git.run(&["rev-parse", "--verify", &format!("{}^{{commit}}", or_head(&range[2]))])?.trim().to_owned();
        return Ok((merge_base(git, &or_head(&range[1]), &or_head(&range[2]))?, head));
    }
    let found = git.run(&["rev-list", "--parents", "-n", "1", spec, "--"])?;
    let mut commits = found.trim().split(' ');
    match (commits.next(), commits.next()) {
        (Some(commit), Some(parent)) => Ok((parent.to_owned(), commit.to_owned())),
        _ => Err(Error::exit(format!("{spec} has no parent here; in a shallow clone, fetch more history"))),
    }
}

/// The commits a commit or a range names, or what HEAD adds to the default branch.
pub fn committed(git: &Git, spec: Option<&str>) -> Result<Range> {
    let label = match spec {
        Some(spec) => spec.to_owned(),
        None => format!("{}...HEAD", default_base(git)?),
    };
    let (base, head) = endpoints(git, &label)?;
    Ok(Range { base: Base { label, base }, head })
}

/// What the files in the checkout, committed or not, add to a commit. No commit holds them.
pub fn in_checkout(git: &Git, since: &str) -> Result<Base> {
    let base = merge_base(git, since, "HEAD")?;
    Ok(Base { label: format!("the checkout since {since}"), base })
}

pub fn added_lines(git: &Git, base: &str, head: &str, file: &str) -> Result<Lines> {
    let options = ["--literal-pathspecs", "diff", "-U0", "--inter-hunk-context=0", "--no-renames", "--no-ext-diff", "--no-color"];
    let diff = git.run(&[&options[..], &[base, head, "--", file]].concat())?;
    let number = |text: &str| text.parse::<usize>().unwrap_or(0);
    let hunks = HUNK.captures_iter(&diff).map(|hunk| (number(&hunk[1]), hunk.get(2).map_or(1, |count| number(count.as_str()))));
    Ok(hunks.flat_map(|(start, count)| start..start + count).collect())
}

/// The lines each file gains that the change only moves there, as `git diff --color-moved` tells.
pub fn moved_lines(git: &Git, base: &str, head: &str) -> Result<HashMap<String, Lines>> {
    let colors = ["-c", "color.diff.new=green", "-c", "color.diff.newMoved=blue", "-c", "core.quotePath=false"];
    let options = [
        "diff",
        "-U0",
        "--inter-hunk-context=0",
        "--no-renames",
        "--no-ext-diff",
        "--dst-prefix=b/",
        "--color=always",
        "--color-moved=blocks",
        "--color-moved-ws=allow-indentation-change",
    ];
    let diff = git.run(&[&colors[..], &options, &[base, head]].concat())?;
    let mut moved: HashMap<String, Lines> = HashMap::new();
    let mut file = String::new();
    let mut at = 0;
    let mut in_header = false;
    for raw in diff.split('\n') {
        let line = COLOR.replace_all(raw, "");
        if line.starts_with("diff --git ") {
            in_header = true;
        } else if let Some(hunk) = HUNK.captures(&line) {
            at = hunk[1].parse().unwrap_or(0);
            in_header = false;
        } else if let Some(name) = line.strip_prefix("+++ ").filter(|_| in_header) {
            file = name.get("b/".len()..).unwrap_or_default().to_owned();
            moved.insert(file.clone(), Lines::new());
        } else if !in_header && line.starts_with('+') {
            if raw.starts_with("\x1b[34m") {
                moved.entry(file.clone()).or_default().insert(at);
            }
            at += 1;
        }
    }
    Ok(moved)
}

/// What each of the files is. Mocks with tests of their own in the directory are what a package
/// offers, not helpers, so that directory does not count.
fn kinds(git: &Git, commit: &str, names: &[String]) -> Result<HashMap<String, FileKind>> {
    let dirs: IndexSet<&str> = names.iter().filter_map(|name| mocks_dir(name)).collect();
    let mut in_dirs = Vec::new();
    if !dirs.is_empty() {
        let options = ["ls-tree", "-r", "--full-tree", "--name-only", "-z", commit, "--"];
        in_dirs = git.names(&options.into_iter().chain(dirs).collect::<Vec<_>>())?;
    }
    let tested: HashSet<&str> =
        in_dirs.iter().filter(|name| file_kind(name) == FileKind::Test).filter_map(|name| mocks_dir(name)).collect();
    let kind = |name: &String| match mocks_dir(name).filter(|dir| tested.contains(dir)) {
        Some(dir) => {
            let parent = dir.trim_end_matches('/').rsplit_once('/').map(|(parent, _)| format!("{parent}/"));
            file_kind(&(parent.unwrap_or_default() + &name[dir.len()..]))
        }
        None => file_kind(name),
    };
    Ok(names.iter().map(|name| (name.clone(), kind(name))).collect())
}

/// Pathspecs for the files to take for source, and for those to leave out. They count from a directory,
/// which is relative to the root, or from the root where they match nothing from there.
pub struct Chosen<'a> {
    pub directory: &'a Path,
    pub source: &'a [String],
    pub exclude: &'a [String],
}

/// The files of a commit, or those that it has otherwise than `base`, that any of the pathspecs matches.
fn matching(git: &Git, directory: &Path, pathspecs: &[String], base: &str, head: &str) -> Result<HashSet<String>> {
    let here = git.within(directory);
    let mut found = HashSet::new();
    for pathspec in pathspecs {
        let names = |git: &Git| git.names(&["diff", "--no-renames", "--no-relative", "--name-only", "-z", base, head, "--", pathspec]);
        let from_here = if here.root.is_dir() { names(&here)? } else { Vec::new() };
        found.extend(if from_here.is_empty() { names(git)? } else { from_here });
    }
    Ok(found)
}

/// The files among `names`, all of a commit, that are source: the files to take for it, and no others.
pub fn sources(git: &Git, commit: &str, names: Vec<String>, chosen: &Chosen) -> Result<Vec<String>> {
    let (forced, excluded) = among_all(git, commit, chosen)?;
    let kinds = kinds(git, commit, &names)?;
    let is_source = |name: &String| !excluded.contains(name) && (forced.contains(name) || kinds[name] == FileKind::Source);
    Ok(names.into_iter().filter(is_source).collect())
}

/// The files of a commit that the pathspecs choose: for source, and to leave out.
pub fn among_all(git: &Git, commit: &str, Chosen { directory, source, exclude }: &Chosen) -> Result<(HashSet<String>, HashSet<String>)> {
    if source.is_empty() && exclude.is_empty() {
        return Ok(Default::default());
    }
    let nothing = git.run(&["hash-object", "-t", "tree", "/dev/null"])?;
    let matching = |pathspecs: &[String]| matching(git, directory, pathspecs, nothing.trim(), commit);
    Ok((matching(source)?, matching(exclude)?))
}

pub fn read_change(git: &Git, base: &str, head: &str, chosen: &Chosen) -> Result<Change> {
    let matching = |pathspecs: &[String]| matching(git, chosen.directory, pathspecs, base, head);
    // Each name comes after a letter that tells what happened to the file.
    let listed = git.names(&["diff", "--no-renames", "--name-status", "-z", base, head])?;
    let (letters, all): (Vec<&String>, Vec<String>) = listed.as_chunks().0.iter().map(|[letter, name]| (letter, name.clone())).unzip();
    let (forced, excluded) = (matching(chosen.source)?, matching(chosen.exclude)?);
    let kinds = kinds(git, head, &all)?;
    let is_reverted = |name: &String| {
        !excluded.contains(name) && kinds[name] != FileKind::Test && (forced.contains(name) || kinds[name] == FileKind::Source)
    };
    let among = |wanted: &dyn Fn(&String) -> bool| all.iter().filter(|name| wanted(name)).cloned().collect();

    let is_there = |(letter, name): &(&&String, &String)| letter.as_str() != "D" && kinds[*name] == FileKind::Test;
    let tests: Vec<&String> = letters.iter().zip(&all).filter(is_there).map(|(_, name)| name).collect();
    let added = spread(&tests, cores(), |name| Ok(((*name).clone(), added_lines(git, base, head, name)?)));
    Ok(Change {
        reverted: among(&is_reverted),
        kept: among(&|name| kinds[name] != FileKind::Test && !is_reverted(name)),
        helpers: among(&|name| kinds[name] == FileKind::Support && !excluded.contains(name) && !forced.contains(name)),
        added_lines: added.into_iter().collect::<Result<_>>()?,
        created: letters.iter().zip(&all).filter(|(letter, _)| letter.as_str() == "A").map(|(_, name)| name.clone()).collect(),
    })
}

/// The files among `names` that the checkout holds otherwise than HEAD.
pub fn uncommitted(git: &Git, names: &[&String]) -> Result<Vec<String>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let options = ["--literal-pathspecs", "diff", "--no-renames", "--name-only", "-z", "HEAD", "--"];
    git.names(&options.into_iter().chain(names.iter().map(|name| name.as_str())).collect::<Vec<_>>())
}
