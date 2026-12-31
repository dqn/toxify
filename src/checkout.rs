use std::path::PathBuf;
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
}

impl Checkout {
    /// It has to be called while this process has one thread.
    pub fn current() -> Result<Self> {
        forget_hook_repository();
        let cwd = fs::canonicalize(env::current_dir()?)?;
        Ok(Self { git: Git::containing(&cwd)?, cwd })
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
