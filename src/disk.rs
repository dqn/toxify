#[cfg(target_os = "macos")]
use std::ffi::CString;
use std::fs::{self, Metadata};
use std::io;
#[cfg(target_os = "macos")]
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::LazyLock;

use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, utimensat};

use crate::task::{cores, spread, walk};

/// How many threads work on files. Four take half as long as one, and more do not help.
pub static WORKERS: LazyLock<usize> = LazyLock::new(|| cores().min(4));

pub fn time_of(stat: &Metadata) -> Timespec {
    Timespec { tv_sec: stat.mtime(), tv_nsec: stat.mtime_nsec() as _ }
}

pub fn set_time(path: &Path, time: Timespec) -> io::Result<()> {
    Ok(utimensat(CWD, path, &Timestamps { last_access: time, last_modification: time }, AtFlags::empty())?)
}

/// `CLONE_NOFOLLOW`, to clone a link rather than what it leads to.
#[cfg(target_os = "macos")]
const NOFOLLOW: u32 = 1;

/// Clone a file, or a directory with all that is in it, which shares the blocks of the original until
/// either changes. The times stay too. Only APFS does this for a directory.
#[cfg(target_os = "macos")]
pub fn clone(from: &Path, to: &Path) -> io::Result<()> {
    let [from, to] = [from, to].map(|path| CString::new(path.as_os_str().as_bytes()));
    let (from, to) = (from?, to?);
    // SAFETY: both are strings that end with a zero, and it keeps neither.
    match unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), NOFOLLOW) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn clone(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// None for what is gone, such as when a process that a test left running deleted it.
pub fn unless_gone<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

/// Delete a file or a directory with all that is in it, if there is one.
pub fn delete(path: &Path) -> io::Result<()> {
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
        spread(same, *WORKERS, |(_, directory)| unless_gone(fs::remove_dir(directory))).into_iter().collect::<io::Result<Vec<_>>>()?;
    }
    Ok(())
}

/// Give a file another text at once. One that reads it meanwhile, such as Git, never finds it empty.
pub fn replace(file: &Path, text: &str) -> io::Result<()> {
    let new = file.with_extension("new");
    fs::write(&new, text)?;
    fs::rename(new, file)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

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

    #[test]
    fn never_shows_a_part_of_a_file_that_it_replaces() {
        let parent = tempfile::tempdir().unwrap();
        let file = parent.path().join("HEAD");
        let texts = ["ref: refs/heads/main\n", "0123456789012345678901234567890123456789\n"];
        fs::write(&file, texts[0]).unwrap();
        std::thread::scope(|scope| {
            let writing = scope.spawn(|| (0..2000).try_for_each(|index| replace(&file, texts[index % 2])));
            while !writing.is_finished() {
                let found = fs::read_to_string(&file).unwrap();
                assert!(texts.contains(&found.as_str()), "{found:?}");
            }
            writing.join().unwrap().unwrap();
        });
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 1);
    }
}
