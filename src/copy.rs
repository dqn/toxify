use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, Metadata};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::available_parallelism;

use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, utimensat};

use crate::errors::{Error, Result, log};
use crate::git::{Git, names};
use crate::paths::{is_outside, normalize, relative};
use crate::task::{Task, spread, walk};
use crate::text::pattern;

/// Four take half as long as one, and more do not help.
static WORKERS: LazyLock<usize> = LazyLock::new(|| available_parallelism().map_or(1, |cores| cores.get()).min(4));

pattern! {
    // Entries of node_modules that tools and package managers write to while they run.
    WRITTEN = r"^\.(vite|vitest|cache|experimental|pnpm|modules\.yaml|package-lock\.json|yarn-)";
    // What a script that pnpm writes to node_modules/.bin starts, from the directory of the script.
    STARTED = r#"\$basedir\w*"?/'?([^"'\n]+)"#;
}

/// An ignored directory with more than either is linked to: it can hold whole checkouts, or a cache.
const MOST_ENTRIES: usize = 2000;
const MOST_BYTES: u64 = 200_000_000;

/// Whether it is Git's own, or installed, where tools write what they keep between runs.
fn is_left_alone(name: &str) -> bool {
    matches!(name.rsplit('/').next(), Some(".git" | "node_modules"))
}

fn is_modules(name: &str) -> bool {
    name.rsplit('/').next() == Some("node_modules")
}

type Times = HashMap<String, Timespec>;

/// What Git ignores, with what to copy, parents first, unless it is to be linked to.
struct Ignored {
    name: String,
    entries: Option<Vec<(String, Metadata)>>,
}

/// What tells whether a file or a directory has changed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Directory,
    Other { inode: u64, size: u64, changed: (i64, i64) },
    Gone,
}

impl State {
    fn of(stat: &Metadata) -> Self {
        if stat.is_dir() {
            Self::Directory
        } else {
            Self::Other { inode: stat.ino(), size: stat.size(), changed: (stat.ctime(), stat.ctime_nsec()) }
        }
    }
}

/// What a new repository needs to know of the original.
struct Original {
    git: Git,
    format: String,
    objects: PathBuf,
    index: PathBuf,
}

impl Original {
    fn read(git: &Git) -> Result<Self> {
        let found = git.run(&["rev-parse", "--show-object-format", "--git-path", "objects", "--git-path", "index"])?;
        let mut lines = found.lines();
        let mut next = || lines.next().ok_or_else(|| Error::exit("git rev-parse tells too little"));
        let format = next()?.to_owned();
        Ok(Self { format, objects: git.root.join(next()?), index: git.root.join(next()?), git: git.clone() })
    }
}

/// What copies of the same files have in common.
struct Common {
    original: Original,
    /// What Git ignores in the original, and the scripts of pnpm there that were read so far.
    ignored: Task<Arc<Vec<Ignored>>>,
    scripts: Mutex<HashMap<PathBuf, Option<Arc<str>>>>,
    /// When the files that are the same in the original were written there.
    times: Task<Arc<Times>>,
}

#[derive(Clone)]
struct Written {
    text: String,
    keep_time: bool,
}

#[derive(Default)]
struct Files {
    /// The files and directories since `record`.
    recorded: Option<HashMap<String, State>>,
    written: HashMap<String, Written>,
}

/// A temporary checkout of one commit, or of the original's files as they are, in a repository of its
/// own that borrows the original's objects. It has what Git ignores in the original too, such as build
/// output, and files keep their times, so that they are not newer than what was built from them.
pub struct Copy {
    pub dir: PathBuf,
    pub git: Git,
    /// The ID of the commit it has, which only its own repository knows for the original's files.
    pub commit: String,
    common: Arc<Common>,
    files: Mutex<Files>,
}

impl Copy {
    /// Copies of the same files, made at the same time. `commit` is None for the original's files as
    /// they are.
    pub fn several(original: &Git, commit: Option<&str>, count: usize) -> Result<Vec<Task<Arc<Self>>>> {
        let first = Arc::new(Self::new(original, commit)?);
        let others: Vec<_> = (1..count)
            .map(|_| {
                let first = Arc::clone(&first);
                Task::spawn(move || first.another())
            })
            .collect();
        let filled = Task::spawn(move || first.fill());
        Ok([filled].into_iter().chain(others).collect())
    }

    pub fn create(original: &Git, commit: Option<&str>) -> Result<Arc<Self>> {
        Arc::new(Self::new(original, commit)?).fill()
    }

    /// Another copy of the same files.
    pub fn another(&self) -> Result<Arc<Self>> {
        let (dir, git) = new_repository(&self.common.original, Some(&self.dir))?;
        Arc::new(Self { dir, git, commit: self.commit.clone(), common: Arc::clone(&self.common), files: Mutex::default() }).fill()
    }

    fn new(original: &Git, commit: Option<&str>) -> Result<Self> {
        let known = Original::read(original)?;
        let listing = original.clone();
        let ignored = Task::spawn(move || list_ignored(&listing).map(Arc::new));
        let (dir, git) = new_repository(&known, None)?;
        let own = commit.map_or_else(|| commit_original(&known, &git), |commit| Ok(commit.to_owned())).inspect_err(|_| remove(&dir))?;
        let (reading, copy, of, is_as_it_is) = (original.clone(), git.clone(), own.clone(), commit.is_none());
        let times = Task::spawn(move || read_times(&reading, &copy, &of, is_as_it_is).map(Arc::new));
        let common = Common { original: known, ignored, scripts: Mutex::default(), times };
        Ok(Self { dir, git, commit: own, common: Arc::new(common), files: Mutex::default() })
    }

    fn fill(self: Arc<Self>) -> Result<Arc<Self>> {
        let filled = (|| {
            self.git.run(&["checkout", "-q", "--detach", &self.commit])?;
            let times = self.common.times.wait()?;
            let set = spread(&times.iter().collect::<Vec<_>>(), *WORKERS, || (), |(), (name, time)| set_time(&self.dir.join(name), **time));
            set.into_iter().collect::<io::Result<()>>()?;
            self.add_ignored(&self.common.ignored.wait()?.iter().collect::<Vec<_>>())
        })();
        filled.inspect_err(|_| self.remove())?;
        Ok(self)
    }

    pub fn remove(&self) {
        remove(&self.dir);
    }

    /// Make `files` what they are in `commit`, deleting the ones it does not have.
    pub fn set_files(&self, commit: &str, files: &[String]) -> Result<()> {
        let present = self.check_out(commit, files)?;
        for name in files.iter().filter(|name| !present.contains(name)) {
            delete(&self.dir.join(name))?;
        }
        Ok(())
    }

    /// Returns those that the commit has.
    fn check_out<'n>(&self, commit: &str, files: &'n [String]) -> Result<HashSet<&'n String>> {
        if files.is_empty() {
            return Ok(HashSet::new());
        }
        let in_commit: HashSet<String> =
            self.git.names(&["ls-tree", "-r", "-z", "--name-only", "--full-tree", commit])?.into_iter().collect();
        let present: HashSet<&String> = files.iter().filter(|name| in_commit.contains(*name)).collect();
        if !present.is_empty() {
            let names = present.iter().map(|name| name.as_str()).collect::<Vec<_>>().join("\0");
            let args = ["--literal-pathspecs", "checkout", "-q", commit, "--pathspec-from-file=-", "--pathspec-file-nul"];
            self.git.run_on(&args, Some(&names))?;
        }
        for name in &present {
            self.keep_time(name)?;
        }
        Ok(present)
    }

    /// Remember the files as they are now, for `restore`.
    pub fn record(&self) -> Result<()> {
        self.files.lock().unwrap().recorded = Some(self.scan()?);
        Ok(())
    }

    /// Undo what others than this did to the files since `record`, which has to be before
    /// `set_files`. Returns the names of the files and directories.
    pub fn restore(&self) -> Result<Vec<String>> {
        let mut files = self.files.lock().unwrap();
        let Files { recorded: Some(recorded), written } = &mut *files else { return Ok(Vec::new()) };
        let found = self.scan()?;
        // In this order, a directory comes before what is in it.
        let changed: BTreeSet<&String> =
            recorded.keys().chain(found.keys()).filter(|name| recorded.get(*name) != found.get(*name)).collect();
        if changed.is_empty() {
            return Ok(Vec::new());
        }
        let changed: Vec<String> = changed.into_iter().cloned().collect();
        for name in &changed {
            delete(&self.dir.join(name))?;
        }
        let lost: Vec<String> = changed.iter().filter(|name| recorded.contains_key(*name)).cloned().collect();
        let (directories, others): (Vec<String>, Vec<String>) = lost.iter().cloned().partition(|name| recorded[name] == State::Directory);
        for name in directories.iter().filter(|name| !is_left_alone(name)) {
            fs::create_dir(self.dir.join(name))?;
        }
        let is_lost: HashSet<&String> = lost.iter().collect();
        for one in self.common.ignored.wait()?.iter() {
            if let Some(entries) = &one.entries {
                self.add_entries(&entries.iter().filter(|(name, _)| is_lost.contains(name)).collect::<Vec<_>>())?;
            } else if is_lost.contains(&one.name) {
                self.add_ignored(&[one])?;
            }
        }
        self.check_out(&self.commit, &others)?;
        for name in lost {
            if let Some(Written { text, keep_time }) = written.get(&name) {
                self.put(&name, text, *keep_time)?;
            }
            let state = self.state_of(&name);
            recorded.insert(name, state);
        }
        Ok(changed)
    }

    fn scan(&self) -> io::Result<HashMap<String, State>> {
        let found = walk([String::new()], *WORKERS, |directory, found| {
            let mut directories = Vec::new();
            for entry in fs::read_dir(self.dir.join(&directory))? {
                let entry = entry?;
                let own = entry.file_name();
                let own = own.to_string_lossy();
                let name = if directory.is_empty() { own.into_owned() } else { format!("{directory}/{own}") };
                let state = if entry.file_type()?.is_dir() {
                    State::Directory
                } else {
                    entry.metadata().map_or(State::Gone, |stat| State::of(&stat))
                };
                if state == State::Directory && !is_left_alone(&name) {
                    directories.push(name.clone());
                }
                found.push((name, state));
            }
            Ok(directories)
        })?;
        Ok(found.into_iter().collect())
    }

    fn state_of(&self, name: &str) -> State {
        fs::symlink_metadata(self.dir.join(name)).map_or(State::Gone, |stat| State::of(&stat))
    }

    /// Whether the commit has a regular file of this name. Writing to a link would change its target.
    pub fn has_file(&self, name: &str) -> Result<bool> {
        Ok(!self.files_among(&[name.to_owned()])?.is_empty())
    }

    /// The names that are ones of regular files in the commit.
    pub fn files_among(&self, names: &[String]) -> Result<Vec<String>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let args = ["--literal-pathspecs", "ls-files", "-s", "-z", "--"].into_iter().chain(names.iter().map(String::as_str));
        let entries = self.git.names(&args.collect::<Vec<_>>())?;
        let files: HashSet<&str> = entries.iter().filter_map(|entry| regular_file(entry)).collect();
        Ok(names.iter().filter(|name| files.contains(name.as_str())).cloned().collect())
    }

    pub fn read(&self, name: &str) -> Result<String> {
        let bytes = fs::read(self.dir.join(name)).map_err(|error| Error::exit(format!("cannot read {name}: {error}")))?;
        Ok(String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
    }

    /// With `keep_time`, a tool that only builds what is newer than its output does not see the change.
    pub fn write(&self, name: &str, text: &str, keep_time: bool) -> Result<()> {
        let mut files = self.files.lock().unwrap();
        self.put(name, text, keep_time)?;
        files.written.insert(name.to_owned(), Written { text: text.to_owned(), keep_time });
        if let Some(recorded) = &mut files.recorded {
            recorded.insert(name.to_owned(), self.state_of(name));
        }
        Ok(())
    }

    fn put(&self, name: &str, text: &str, keep_time: bool) -> Result<()> {
        fs::write(self.dir.join(name), text)?;
        if keep_time { self.keep_time(name) } else { Ok(()) }
    }

    fn keep_time(&self, name: &str) -> Result<()> {
        match self.common.times.wait()?.get(name) {
            Some(time) => Ok(set_time(&self.dir.join(name), *time)?),
            None => Ok(()),
        }
    }

    fn add_ignored(&self, ignored: &[&Ignored]) -> Result<()> {
        let is_missing = |name: &str| {
            let to = self.dir.join(name);
            !to.exists() && to.parent().is_some_and(Path::exists)
        };
        let missing: Vec<&&Ignored> = ignored.iter().filter(|one| is_missing(&one.name)).collect();
        self.add_entries(&missing.iter().filter_map(|one| one.entries.as_ref()).flatten().collect::<Vec<_>>())?;
        let mut modules = Vec::new();
        for one in missing.iter().filter(|one| one.entries.is_none()) {
            let (from, to) = (self.common.original.git.root.join(&one.name), self.dir.join(&one.name));
            if is_modules(&one.name) && fs::symlink_metadata(&from).is_ok_and(|stat| stat.is_dir()) {
                modules.push((from, to));
            } else {
                symlink(from, to)?;
            }
        }
        walk(modules, *WORKERS, |(from, to), _: &mut Vec<()>| self.link_modules(&from, &to))?;
        Ok(())
    }

    fn add_entries(&self, entries: &[&(String, Metadata)]) -> Result<()> {
        let (directories, others): (Vec<_>, Vec<_>) = entries.iter().copied().partition(|(_, stat)| stat.is_dir());
        for (name, _) in &directories {
            fs::create_dir_all(self.dir.join(name))?;
        }
        let results = spread(
            &others,
            *WORKERS,
            || (),
            |(), (name, stat)| {
                let (from, to) = (self.common.original.git.root.join(name), self.dir.join(name));
                if stat.is_symlink() {
                    return self.link(&from, &to);
                }
                if stat.is_file() && fs::copy(&from, &to).and_then(|_| set_time(&to, time_of(stat))).is_err() {
                    // It can be gone by now, or not be readable.
                    delete(&to)?;
                    return self.link(&from, &to);
                }
                Ok(())
            },
        );
        results.into_iter().collect::<io::Result<()>>()?;
        for (name, stat) in &directories {
            set_time(&self.dir.join(name), time_of(stat))?;
        }
        Ok(())
    }

    /// Link to what `source` is, or to the copy's own when it is in the workspace.
    fn link(&self, source: &Path, target: &Path) -> io::Result<()> {
        // One that leads nowhere is left out.
        let Ok(real) = fs::canonicalize(source) else { return Ok(()) };
        symlink(self.in_workspace(&real).as_deref().unwrap_or(source), target)
    }

    /// Link to each package, or to the copy's own when it is a package of the workspace. Returns the
    /// directories of more packages, and where they belong.
    fn link_modules(&self, from: &Path, to: &Path) -> io::Result<Vec<(PathBuf, PathBuf)>> {
        fs::create_dir(to)?;
        let is_bin = from.ends_with(".bin");
        let mut more = Vec::new();
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let own = entry.file_name();
            let own = own.to_string_lossy();
            if WRITTEN.is_match(&own) {
                continue;
            }
            let (source, target) = (entry.path(), to.join(entry.file_name()));
            let kind = entry.file_type()?;
            if kind.is_dir() && (own.starts_with('@') || own == ".bin") {
                more.push((source, target));
            } else if is_bin
                && kind.is_file()
                && let Some(script) = self.script(&source)
            {
                fs::OpenOptions::new().write(true).create_new(true).mode(0o755).open(target)?.write_all(script.as_bytes())?;
            } else {
                self.link(&source, &target)?;
            }
        }
        Ok(more)
    }

    /// Have a script of pnpm start the copy's own package when it is one of the workspace, and
    /// otherwise what it starts in the original: the copy has no node_modules/.pnpm. None for any
    /// other file.
    fn script(&self, source: &Path) -> Option<Arc<str>> {
        if let Some(known) = self.common.scripts.lock().unwrap().get(source) {
            return known.clone();
        }
        let script =
            fs::read(source).ok().filter(|bytes| bytes.starts_with(b"#!/bin/sh")).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        let own = script.and_then(|script| {
            let started = STARTED.captures_iter(&script).last()?[1].to_owned();
            let program = normalize(&source.parent()?.join(started));
            let is_ours = fs::canonicalize(program).is_ok_and(|program| self.in_workspace(&program).is_some());
            let original = source.to_string_lossy().replace('\'', r"'\''");
            Some(Arc::from(if is_ours { script } else { format!("#!/bin/sh\nexec '{original}' \"$@\"\n") }))
        });
        self.common.scripts.lock().unwrap().insert(source.to_owned(), own.clone());
        own
    }

    /// The copy's own file for one of the original, given by its real path.
    fn in_workspace(&self, real: &Path) -> Option<PathBuf> {
        let within = relative(&self.common.original.git.root, real);
        let is_installed = within.components().any(|part| part.as_os_str() == "node_modules");
        (!is_outside(&within) && !is_installed).then(|| self.dir.join(within))
    }
}

/// The name of an entry of `ls-tree` or `ls-files -s`, when it is of a regular file.
fn regular_file(entry: &str) -> Option<&str> {
    entry.starts_with("100").then(|| entry.split_once('\t').map(|(_, name)| name)).flatten()
}

fn time_of(stat: &Metadata) -> Timespec {
    Timespec { tv_sec: stat.mtime(), tv_nsec: stat.mtime_nsec() as _ }
}

fn set_time(path: &Path, time: Timespec) -> io::Result<()> {
    Ok(utimensat(CWD, path, &Timestamps { last_access: time, last_modification: time }, AtFlags::empty())?)
}

/// None for what is gone, such as when a process that a test left running deleted it.
fn unless_gone<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

/// Delete a file or a directory with all that is in it, if there is one.
fn delete(path: &Path) -> io::Result<()> {
    match unless_gone(fs::symlink_metadata(path))? {
        Some(stat) if stat.is_dir() => delete_directory(path),
        Some(_) => unless_gone(fs::remove_file(path)).map(drop),
        None => Ok(()),
    }
}

fn delete_directory(path: &Path) -> io::Result<()> {
    let mut directories = walk([(0, path.to_owned())], *WORKERS, |(depth, directory), found| {
        let mut directories = Vec::new();
        for entry in unless_gone(fs::read_dir(&directory))?.into_iter().flatten() {
            let entry = entry?;
            if unless_gone(entry.file_type())?.is_some_and(|kind| kind.is_dir()) {
                directories.push((depth + 1, entry.path()));
            } else {
                unless_gone(fs::remove_file(entry.path()))?;
            }
        }
        found.push((depth, directory));
        Ok(directories)
    })?;
    // They are empty once those in them are gone.
    directories.sort_unstable_by(|a, b| b.cmp(a));
    for same in directories.chunk_by(|(a, _), (b, _)| a == b) {
        spread(same, *WORKERS, || (), |(), (_, directory)| unless_gone(fs::remove_dir(directory)))
            .into_iter()
            .collect::<io::Result<Vec<_>>>()?;
    }
    Ok(())
}

/// Delete a copy. What a test left running can still write there, so it tries more than once.
fn remove(dir: &Path) {
    if let Some(error) = (0..4).map_while(|_| delete(dir).err()).nth(3) {
        log(format!("could not delete {}: {error}", dir.display()));
    }
}

/// A repository of its own that borrows the original's objects, and those of another copy.
fn new_repository(original: &Original, other: Option<&Path>) -> Result<(PathBuf, Git)> {
    let dir = tempfile::Builder::new().prefix("karaburi-").tempdir()?.keep();
    let dir = fs::canonicalize(dir)?;
    let git = Git::new(&dir);
    let set_up = || -> Result<()> {
        git.run(&["init", "-q", "--template=", &format!("--object-format={}", original.format)])?;
        let own = dir.join(".git");
        fs::create_dir_all(own.join("objects/info"))?;
        let borrowed = [Some(original.objects.clone()), other.map(|other| other.join(".git/objects"))];
        let alternates: String = borrowed.iter().flatten().map(|objects| format!("{}\n", objects.display())).collect();
        fs::write(own.join("objects/info/alternates"), alternates)?;
        let config = format!("[core]\n\thooksPath = /dev/null\n\tfsmonitor = false\n[checkout]\n\tworkers = {}\n", *WORKERS);
        Ok(fs::OpenOptions::new().append(true).open(own.join("config"))?.write_all(config.as_bytes())?)
    };
    set_up().inspect_err(|_| remove(&dir))?;
    Ok((dir, git))
}

/// Commit the original's files, other than ignored ones, to the copy's repository alone.
fn commit_original(original: &Original, copy: &Git) -> Result<String> {
    let own = copy.root.join(".git");
    let index = own.join("original-index");
    if original.index.exists() {
        fs::copy(&original.index, &index)?;
    }
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let env = vec![
        ("GIT_INDEX_FILE", text(&index)),
        ("GIT_OBJECT_DIRECTORY", text(&own.join("objects"))),
        // A split index would be written in part to the original's directory.
        ("GIT_CONFIG_COUNT", "1".to_owned()),
        ("GIT_CONFIG_KEY_0", "core.splitIndex".to_owned()),
        ("GIT_CONFIG_VALUE_0", "false".to_owned()),
    ];
    let git = Git::with_env(&original.git.root, env);
    git.run(&["add", "-A"])?;
    let tree = git.run(&["write-tree"])?;
    let head = git.run(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    let author = ["-c", "user.name=karaburi", "-c", "user.email=karaburi"];
    let commit = copy.run(&[&author[..], &["commit-tree", tree.trim(), "-p", head.trim(), "-m", "The files as they are"]].concat())?;
    Ok(commit.trim().to_owned())
}

/// `is_as_it_is` tells that the commit holds the original's files as they are.
fn read_times(original: &Git, copy: &Git, commit: &str, is_as_it_is: bool) -> Result<Times> {
    let differing = if is_as_it_is { Vec::new() } else { original.names(&["diff", "--no-renames", "--name-only", "-z", commit])? };
    let others: HashSet<&str> = differing.iter().map(String::as_str).collect();
    let entries = copy.run(&["ls-tree", "-r", "-z", "--full-tree", commit])?;
    let files = entries.split('\0').filter_map(regular_file).filter(|name| !others.contains(name));
    let times = files.filter_map(|name| {
        let stat = fs::symlink_metadata(original.root.join(name)).ok().filter(Metadata::is_file)?;
        Some((name.to_owned(), time_of(&stat)))
    });
    Ok(times.collect())
}

fn list_ignored(original: &Git) -> Result<Vec<Ignored>> {
    let listed = names(&original.run(&["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z"])?);
    let mut within: Option<&String> = None;
    let mut tops = Vec::new();
    for name in &listed {
        if within.is_some_and(|within| name.starts_with(within.as_str())) {
            continue;
        }
        if name.ends_with('/') {
            within = Some(name);
        }
        tops.push(name.strip_suffix('/').unwrap_or(name));
    }
    let ignored = spread(
        &tops,
        *WORKERS,
        || (),
        |(), name| Ignored { name: (*name).to_owned(), entries: if is_modules(name) { None } else { entries_of(&original.root, name) } },
    );
    let linked: Vec<&str> =
        ignored.iter().filter(|one| one.entries.is_none() && !is_modules(&one.name)).map(|one| one.name.as_str()).collect();
    if !linked.is_empty() {
        log(format!("linked to, not copied, so what a test writes there stays in the checkout: {}", linked.join(", ")));
    }
    Ok(ignored)
}

/// None when it is too large to copy, or cannot be read.
fn entries_of(root: &Path, top: &str) -> Option<Vec<(String, Metadata)>> {
    let mut entries: Vec<(String, Metadata)> = Vec::new();
    let mut names = vec![top.to_owned()];
    let mut bytes = 0;
    let mut at = 0;
    while let Some(name) = names.get(at).cloned() {
        at += 1;
        let stat = match fs::symlink_metadata(root.join(&name)) {
            Ok(stat) => stat,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        bytes += stat.size();
        if entries.len() == MOST_ENTRIES || bytes > MOST_BYTES {
            return None;
        }
        if stat.is_dir() {
            for child in fs::read_dir(root.join(&name)).ok()? {
                names.push(format!("{name}/{}", child.ok()?.file_name().to_string_lossy()));
            }
        }
        entries.push((name, stat));
    }
    Some(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletes_a_directory_while_something_else_deletes_from_it() {
        let parent = tempfile::tempdir().unwrap();
        for round in 0..10 {
            let dir = parent.path().join(round.to_string());
            let files: Vec<PathBuf> = (0..1000).map(|index| dir.join(format!("{}/{index}", index % 20))).collect();
            for file in &files {
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, "").unwrap();
            }
            std::thread::scope(|scope| {
                scope.spawn(|| files.iter().rev().for_each(|file| drop(fs::remove_file(file))));
                delete(&dir).unwrap();
            });
            assert!(!dir.exists(), "round {round}");
        }
    }
}
