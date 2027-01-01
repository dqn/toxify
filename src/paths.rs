use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::{env, fs};

use crate::child::spawn;
use crate::errors::{Error, Result};

/// The path without `.` and `..`, whatever is on the disk.
pub fn normalize(path: &Path) -> PathBuf {
    let mut found = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(found.components().next_back(), Some(Component::Normal(_))) {
                    found.pop();
                } else if !found.has_root() {
                    found.push("..");
                }
            }
            part => found.push(part),
        }
    }
    found
}

/// The way from one absolute path to another, which starts with `..` when it leads out of the first.
pub fn relative(from: &Path, to: &Path) -> PathBuf {
    let (from, to) = (normalize(from), normalize(to));
    let shared = from.components().zip(to.components()).take_while(|(a, b)| a == b).count();
    let mut found: PathBuf = from.components().skip(shared).map(|_| "..").collect();
    found.extend(to.components().skip(shared));
    found
}

/// The directory in `root` that a relative path names: `root` itself for an empty one, without the slash
/// that joining adds to its end.
pub fn directory_in(root: &Path, directory: &Path) -> PathBuf {
    if directory.as_os_str().is_empty() { root.to_owned() } else { root.join(directory) }
}

pub fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The name of a file, given by its full path, relative to a root.
pub fn name_in(root: &Path, file: &str) -> String {
    text(&relative(root, Path::new(file)))
}

/// Whether the path that `relative` found leads out of where it starts.
pub fn is_outside(relative: &Path) -> bool {
    relative.is_absolute() || relative.starts_with("..")
}

pub fn find_up(from: &Path, relative: &str) -> Option<PathBuf> {
    from.ancestors().map(|dir| dir.join(relative)).find(|found| found.exists())
}

/// The first file of this name in the directories of the PATH of this process.
pub fn on_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path).map(|dir| dir.join(name)).find(|file| file.is_file())
}

/// The Node on the PATH of this process, by its full path.
pub fn node() -> Result<PathBuf> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    let find = || {
        let node = on_path("node")?;
        let is_shim =
            fs::canonicalize(&node).is_ok_and(|real| !real.ends_with("node")) || node.components().any(|part| part.as_os_str() == "shims");
        if !is_shim {
            return Some(node);
        }
        // One that a version manager starts can depend on the directory, which is another one in a copy.
        let mut command = Command::new(&node);
        command.args(["-p", "process.execPath"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        let output = spawn(&mut command).ok()?.wait_with_output().ok()?;
        output.status.success().then(|| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
    };
    FOUND.get_or_init(find).clone().ok_or_else(|| Error::exit("no node on the PATH"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_way_from_one_path_to_another() {
        for (from, to, way) in [
            ("/a/b", "/a/b/c.ts", "c.ts"),
            ("/a/b", "/a/c/d", "../c/d"),
            ("/a/b", "/a/b", ""),
            ("/a/b", "/a/b/../c", "../c"),
            ("/a/b", "/a/bc", "../bc"),
        ] {
            let found = relative(Path::new(from), Path::new(to));
            assert_eq!(found, Path::new(way), "{from} to {to}");
            assert_eq!(is_outside(&found), way.starts_with(".."));
        }
    }

    #[test]
    fn names_a_directory_in_a_root_without_a_slash_at_the_end() {
        for (directory, named) in [("", "/a"), ("b/c", "/a/b/c")] {
            assert_eq!(text(&directory_in(Path::new("/a"), Path::new(directory))), named);
        }
    }

    #[test]
    fn takes_the_dots_out_of_a_path() {
        assert_eq!(normalize(Path::new("./a/../../b/./c")), Path::new("../b/c"));
        assert_eq!(normalize(Path::new("/../a")), Path::new("/a"));
    }
}
