use std::fs::{self, Metadata};
use std::io;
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

/// None for what is gone, such as when a process that a test left running deleted it.
fn unless_gone<T>(result: io::Result<T>) -> io::Result<Option<T>> {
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
}
