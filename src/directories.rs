//! Where the copies are.

use std::env;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::child::Env;
use crate::disk::delete_later;
use crate::errors::{Result, log};
use crate::leftovers;
use crate::paths::text;
use crate::store::Store;

/// The directory for the temporary files of what runs in a copy: copies with the same one get in each
/// other's way where a test names its files itself. It is not in the copy, as what a test finds above
/// such a file would change with that.
pub fn temporary_of(dir: &Path) -> PathBuf {
    parent().join(format!("{}-tmp", dir.file_name().unwrap_or_default().display()))
}

/// The variable that tells what runs in a copy about that directory.
pub fn temporary_in(dir: &Path) -> (String, String) {
    ("TMPDIR".to_owned(), text(&temporary_of(dir)))
}

/// That directory, where the variables for what runs tell about one.
pub fn temporary_among(env: &Env) -> Option<&Path> {
    env.iter().find(|(name, _)| name == "TMPDIR").map(|(_, dir)| Path::new(dir))
}

/// Where the copies and those directories go: the directory for temporary files, or `/tmp` when `TMPDIR`
/// is not a full path, which would lead into the checkout.
fn parent() -> PathBuf {
    Some(env::temp_dir()).filter(|dir| dir.is_absolute()).unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// A name that no other directory has.
fn unique() -> Result<PathBuf> {
    Ok(fs::canonicalize(tempfile::Builder::new().prefix("karaburi-").tempdir_in(parent())?.keep())?)
}

/// Where a copy is to be, with the directory `within` it already there, for a process to start in. With a
/// store, it is where the copies of earlier runs were.
pub fn new_directory(within: &Path, store: Option<&Store>) -> Result<PathBuf> {
    let dir = match store.and_then(take) {
        Some(dir) => dir,
        None => unique()?,
    };
    let make = |name: &Path| fs::create_dir_all(dir.join(name)).inspect_err(|_| remove(&dir));
    make(Path::new(".git"))?;
    make(within)?;
    make(&temporary_of(&dir))?;
    Ok(dir)
}

fn take(store: &Store) -> Option<PathBuf> {
    let parent = fs::canonicalize(parent()).ok()?;
    store.take(|name| {
        let dir = parent.join(name);
        // A run that was killed leaves it there, and nobody else is at work in it.
        if [&dir, &temporary_of(&dir)].iter().any(|dir| fs::symlink_metadata(dir).is_ok()) {
            leftovers::end_with(&temporary_of(&dir));
            move_away(&dir)?;
        }
        // Where others can write to the parent, they can be first, but it has to be one's own.
        DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(dir)
    })
}

/// Delete what has the place of a copy, which is free for another one at once.
fn move_away(dir: &Path) -> Result<()> {
    let to = unique()?;
    for (from, name) in [(dir, "copy"), (&temporary_of(dir), "tmp")] {
        if fs::symlink_metadata(from).is_ok() {
            fs::rename(from, to.join(name))?;
        }
    }
    Ok(delete_later(&[to])?)
}

/// Delete a copy. That takes as long as a few tests, so nobody waits for it.
pub fn remove(dir: &Path) {
    // Where it cannot be moved, the next run that is to be there does that.
    if Store::leave(dir, || move_away(dir).is_ok()) {
        return;
    }
    if let Err(error) = delete_later(&[dir.to_owned(), temporary_of(dir)]) {
        log(format!("could not delete {}: {error}", dir.display()));
    }
}
