use std::path::{Path, PathBuf};
use std::{env, fs};

use crate::change::uncommitted;
use crate::errors::{Result, log};
use crate::git::{Git, forget_hook_repository};
use crate::paths::{is_outside, relative};

/// The checkout that this process is started in, which nothing here edits.
pub struct Checkout {
    pub git: Git,
    /// The current directory, by its real path.
    pub cwd: PathBuf,
    /// A directory as the shell names it through a link, and what it is, relative to the root.
    named: Option<(PathBuf, PathBuf)>,
}

impl Checkout {
    /// It has to be called while this process has one thread.
    pub fn current() -> Result<Self> {
        forget_hook_repository();
        let cwd = fs::canonicalize(env::current_dir()?)?;
        let git = Git::containing(&cwd)?;
        let named = env::var_os("PWD").and_then(|shown| named_by_shell(Path::new(&shown), &cwd, &git.root));
        Ok(Self { git, cwd, named })
    }

    /// The full paths that lead into the checkout, each with what it is, relative to the root: the root
    /// itself, and a directory as the shell names it.
    pub fn names(&self) -> Vec<(&Path, &Path)> {
        let named = self.named.as_ref().map(|(name, within)| (name.as_path(), within.as_path()));
        [(self.git.root.as_path(), Path::new(""))].into_iter().chain(named).collect()
    }

    /// The current directory, relative to the root.
    pub fn directory(&self) -> PathBuf {
        relative(&self.git.root, &self.cwd)
    }

    /// Whether a file, given relative to the root, is in the current directory.
    pub fn is_here(&self, name: &str) -> bool {
        !is_outside(&relative(&self.cwd, &self.git.root.join(name)))
    }

    /// Tell which of the files have changes that a run on a commit does not see.
    pub fn log_uncommitted<'a>(&self, names: impl IntoIterator<Item = &'a String>) -> Result<()> {
        let dirty = uncommitted(&self.git, &names.into_iter().collect::<Vec<_>>())?;
        if !dirty.is_empty() {
            log(format!("uncommitted changes are left out: {}", dirty.join(", ")));
        }
        Ok(())
    }
}

/// The topmost directory of the checkout as a shell names it that shows the current directory as
/// `shown`, with what it is, relative to the root, unless that is its real path.
fn named_by_shell(shown: &Path, cwd: &Path, root: &Path) -> Option<(PathBuf, PathBuf)> {
    if !shown.is_absolute() || fs::canonicalize(shown).ok()? != cwd {
        return None;
    }
    let inside = |dir: &Path| Some(relative(root, &fs::canonicalize(dir).ok()?)).filter(|within| !is_outside(within));
    let (dir, within) = shown.ancestors().map_while(|dir| Some((dir, inside(dir)?))).last()?;
    (dir != root.join(&within)).then(|| (dir.components().collect(), within))
}
