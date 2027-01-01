use std::env;
#[cfg(target_os = "macos")]
use std::ffi::CString;
use std::fs::{self, Metadata};
use std::io;
#[cfg(target_os = "macos")]
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, utimensat};
use rustix::process::setsid;

use crate::child::spawn;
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

/// A process that a test left running can still write there, and a directory can be one not to write to.
const DELETE: &str = r#"rm -rf "$@" || { sleep 1; find "$@" -type d -exec chmod u+w {} +; rm -rf "$@"; }"#;

/// Delete directories without waiting for that.
pub fn delete_later(directories: &[PathBuf]) -> io::Result<()> {
    later(DELETE, directories)
}

/// Run a script of the shell with these arguments in a process that can go on after this one.
pub fn later(script: &str, args: &[PathBuf]) -> io::Result<()> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script, "karaburi"]).args(args).current_dir("/");
    // Another `rm` on the PATH can ask first.
    let own = ["/bin", "/usr/bin"].map(PathBuf::from).into_iter();
    let path = env::join_paths(own.chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())));
    command.env("PATH", path.map_err(io::Error::other)?);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: `setsid` is safe to call between `fork` and `exec`.
    unsafe {
        command.pre_exec(|| {
            setsid()?;
            Ok(())
        });
    }
    spawn(&mut command).map(drop)
}

/// Give a file another text at once. One that reads it meanwhile, such as Git, never finds it empty.
pub fn replace(file: &Path, text: &str) -> io::Result<()> {
    let new = file.with_extension("new");
    fs::write(&new, text)?;
    fs::rename(new, file)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::thread::sleep;
    use std::time::Duration;

    use super::*;

    #[test]
    fn deletes_later_what_is_not_to_be_written_to_and_not_what_it_links_to() {
        let parent = tempfile::tempdir().unwrap();
        let [one, other, kept] = ["one", "the other", "kept"].map(|name| parent.path().join(name));
        for dir in [&one.join("deep/er"), &other, &kept] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("file"), "").unwrap();
        }
        symlink(&kept, one.join("deep/link")).unwrap();
        for dir in [&one.join("deep"), &kept] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
        }
        delete_later(&[one.clone(), other.clone()]).unwrap();
        for _ in 0..1000 {
            if !one.exists() && !other.exists() {
                break;
            }
            sleep(Duration::from_millis(10));
        }
        assert!(!one.exists() && !other.exists());
        assert!(kept.join("file").exists());
        assert_eq!(fs::metadata(&kept).unwrap().permissions().mode() & 0o777, 0o555);
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o755)).unwrap();
    }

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
