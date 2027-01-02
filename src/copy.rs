use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, Metadata};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rustix::fs::Timespec;

use crate::directories::{new_directory, remove, temporary_of};
use crate::disk::{WORKERS, clone, delete, replace, set_time, time_of, unless_gone};
use crate::errors::{Error, Result, log};
use crate::files::{decides_code, is_aside};
use crate::git::{Git, names};
use crate::leftovers;
use crate::memory::Memory;
use crate::paths::{is_outside, normalize, relative, text as path_text};
use crate::store::{Store, digest};
use crate::task::{Task, at_once, spread, walk};
use crate::text::{group_by, pattern};

pattern! {
    // Entries of node_modules that tools and package managers write to while they run.
    WRITTEN = r"^\.(vite|vitest|cache|experimental|pnpm|modules\.yaml|package-lock\.json|yarn-)";
    // What a script that pnpm writes to node_modules/.bin starts, from the directory of the script.
    STARTED = r#"\$basedir\w*"?/'?([^"'\n]+)"#;
}

/// Has `git diff` leave the index of the original alone, which it would lock to note the times of files.
const NO_REFRESH: &str = "diff.autoRefreshIndex=false";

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

/// What a package manager writes to node_modules each time that it changes something there.
const INSTALLED: [&str; 3] = [".modules.yaml", ".package-lock.json", ".yarn-state.yml"];

impl Ignored {
    /// What tells whether it has changed since another run, as far as that is quick to tell.
    fn about(&self, root: &Path) -> Vec<String> {
        let of = |name: &str, stat: &Metadata| format!("{name} {} {} {}", stat.size(), stat.mtime(), stat.mtime_nsec());
        match &self.entries {
            Some(entries) => {
                let files = entries.iter().filter(|(name, stat)| !stat.is_dir() && !is_aside(name));
                files.map(|(name, stat)| of(name, stat)).collect()
            }
            None if is_aside(&format!("{}/", self.name)) => Vec::new(),
            None => {
                let stat = |name: &str| fs::metadata(root.join(name)).ok().map(|stat| of(name, &stat));
                let installed: Vec<String> = INSTALLED.iter().filter_map(|name| stat(&format!("{}/{name}", self.name))).collect();
                if is_modules(&self.name) && !installed.is_empty() { installed } else { stat(&self.name).into_iter().collect() }
            }
        }
    }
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
    /// Whether a part of the index is in another file.
    is_split: bool,
    store: Option<Store>,
}

impl Original {
    fn read(git: &Git) -> Result<Self> {
        let asked = ["--show-object-format", "--git-path", "objects", "--git-path", "index", "--git-common-dir", "--shared-index-path"];
        let found = git.run(&[&["rev-parse"][..], &asked].concat())?;
        let mut lines = found.lines();
        let mut next = || lines.next().ok_or_else(|| Error::exit("git rev-parse tells too little"));
        let format = next()?.to_owned();
        let (objects, index) = (git.root.join(next()?), git.root.join(next()?));
        let store = fs::canonicalize(git.root.join(next()?)).ok().and_then(|repository| Store::of(&repository));
        Ok(Self { format, objects, index, store, is_split: lines.next().is_some(), git: git.clone() })
    }
}

/// An index of the original's files, by which Git tells which of them a commit has as they are.
struct Indexed {
    git: Git,
    index: PathBuf,
}

impl Indexed {
    /// The index of the commit, and its ID. Without one, the files as they are get one in the copy.
    fn of(original: &Original, copy: &Git, commit: Option<&str>) -> Result<(String, Self)> {
        match commit {
            Some(commit) => Ok((commit.to_owned(), Self { git: original.git.clone(), index: original.index.clone() })),
            None => commit_original(original, copy),
        }
    }
}

/// What Git tells of the original, asked before it is known what copies are for, since that takes a while.
pub struct Listing {
    git: Git,
    original: Task<Arc<Original>>,
    ignored: Task<Arc<Vec<Ignored>>>,
    /// What `list_files` gives, when copies are to have a commit.
    files: Task<Arc<Files>>,
}

impl Listing {
    pub fn start(git: &Git, is_of_commit: bool) -> Self {
        let own = git.clone();
        let original = Task::spawn(move || Original::read(&own).map(Arc::new));
        let own = git.clone();
        let ignored = Task::spawn(move || list_ignored(&own).map(Arc::new));
        let own = git.clone();
        let files = if is_of_commit { Task::spawn(move || list_files(&own).map(Arc::new)) } else { Task::pending() };
        Self { git: git.clone(), original, ignored, files }
    }

    /// Where a copy is to be, with the directory `within` it already there.
    pub fn directory(&self, within: &Path) -> Result<PathBuf> {
        new_directory(within, self.original.wait()?.store.as_ref())
    }
}

/// The entries of an index, and the names of what else is there.
struct Files {
    indexed: Vec<String>,
    others: Vec<String>,
}

fn list_files(git: &Git) -> Result<Files> {
    if !cfg!(target_os = "macos") {
        return Ok(Files { indexed: Vec::new(), others: Vec::new() });
    }
    let lists = [&["ls-files", "-s", "-v", "-z"][..], &["ls-files", "--others", "--directory", "-z"]];
    let mut listed = at_once(&lists, |args| git.names(args))?.into_iter();
    let mut next = || listed.next().unwrap_or_default();
    Ok(Files { indexed: next(), others: next() })
}

/// The largest parts of the original that hold nothing but what Git tracks, to clone each at once.
struct Parts {
    /// The directories around the parts, and those of submodules, parents first.
    directories: BTreeSet<String>,
    names: Vec<String>,
    /// The directory that is there in the copy already.
    within: PathBuf,
    /// Whether the index holds what the commit does.
    is_of_commit: bool,
}

/// What copies of the same files have in common.
struct Common {
    original: Arc<Original>,
    /// What Git ignores in the original, and the scripts of pnpm there that were read so far.
    ignored: Task<Arc<Vec<Ignored>>>,
    has_told: AtomicBool,
    scripts: Mutex<HashMap<PathBuf, Option<Arc<str>>>>,
    /// When the files that are the same in the original were written there.
    times: Task<Arc<Times>>,
    /// The entries of the commit, as `ls-tree` gives them.
    tree: Task<Arc<Vec<String>>>,
    indexed: Indexed,
    /// None when Git has to check the files out.
    parts: Task<Arc<Option<Parts>>>,
}

/// What a file was made after `record`.
enum Written {
    Text {
        text: String,
        keep_time: bool,
    },
    /// What it is in another commit.
    From(String),
}

#[derive(Default)]
struct States {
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
    files: Mutex<States>,
    /// Whether it has only the files that were asked for.
    is_partial: bool,
}

impl Copy {
    /// A copy that has only the files that `files_among` and `has_file` find, which is enough to read them.
    pub fn to_read(original: &Git, commit: Option<&str>) -> Result<Self> {
        let dir = new_directory(Path::new(""), None)?;
        let made = (|| {
            let known = Arc::new(Original::read(original)?);
            let git = new_repository(&dir, &known, None)?;
            let (commit, indexed) = Indexed::of(&known, &git, commit)?;
            git.run(&["read-tree", &commit])?;
            let (ignored, times, parts) = (Task::ready(Arc::default()), Task::ready(Arc::default()), Task::ready(Arc::default()));
            let (has_told, tree) = (AtomicBool::new(true), Task::ready(Arc::default()));
            let common = Common { original: known, ignored, has_told, scripts: Mutex::default(), times, tree, indexed, parts };
            Ok(Self { dir: dir.clone(), git, commit, common: Arc::new(common), files: Mutex::default(), is_partial: true })
        })();
        made.inspect_err(|_| remove(&dir))
    }

    /// Copies of the same files, made at the same time. `commit` is None for the original's files as
    /// they are.
    pub fn several(listing: Listing, commit: Option<&str>, count: usize) -> Result<Vec<Task<Arc<Self>>>> {
        let first = Arc::new(Self::new(listing.directory(Path::new(""))?, listing, commit, Path::new(""))?);
        let others: Vec<_> = (1..count)
            .map(|_| {
                let first = Arc::clone(&first);
                Task::spawn(move || first.another())
            })
            .collect();
        let filled = Task::spawn(move || first.fill());
        Ok([filled].into_iter().chain(others).collect())
    }

    /// Make one in `dir`, which `Listing::directory` made for `within`.
    #[cfg(test)]
    pub fn create(dir: PathBuf, listing: Listing, commit: Option<&str>, within: &Path) -> Result<Arc<Self>> {
        Ok(Self::in_each(&[dir], listing, commit, within)?.swap_remove(0))
    }

    /// Make one in each of the directories, which `Listing::directory` made for `within`, at the same time.
    pub fn in_each(dirs: &[PathBuf], listing: Listing, commit: Option<&str>, within: &Path) -> Result<Vec<Arc<Self>>> {
        let first = Self::new(dirs[0].clone(), listing, commit, within).inspect_err(|_| dirs[1..].iter().for_each(|dir| remove(dir)))?;
        let first = &Arc::new(first);
        let make = |dir: &PathBuf| if *dir == first.dir { Arc::clone(first).fill() } else { first.another_in(dir.clone()) };
        let (made, failed): (Vec<_>, Vec<_>) = spread(dirs, dirs.len(), make).into_iter().partition(Result::is_ok);
        let made: Vec<Arc<Self>> = made.into_iter().flatten().collect();
        failed.into_iter().find_map(Result::err).map_or(Ok(()), Err).inspect_err(|_| made.iter().for_each(|copy| copy.remove()))?;
        Ok(made)
    }

    /// Another copy of the same files.
    pub fn another(&self) -> Result<Arc<Self>> {
        self.another_in(new_directory(Path::new(""), self.common.original.store.as_ref())?)
    }

    /// One in which no Vitest runs, so that those that have one are in the same places in each run.
    pub fn another_to_check(&self) -> Result<Arc<Self>> {
        self.another_in(new_directory(Path::new(""), None)?)
    }

    fn another_in(&self, dir: PathBuf) -> Result<Arc<Self>> {
        let git = new_repository(&dir, &self.common.original, Some(&self.dir)).inspect_err(|_| remove(&dir))?;
        let (commit, common) = (self.commit.clone(), Arc::clone(&self.common));
        Arc::new(Self { dir, git, commit, common, files: Mutex::default(), is_partial: false }).fill()
    }

    fn new(dir: PathBuf, listing: Listing, commit: Option<&str>, within: &Path) -> Result<Self> {
        let made = (|| {
            let Listing { git: original, original: known, ignored, files } = listing;
            let known = known.wait()?;
            let git = new_repository(&dir, &known, None)?;
            let (own, indexed) = Indexed::of(&known, &git, commit)?;
            let (reading, copy, of, is_as_it_is) = (original.clone(), git.clone(), own.clone(), commit.is_none());
            let tree = Task::spawn(move || copy.names(&["ls-tree", "-r", "-z", "--full-tree", &of]).map(Arc::new));
            let (entries, of) = (tree.clone(), own.clone());
            let times = Task::spawn(move || read_times(&reading, &entries.wait()?, &of, is_as_it_is).map(Arc::new));
            let is_whole = !known.is_split && indexed.index.exists();
            let (listing, of, within) = (indexed.git.clone(), own.clone(), path_text(within));
            let parts = Task::spawn(move || {
                if !is_whole {
                    return Ok(Arc::default());
                }
                let holds = || is_as_it_is || listing.attempt(&["diff-index", "--cached", "--quiet", &of, "--"]).is_some();
                let files = if is_as_it_is { Arc::new(list_files(&listing)?) } else { files.wait()? };
                Ok(Arc::new(parts_of(&files, &within, holds())))
            });
            let has_told = AtomicBool::new(false);
            let common = Common { original: known, ignored, has_told, scripts: Mutex::default(), times, tree, indexed, parts };
            Ok(Self { dir: dir.clone(), git, commit: own, common: Arc::new(common), files: Mutex::default(), is_partial: false })
        })();
        made.inspect_err(|_| remove(&dir))
    }

    fn fill(self: Arc<Self>) -> Result<Arc<Self>> {
        let filled = (|| {
            let parts = self.common.parts.wait()?;
            if let Some(parts) = parts.as_ref() {
                if self.clone_all(parts).is_ok() {
                    return Ok(());
                }
                self.clear(&self.dir, &parts.within)?;
            }
            self.check_out_files()?;
            self.add_all_ignored()
        })();
        filled.inspect_err(|_| self.remove())?;
        Ok(self)
    }

    fn clone_all(&self, parts: &Parts) -> Result<()> {
        for name in &parts.directories {
            fs::create_dir_all(self.dir.join(name))?;
        }
        if !parts.is_of_commit {
            self.clone_files(parts)?;
            return self.add_all_ignored();
        }
        // The directories of what Git ignores are all there.
        let done = at_once(&[true, false], |is_ignored| if *is_ignored { self.add_all_ignored() } else { self.clone_files(parts) });
        done.map(drop)
    }

    fn add_all_ignored(&self) -> Result<()> {
        let ignored = self.common.ignored.wait()?;
        if !self.common.has_told.swap(true, Ordering::SeqCst) {
            tell_linked(&ignored);
        }
        self.add_ignored(&ignored.iter().collect::<Vec<_>>())
    }

    /// Clone the original's files, and then make those what they are in the commit that differ. This
    /// takes a third of the time that it takes to check all out.
    fn clone_files(&self, parts: &Parts) -> Result<()> {
        let Common { original, indexed, .. } = &*self.common;
        // One that is gone in the original differs there.
        let cloned = spread(&parts.names, *WORKERS, |name| unless_gone(clone(&original.git.root.join(name), &self.dir.join(name))));
        cloned.into_iter().collect::<io::Result<Vec<_>>>()?;
        let own = self.dir.join(".git");
        clone(&indexed.index, &own.join("index"))?;
        // The index tells of the original's files, and a clone has only their times and sizes.
        append(&own.join("config"), "[core]\n\tcheckStat = minimal\n")?;
        replace(&own.join("HEAD"), &format!("{}\n", self.commit))?;
        if !parts.is_of_commit {
            self.git.run(&["read-tree", "--reset", "-u", "--no-recurse-submodules", &self.commit])?;
        }
        // Only the original's own index tells for sure what differs from it, and a file can have changed
        // before it was cloned.
        let differing = indexed.git.names(&["-c", NO_REFRESH, "diff", "--no-renames", "--ignore-submodules", "--name-only", "-z"])?;
        self.put_from(&self.commit, &differing)
    }

    /// Delete all but what was made there before the copy.
    fn clear(&self, directory: &Path, within: &Path) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if self.dir.join(within).starts_with(&path) {
                self.clear(&path, within)?;
            } else if path != self.dir.join(".git") {
                delete(&path)?;
            }
        }
        let _ = fs::remove_file(self.dir.join(".git/index"));
        Ok(())
    }

    fn check_out_files(&self) -> Result<()> {
        self.git.run(&["checkout", "-q", "-f", "--detach", &self.commit])?;
        let times = self.common.times.wait()?;
        let set = spread(&times.iter().collect::<Vec<_>>(), *WORKERS, |(name, time)| set_time(&self.dir.join(name), **time));
        Ok(set.into_iter().collect::<io::Result<()>>()?)
    }

    /// Where Vitest finds what it made of files in earlier runs. That tells the files by their text, and the
    /// config, but not what else decides what it makes of them.
    pub fn modules(&self) -> Result<Option<PathBuf>> {
        let Some(store) = &self.common.original.store else { return Ok(None) };
        let tree = self.common.tree.wait()?;
        let deciding = tree.iter().filter(|entry| entry.split_once('\t').is_some_and(|(_, name)| decides_code(name)));
        Ok(Some(store.join("modules").join(digest(deciding.map(String::as_str)))))
    }

    /// What earlier runs in this directory found of the same files.
    pub fn memory(&self, directory: &Path) -> Option<Memory> {
        let Common { original, ignored, tree, .. } = &*self.common;
        let store = original.store.as_ref()?;
        let about: Vec<String> = ignored.wait().ok()?.iter().flat_map(|one| one.about(&original.git.root)).collect();
        Some(Memory::load(&store.join("reach"), &tree.wait().ok()?, directory, &about))
    }

    pub fn remove(&self) {
        leftovers::end_with(&temporary_of(&self.dir));
        remove(&self.dir);
    }

    /// Make `files` what they are in `commit`, deleting the ones it does not have, which `restore` does
    /// not undo.
    pub fn set_files(&self, commit: &str, files: &[String]) -> Result<()> {
        let mut kept = self.files.lock().unwrap();
        self.put_from(commit, files)?;
        for name in files {
            if commit == self.commit {
                kept.written.remove(name);
            } else {
                kept.written.insert(name.clone(), Written::From(commit.to_owned()));
            }
            if let Some(recorded) = &mut kept.recorded {
                match self.state_of(name) {
                    State::Gone => drop(recorded.remove(name)),
                    state => drop(recorded.insert(name.clone(), state)),
                }
                let mut within = name.as_str();
                while let Some((directory, _)) = within.rsplit_once('/').filter(|(directory, _)| self.dir.join(directory).is_dir()) {
                    recorded.insert(directory.to_owned(), State::Directory);
                    within = directory;
                }
            }
        }
        Ok(())
    }

    fn put_from(&self, commit: &str, files: &[String]) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        // Git leaves a file alone that has the time and the size it knows.
        for name in files {
            delete(&self.dir.join(name))?;
        }
        let list = ["--literal-pathspecs", "ls-tree", "-r", "-z", "--name-only", "--full-tree", commit, "--"];
        // Longer arguments can be more than a command takes.
        let named: &[String] = if files.len() < 500 { files } else { &[] };
        let in_commit = self.git.names(&list.into_iter().chain(named.iter().map(String::as_str)).collect::<Vec<_>>())?;
        let files: HashSet<&String> = files.iter().collect();
        let present: Vec<&str> = in_commit.iter().filter(|name| files.contains(name)).map(String::as_str).collect();
        if !present.is_empty() {
            let args = ["--literal-pathspecs", "checkout", "-q", commit, "--pathspec-from-file=-", "--pathspec-file-nul"];
            self.git.run_on(&args, Some(&present.join("\0")))?;
        }
        present.into_iter().try_for_each(|name| self.keep_time(name))
    }

    /// Remember the files as they are now, for `restore`.
    pub fn record(&self) -> Result<()> {
        self.files.lock().unwrap().recorded = Some(self.scan()?);
        Ok(())
    }

    /// Undo what others than this did to the files since `record`. Returns the names of the files and
    /// directories.
    pub fn restore(&self) -> Result<Vec<String>> {
        let mut files = self.files.lock().unwrap();
        let States { recorded: Some(recorded), written } = &mut *files else { return Ok(Vec::new()) };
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
        let commit_of = |name: &String| match written.get(name) {
            Some(Written::From(commit)) => commit.clone(),
            _ => self.commit.clone(),
        };
        // This deletes what is not in the commit, so what Git ignores comes after it.
        for (commit, names) in group_by(others, commit_of) {
            self.put_from(&commit, &names)?;
        }
        let is_lost: HashSet<&String> = lost.iter().collect();
        for one in self.common.ignored.wait()?.iter() {
            if let Some(entries) = &one.entries {
                self.add_entries(&entries.iter().filter(|(name, _)| is_lost.contains(name)).collect::<Vec<_>>())?;
            } else if is_lost.contains(&one.name) {
                self.add_ignored(&[one])?;
            }
        }
        for name in lost {
            if let Some(Written::Text { text, keep_time }) = written.get(&name) {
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

    /// The regular files in the commit that the names are of, or that are in the directories they are of.
    fn files_at<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> Result<Vec<String>> {
        let args = ["--literal-pathspecs", "ls-files", "-s", "-z", "--"].into_iter().chain(names);
        let entries = self.git.names(&args.collect::<Vec<_>>())?;
        Ok(entries.iter().filter_map(|entry| regular_file(entry)).map(str::to_owned).collect())
    }

    /// The names of the regular files that the commit has in a directory, which is empty for the root.
    pub fn files_in(&self, directory: &str) -> Result<Vec<String>> {
        let start = if directory.is_empty() { String::new() } else { format!("{directory}/") };
        let found = self.files_at([if directory.is_empty() { "." } else { directory }])?;
        Ok(found.into_iter().filter(|name| name.starts_with(&start)).collect())
    }

    /// The names that are ones of regular files in the commit.
    pub fn files_among(&self, names: &[String]) -> Result<Vec<String>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let files: HashSet<String> = self.files_at(names.iter().map(String::as_str))?.into_iter().collect();
        let found: Vec<String> = names.iter().filter(|name| files.contains(name.as_str())).cloned().collect();
        if self.is_partial {
            self.put_from(&self.commit, &found)?;
        }
        Ok(found)
    }

    pub fn bytes(&self, name: &str) -> Result<Vec<u8>> {
        fs::read(self.dir.join(name)).map_err(|error| Error::cannot_read(name, error))
    }

    /// The text of a file, with U+FFFD for what is not UTF-8.
    pub fn read(&self, name: &str) -> Result<String> {
        let bytes = self.bytes(name)?;
        Ok(String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
    }

    /// With `keep_time`, a tool that only builds what is newer than its output does not see the change.
    pub fn write(&self, name: &str, text: &str, keep_time: bool) -> Result<()> {
        let mut files = self.files.lock().unwrap();
        self.put(name, text, keep_time)?;
        files.written.insert(name.to_owned(), Written::Text { text: text.to_owned(), keep_time });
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
        // A link can lead to another place in a copy.
        let is_whole = |one: &Ignored| one.entries.iter().flatten().all(|(_, stat)| stat.is_dir() || stat.is_file());
        let copied: Vec<_> = missing.iter().filter(|one| one.entries.is_some()).collect();
        let is_cloned = spread(&copied, *WORKERS, |one| {
            is_whole(one) && clone(&self.common.original.git.root.join(&one.name), &self.dir.join(&one.name)).is_ok()
        });
        let others = copied.iter().zip(is_cloned).filter(|(_, is_cloned)| !is_cloned).filter_map(|(one, _)| one.entries.as_ref());
        self.add_entries(&others.flatten().collect::<Vec<_>>())?;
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
        let results = spread(&others, *WORKERS, |(name, stat)| {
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
        });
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

fn append(file: &Path, text: &str) -> io::Result<()> {
    fs::OpenOptions::new().append(true).open(file)?.write_all(text.as_bytes())
}

/// A repository of its own that borrows the original's objects, and those of another copy.
fn new_repository(dir: &Path, original: &Original, other: Option<&Path>) -> Result<Git> {
    let git = Git::new(dir);
    git.run(&["init", "-q", "--template=", &format!("--object-format={}", original.format)])?;
    let own = dir.join(".git");
    fs::create_dir_all(own.join("objects/info"))?;
    let borrowed = [Some(original.objects.clone()), other.map(|other| other.join(".git/objects"))];
    let alternates: String = borrowed.iter().flatten().map(|objects| format!("{}\n", objects.display())).collect();
    fs::write(own.join("objects/info/alternates"), alternates)?;
    let config = format!("[core]\n\thooksPath = /dev/null\n\tfsmonitor = false\n[checkout]\n\tworkers = {}\n", *WORKERS);
    append(&own.join("config"), &config)?;
    Ok(git)
}

/// What to clone of the original, or None when Git does not look at each file of the index, such as in a
/// sparse checkout. `within` is there in the copy already.
fn parts_of(files: &Files, within: &str, is_of_commit: bool) -> Option<Parts> {
    if files.indexed.is_empty() {
        return None;
    }
    let (mut names, mut submodules) = (Vec::new(), Vec::new());
    for entry in &files.indexed {
        match (entry.split_once('\t'), entry.starts_with("H 160000 ")) {
            (Some((_, name)), true) => submodules.push(name),
            (Some((_, name)), false) if entry.starts_with("H ") => names.push(name),
            _ => return None,
        }
    }
    let above = |name: &'_ str| name.rsplit_once('/').map_or("", |(directory, _)| directory).to_owned();
    // The directories that hold something else too.
    let mut mixed = HashSet::from([String::new()]);
    let others = files.others.iter().map(|name| name.trim_end_matches('/'));
    let here = [format!("{within}/-")];
    for name in others.chain(submodules.iter().copied()).chain(here.iter().map(String::as_str)) {
        let mut directory = above(name);
        while mixed.insert(directory.clone()) {
            directory = above(&directory);
        }
    }
    let directories = submodules.iter().map(|name| (*name).to_owned()).collect();
    let mut parts = Parts { directories, names: Vec::new(), within: PathBuf::from(within), is_of_commit };
    for name in names {
        let mut part = name;
        while let Some((directory, _)) = part.rsplit_once('/').filter(|(directory, _)| !mixed.contains(*directory)) {
            part = directory;
        }
        if parts.names.last().is_none_or(|last| last != part) {
            parts.names.push(part.to_owned());
            parts.directories.insert(above(part));
        }
    }
    Some(parts)
}

/// Commit the original's files, other than ignored ones, to the copy's repository alone. Returns the
/// index that holds them too.
fn commit_original(original: &Original, copy: &Git) -> Result<(String, Indexed)> {
    let own = copy.root.join(".git");
    let index = own.join("original-index");
    if original.index.exists() {
        fs::copy(&original.index, &index)?;
    }
    let env = vec![
        ("GIT_INDEX_FILE", path_text(&index)),
        ("GIT_OBJECT_DIRECTORY", path_text(&own.join("objects"))),
        // A split index would be written in part to the original's directory.
        ("GIT_CONFIG_COUNT", "1".to_owned()),
        ("GIT_CONFIG_KEY_0", "core.splitIndex".to_owned()),
        ("GIT_CONFIG_VALUE_0", "false".to_owned()),
    ];
    let git = Git::with_env(&original.git.root, env);
    git.run(&["add", "-A"])?;
    let tree = git.run(&["write-tree"])?;
    let head = git.run(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    let author = ["-c", "user.name=maomao", "-c", "user.email=maomao"];
    let commit = copy.run(&[&author[..], &["commit-tree", tree.trim(), "-p", head.trim(), "-m", "The files as they are"]].concat())?;
    Ok((commit.trim().to_owned(), Indexed { git, index }))
}

/// `is_as_it_is` tells that the commit holds the original's files as they are.
fn read_times(original: &Git, entries: &[String], commit: &str, is_as_it_is: bool) -> Result<Times> {
    let differing =
        if is_as_it_is { Vec::new() } else { original.names(&["-c", NO_REFRESH, "diff", "--no-renames", "--name-only", "-z", commit])? };
    let others: HashSet<&str> = differing.iter().map(String::as_str).collect();
    let files = entries.iter().filter_map(|entry| regular_file(entry)).filter(|name| !others.contains(name));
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
    Ok(spread(&tops, *WORKERS, |name| Ignored {
        name: (*name).to_owned(),
        entries: if is_modules(name) { None } else { entries_of(&original.root, name) },
    }))
}

fn tell_linked(ignored: &[Ignored]) {
    let linked: Vec<&str> =
        ignored.iter().filter(|one| one.entries.is_none() && !is_modules(&one.name)).map(|one| one.name.as_str()).collect();
    if !linked.is_empty() {
        log(format!("linked to, not copied, so what a test writes there stays in the checkout: {}", linked.join(", ")));
    }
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
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, SystemTime};

    use super::*;

    struct Repository {
        _home: tempfile::TempDir,
        git: Git,
    }

    impl Repository {
        fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            let git = Git::new(fs::canonicalize(home.path()).unwrap());
            git.run(&["init", "-q", "-b", "main"]).unwrap();
            let own = Self { _home: home, git };
            for name in ["whole/a.txt", "whole/deep/b.txt", "mixed/c.txt", "mixed/deep/d.txt", "mixed/deep/e.txt", "top.txt", "gone/f.txt"]
            {
                own.write(name, "old\n");
            }
            own.write("run.sh", "#!/bin/sh\n");
            fs::set_permissions(own.path("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
            symlink("whole/a.txt", own.path("link")).unwrap();
            own.write(".gitignore", "*.log\nbuilt/\n");
            own.commit();
            own.write("whole/deep/b.txt", "newer\n");
            own.write("added/g.txt", "new\n");
            fs::remove_dir_all(own.path("gone")).unwrap();
            own.commit();
            own
        }

        fn path(&self, name: &str) -> PathBuf {
            self.git.root.join(name)
        }

        /// The file is older than the index.
        fn write(&self, name: &str, text: &str) {
            fs::create_dir_all(self.path(name).parent().unwrap()).unwrap();
            fs::write(self.path(name), text).unwrap();
            let time = SystemTime::now() - Duration::from_secs(100);
            fs::File::options().write(true).open(self.path(name)).unwrap().set_modified(time).unwrap();
        }

        fn commit(&self) {
            self.git.run(&["add", "-A"]).unwrap();
            self.git.run(&["-c", "user.name=a", "-c", "user.email=a@b", "commit", "-q", "-m", "a"]).unwrap();
        }

        /// Each file of a copy, with its text, mode, and time where that is the original's, and what
        /// Git makes of them.
        #[cfg(target_os = "macos")]
        fn copied(&self, commit: Option<&str>, is_cloned: bool) -> (Vec<(String, u32, String, bool)>, String) {
            let commit = commit.map(|commit| self.git.run(&["rev-parse", commit]).unwrap().trim().to_owned());
            let listing = Listing::start(&self.git, commit.is_some());
            let copy = Copy::new(new_directory(Path::new("mixed"), None).unwrap(), listing, commit.as_deref(), Path::new("mixed")).unwrap();
            if is_cloned {
                copy.clone_all(copy.common.parts.wait().unwrap().as_ref().as_ref().unwrap()).unwrap();
            } else {
                copy.check_out_files().unwrap();
                copy.add_all_ignored().unwrap();
            }
            let mut files: Vec<_> = copy.scan().unwrap().into_keys().filter(|name| name != ".git").collect();
            files.sort();
            let described = files.into_iter().map(|name| {
                let (path, own) = (copy.dir.join(&name), self.path(&name));
                let stat = fs::symlink_metadata(&path).unwrap();
                let text = if stat.is_symlink() {
                    path_text(&fs::read_link(&path).unwrap())
                } else {
                    fs::read_to_string(&path).unwrap_or_default()
                };
                let is_time_kept =
                    !stat.is_dir() && fs::symlink_metadata(own).is_ok_and(|own| stat.is_file() && time_of(&own) == time_of(&stat));
                (name, stat.mode(), text, is_time_kept)
            });
            let described = described.collect();
            let status = copy.git.run(&["status", "--porcelain", "--branch"]).unwrap() + &copy.git.run(&["ls-files", "-s"]).unwrap();
            copy.remove();
            (described, status)
        }

        #[cfg(target_os = "macos")]
        fn assert_same(&self, commit: Option<&str>) {
            let (cloned, checked_out) = (self.copied(commit, true), self.copied(commit, false));
            assert_eq!(cloned, checked_out, "{commit:?}");
            assert!(cloned.0.len() > 8);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_clone_has_the_files_that_a_checkout_has() {
        let repository = Repository::new();
        let all =
            |repository: &Repository| [Some("HEAD"), Some("HEAD~1"), None].into_iter().for_each(|commit| repository.assert_same(commit));
        all(&repository);

        // What the checkout has besides the commit, or has otherwise.
        repository.write("whole/new.txt", "untracked\n");
        repository.write("whole/deep/note.log", "ignored\n");
        repository.write("mixed/built/out.js", "ignored\n");
        repository.write("mixed/deep/d.txt", "changed\n");
        repository.write("top.txt", "staged\n");
        repository.git.run(&["add", "top.txt"]).unwrap();
        fs::remove_file(repository.path("added/g.txt")).unwrap();
        fs::create_dir(repository.path("empty")).unwrap();
        fs::set_permissions(repository.path("run.sh"), fs::Permissions::from_mode(0o644)).unwrap();
        all(&repository);
        assert_eq!(fs::read_to_string(repository.path("mixed/deep/d.txt")).unwrap(), "changed\n");

        // One of the same size, written at the time that the index has, which Git tells by a later change.
        std::thread::sleep(Duration::from_millis(1100));
        let file = repository.path("mixed/c.txt");
        let time = fs::metadata(&file).unwrap().modified().unwrap();
        fs::write(&file, "odd\n").unwrap();
        fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        all(&repository);

        // A directory in place of a file, and a file in place of a directory.
        fs::remove_file(repository.path("whole/a.txt")).unwrap();
        repository.write("whole/a.txt/inside.txt", "untracked\n");
        fs::remove_dir_all(repository.path("mixed/deep")).unwrap();
        repository.write("mixed/deep", "untracked\n");
        all(&repository);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn checks_the_files_out_when_the_index_leaves_some_alone() {
        for flag in ["--skip-worktree", "--assume-unchanged"] {
            let repository = Repository::new();
            repository.git.run(&["update-index", flag, "top.txt"]).unwrap();
            repository.write("top.txt", "other\n");
            let head = repository.git.run(&["rev-parse", "HEAD"]).unwrap();
            let dir = new_directory(Path::new(""), None).unwrap();
            let copy = Copy::create(dir, Listing::start(&repository.git, true), Some(head.trim()), Path::new("")).unwrap();
            let text = copy.read("top.txt").unwrap();
            copy.remove();
            assert_eq!(text, "old\n", "{flag}");
        }
    }

    #[test]
    fn reads_the_same_from_a_copy_of_some_files() {
        let repository = Repository::new();
        repository.write("mixed/.gitattributes", "*.txt text eol=crlf\n");
        repository.commit();
        fs::remove_file(repository.path("mixed/deep/d.txt")).unwrap();
        repository.git.run(&["checkout", "-q", "HEAD", "--", "mixed/deep/d.txt"]).unwrap();
        let head = repository.git.run(&["rev-parse", "HEAD"]).unwrap();
        repository.write("whole/deep/b.txt", "uncommitted\n");
        repository.write("mixed/new.txt", "untracked\r\n");
        let names = ["whole/deep/b.txt", "mixed/deep/d.txt", "mixed/new.txt", "gone/f.txt", "link", "whole"].map(str::to_owned);
        for (commit, count) in [(Some(head.trim()), 2), (None, 3)] {
            let read = |copy: &Copy| {
                let files = copy.files_among(&names).unwrap();
                let texts: Vec<_> = files.iter().map(|name| copy.read(name).unwrap()).collect();
                let tree = copy.git.run(&["rev-parse", &format!("{}^{{tree}}", copy.commit)]).unwrap();
                copy.remove();
                (files, texts, tree)
            };
            let whole = Copy::create(
                new_directory(Path::new(""), None).unwrap(),
                Listing::start(&repository.git, commit.is_some()),
                commit,
                Path::new(""),
            );
            let whole = read(&whole.unwrap());
            assert_eq!(read(&Copy::to_read(&repository.git, commit).unwrap()), whole);
            assert_eq!((whole.0.len(), whole.1[1].as_str()), (count, "old\r\n"));
        }
    }

    #[test]
    fn keeps_what_it_sets_when_it_restores() {
        let repository = Repository::new();
        let head = repository.git.run(&["rev-parse", "HEAD"]).unwrap();
        let dir = new_directory(Path::new(""), None).unwrap();
        let copy = Copy::create(dir, Listing::start(&repository.git, true), Some(head.trim()), Path::new("")).unwrap();
        copy.record().unwrap();
        let files = ["whole/deep/b.txt", "added/g.txt", "gone/f.txt"].map(str::to_owned);
        let texts = || files.each_ref().map(|name| copy.read(name).ok());
        let old = [Some("old\n".to_owned()), None, Some("old\n".to_owned())];
        copy.set_files("HEAD~1", &files).unwrap();
        assert_eq!((texts(), copy.restore().unwrap()), (old.clone(), Vec::new()));

        // What a test does to them is undone.
        fs::write(copy.dir.join("whole/deep/b.txt"), "test\n").unwrap();
        fs::write(copy.dir.join("added/g.txt"), "test\n").unwrap();
        fs::remove_dir_all(copy.dir.join("gone")).unwrap();
        assert!(!copy.restore().unwrap().is_empty());
        assert_eq!(texts(), old);

        copy.set_files(head.trim(), &files).unwrap();
        assert_eq!((texts(), copy.restore().unwrap()), ([Some("newer\n".to_owned()), Some("new\n".to_owned()), None], Vec::new()));
        copy.remove();
    }
}
