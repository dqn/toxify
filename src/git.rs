use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::LazyLock;

use crate::child::spawn;
use crate::errors::{Error, Result};

/// The program to run. Apple's /usr/bin/git looks for the one it starts each time, which takes as long as
/// a small command does, so this looks for it once.
static PROGRAM: LazyLock<PathBuf> = LazyLock::new(|| {
    let named = PathBuf::from("git");
    let path = env::var_os("PATH").unwrap_or_default();
    let first = env::split_paths(&path).map(|dir| dir.join("git")).find(|file| file.is_file());
    if !cfg!(target_os = "macos") || first.as_deref() != Some(Path::new("/usr/bin/git")) {
        return named;
    }
    let chosen = env::var_os("DEVELOPER_DIR").map(PathBuf::from).or_else(|| fs::read_link("/var/db/xcode_select_link").ok());
    chosen.map(|dir| dir.join("usr/bin/git")).filter(|file| file.is_file()).unwrap_or(named)
});

#[derive(Clone)]
pub struct Git {
    /// Where its commands run: the root of a work tree.
    pub root: PathBuf,
    env: Vec<(&'static str, String)>,
}

impl Git {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self::with_env(root, Vec::new())
    }

    pub fn with_env(root: impl Into<PathBuf>, env: Vec<(&'static str, String)>) -> Self {
        Self { root: root.into(), env }
    }

    /// The same, with its commands run in a directory of the work tree.
    pub fn within(&self, directory: &Path) -> Self {
        Self { root: self.root.join(directory), env: self.env.clone() }
    }

    pub fn containing(directory: &Path) -> Result<Self> {
        Ok(Self::new(Self::new(directory).run(&["rev-parse", "--show-toplevel"])?.trim_end_matches('\n')))
    }

    fn output(&self, args: &[&str], input: Option<&str>) -> Result<Output> {
        let mut command = Command::new(&*PROGRAM);
        command.args(args).current_dir(&self.root).envs(self.env.iter().map(|(name, value)| (name, value)));
        command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = spawn(&mut command).map_err(|error| Error::exit(format!("git {} failed: {error}", subcommand(args))))?;
        if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
            // One that fails closes its input, and tells why by its status.
            let _ = stdin.write_all(input.as_bytes());
        }
        Ok(child.wait_with_output()?)
    }

    pub fn attempt(&self, args: &[&str]) -> Option<String> {
        let output = self.output(args, None).ok()?;
        output.status.success().then(|| text(&output.stdout))
    }

    pub fn run(&self, args: &[&str]) -> Result<String> {
        self.run_on(args, None)
    }

    pub fn run_on(&self, args: &[&str], input: Option<&str>) -> Result<String> {
        let output = self.output(args, input)?;
        if !output.status.success() {
            return Err(Error::exit(format!("git {} failed: {}", subcommand(args), text(&output.stderr).trim())));
        }
        Ok(text(&output.stdout))
    }

    /// The names a command prints with `-z`.
    pub fn names(&self, args: &[&str]) -> Result<Vec<String>> {
        Ok(names(&self.run(args)?))
    }
}

pub fn names(output: &str) -> Vec<String> {
    output.split('\0').filter(|name| !name.is_empty()).map(str::to_owned).collect()
}

/// The subcommand among the arguments, which options of Git itself can come before.
fn subcommand<'a>(args: &[&'a str]) -> &'a str {
    let before = [""].into_iter().chain(args.iter().copied());
    let is_own = |(word, before): &(&&str, &str)| !word.starts_with('-') && !matches!(*before, "-c" | "--git-dir");
    args.iter().zip(before).find(is_own).map_or("", |(word, _)| word)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Forget the repository Git names to the hooks it runs, which every Git command would act on. It has
/// to be called while this process has one thread.
pub fn forget_hook_repository() {
    if !env::vars_os().any(|(name, _)| name.to_string_lossy().starts_with("GIT_")) {
        return;
    }
    let output = Command::new(&*PROGRAM).args(["rev-parse", "--local-env-vars"]).output();
    for name in output.map(|output| text(&output.stdout)).unwrap_or_default().lines() {
        // SAFETY: no other thread reads the environment.
        unsafe { env::remove_var(name) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_subcommand_that_fails() {
        let dir = tempfile::tempdir().unwrap();
        let git = Git::new(dir.path());
        for options in [&[][..], &["--literal-pathspecs"], &["-c", "core.quotePath=false", "--git-dir", ".", "--literal-pathspecs"]] {
            let Err(Error::Exit(message)) = git.run(&[options, &["ls-tree", "no-such-commit"]].concat()) else {
                panic!("git {options:?} ls-tree passes");
            };
            assert!(message.starts_with("git ls-tree failed: "), "{message}");
        }
    }
}
