//! What a run keeps for the next ones on the same repository.

use std::env;
use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::disk::later;
use crate::errors::Result;
use crate::paths::text;

/// How many copies of a repository have a place of their own.
const PLACES: usize = 16;

/// The copies that have one, with the file that tells other runs so as long as it is open.
static TAKEN: Mutex<Vec<(PathBuf, File)>> = Mutex::new(Vec::new());

/// A few characters that tell texts apart.
pub fn digest<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update(part);
        digest.update([0]);
    }
    digest.finalize()[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

pub struct Store {
    root: PathBuf,
    name: String,
}

impl Store {
    /// The one of a repository, which its worktrees share, by its Git directory. None where there is no
    /// place for it. This makes nothing yet.
    pub fn of(repository: &Path) -> Option<Self> {
        Some(Self { root: root()?, name: digest([text(repository).as_str()]) })
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.root.join(&self.name).join(name)
    }

    /// The first place for a copy that no other run has, which `make` makes of its name.
    pub fn take(&self, make: impl Fn(&str) -> Result<PathBuf>) -> Option<PathBuf> {
        DirBuilder::new().recursive(true).mode(0o700).create(self.join("")).ok()?;
        prune(&self.root);
        (1..=PLACES).find_map(|number| {
            let lock = File::options().create(true).truncate(false).write(true).open(self.join(&format!("{number}.lock"))).ok()?;
            lock.try_lock().ok()?;
            let dir = make(&format!("karaburi-{}-{number}", self.name)).ok()?;
            TAKEN.lock().unwrap().push((dir.clone(), lock));
            Some(dir)
        })
    }

    /// Give up the place of a copy, once `clear` has cleared it. Returns whether that did.
    pub fn leave(dir: &Path, clear: impl FnOnce() -> bool) -> bool {
        let mut taken = TAKEN.lock().unwrap();
        let Some(at) = taken.iter().position(|(one, _)| one == dir) else { return false };
        let is_clear = clear();
        if is_clear {
            // A process that another thread starts has the file open too for a moment.
            let _ = taken.remove(at).1.unlock();
        }
        is_clear
    }
}

/// Where the stores are. What runs in a copy has a cache of its own in `XDG_CACHE_HOME`.
fn root() -> Option<PathBuf> {
    let set = |name: &str| env::var_os(name).map(PathBuf::from).filter(|dir| dir.is_absolute());
    let own = if cfg!(target_os = "macos") { "Library/Caches" } else { ".cache" };
    let home = || Some(set("HOME")?.join(own));
    Some(set("KARABURI_CACHE").or_else(|| set("XDG_CACHE_HOME")).or_else(home)?.join("karaburi"))
}

/// Delete what was written a month ago, in all stores, once a day. The locks stay, since a run can have one
/// open, and the next run would not see that in a new file.
const PRUNE: &str = r#"find "$1" -type f -mtime +30 ! -name '*.lock' -delete; find "$1" -mindepth 1 -type d -empty -delete"#;

fn prune(root: &Path) {
    let mark = root.join("pruned");
    let is_recent = |mark: &Path| Some(fs::metadata(mark).ok()?.modified().ok()?.elapsed().ok()? < Duration::from_hours(24));
    if is_recent(&mark) != Some(true) && fs::write(&mark, "").is_ok() {
        let _ = later(PRUNE, &[root.to_owned()]);
    }
}

#[cfg(test)]
mod tests {
    use std::thread::sleep;
    use std::time::SystemTime;

    use super::*;

    #[test]
    fn gives_each_copy_a_place_until_it_leaves_that() {
        let cache = tempfile::tempdir().unwrap();
        let store = Store { root: cache.path().join("karaburi"), name: "name".to_owned() };
        assert!(!store.root.exists());
        let dir = |number: usize| cache.path().join(format!("karaburi-name-{number}"));
        let take = || store.take(|name| Ok(cache.path().join(name)));
        assert_eq!([take(), take()], [Some(dir(1)), Some(dir(2))]);
        // It still has something in it.
        assert!(!Store::leave(&dir(1), || false));
        assert_eq!(take(), Some(dir(3)));
        assert!(Store::leave(&dir(1), || true));
        assert_eq!(take(), Some(dir(1)));
    }

    #[test]
    fn deletes_what_is_a_month_old_but_no_lock() {
        let cache = tempfile::tempdir().unwrap();
        let root = cache.path().join("karaburi");
        fs::create_dir_all(root.join("old/modules")).unwrap();
        fs::create_dir_all(root.join("new")).unwrap();
        let month = SystemTime::now() - Duration::from_hours(24 * 32);
        for (name, is_old) in [("old/modules/a", true), ("old/1.lock", true), ("new/b", false)] {
            let file = File::create(root.join(name)).unwrap();
            if is_old {
                file.set_modified(month).unwrap();
            }
        }
        prune(&root);
        for _ in 0..1000 {
            if !root.join("old/modules").exists() {
                break;
            }
            sleep(Duration::from_millis(10));
        }
        assert!(!root.join("old/modules").exists());
        assert!(root.join("old/1.lock").exists() && root.join("new/b").exists());
    }
}
