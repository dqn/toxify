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
    /// The root as the shell names it, where that is through a link.
    named: Option<PathBuf>,
}

impl Checkout {
    /// It has to be called while this process has one thread.
    pub fn current() -> Result<Self> {
        forget_hook_repository();
        let cwd = fs::canonicalize(env::current_dir()?)?;
        let git = Git::containing(&cwd)?;
        let named = env::var_os("PWD").and_then(|shown| named_root(Path::new(&shown), &cwd, &git.root));
        Ok(Self { git, cwd, named })
    }

    /// The full paths of the root: the real one, and the one the shell names it by.
    pub fn roots(&self) -> Vec<&Path> {
        [Some(self.git.root.as_path()), self.named.as_deref()].into_iter().flatten().collect()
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

/// The root as a shell names it that shows the current directory as `shown`, unless that is its real path.
fn named_root(shown: &Path, cwd: &Path, root: &Path) -> Option<PathBuf> {
    let leads_to = |path: &Path, real: &Path| fs::canonicalize(path).is_ok_and(|found| found == real);
    if !shown.is_absolute() || !leads_to(shown, cwd) {
        return None;
    }
    shown.ancestors().find(|dir| leads_to(dir, root)).filter(|dir| *dir != root).map(|dir| dir.components().collect())
}
