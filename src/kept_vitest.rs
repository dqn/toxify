use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::child::{Answer, Env, Limits, Runner, Started};
use crate::errors::Result;
use crate::paths::{name_in, node, text};
use crate::text::{first_line, pattern};
use crate::vitest::{Failure, in_order, is_vitest, reporting_to};

const PROGRAM: &str = include_str!("vitest_process.mjs");

/// The changed files, and the test files to run in place of those the arguments name.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRequest {
    pub changed: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tests: Option<Vec<String>>,
    pub every_failure: bool,
}

/// Asks for the test files that import any of the files.
#[derive(Serialize)]
struct RelatedRequest {
    related: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct Reply {
    pub passed: bool,
    /// The test files that ran, with how long each took in milliseconds, and those in which anything failed.
    pub took: HashMap<String, f64>,
    pub failing: Vec<String>,
    pub failed: Vec<Failure>,
    /// How many tests were not skipped.
    pub ran: usize,
    /// Whether nothing but the test files can have loaded the changed files, which a new Vitest does again.
    pub repeats: bool,
}

pattern! {
    // Subcommands that do something other than run tests once.
    OTHER = r"^(watch|dev|bench|list|init|doctor)$";
    STARTER = r"^(|node|npx|yarn|pnpm|pnpm exec)$";
}

/// How long it may take to end what the global setup of the tests started.
const CLOSING: Duration = Duration::from_secs(10);

/// The arguments a command gives to the Vitest of the current directory, or None for another command.
pub fn vitest_arguments(command: &[String]) -> Option<Vec<String>> {
    let at = command.iter().position(|word| is_vitest(word))?;
    reporting_to("", command)?;
    let args = &command[at + 1..];
    let is_run = STARTER.is_match(&command[..at].join(" ")) && !args.first().is_some_and(|word| OTHER.is_match(word));
    is_run.then(|| args.to_vec())
}

/// A Vitest that stays between runs, which saves the start of one for each. It runs the test files in
/// new processes or threads each time, so what stays is the config, the global setup, and the
/// transformed files that did not change. File names, given and returned, are relative to the root,
/// which is a copy.
pub struct KeptVitest {
    process: Started,
    root: PathBuf,
}

impl KeptVitest {
    pub fn new(runner: &Runner, root: &Path, cwd: &Path, env: &Env, args: &[String]) -> Result<Self> {
        let program = root.join(".git/karaburi-vitest.mjs");
        fs::write(&program, PROGRAM)?;
        let args: Vec<String> = [text(&program)].into_iter().chain(args.iter().cloned()).collect();
        Ok(Self { process: runner.start(node()?.as_os_str(), &args, cwd, env)?, root: root.to_owned() })
    }

    fn absolute(&self, names: &[String]) -> Vec<String> {
        names.iter().map(|name| text(&self.root.join(name))).collect()
    }

    fn relative(&self, names: &[String]) -> Vec<String> {
        names.iter().map(|name| name_in(&self.root, name)).collect()
    }

    /// Run the tests. It ends when it cannot run them.
    pub fn run(&self, request: &RunRequest, limits: Limits) -> Result<Answer<Reply>> {
        let request = RunRequest {
            changed: self.absolute(&request.changed),
            tests: request.tests.as_deref().map(|tests| self.absolute(tests)),
            ..*request
        };
        let reply: Reply = match self.process.ask(&request, limits)? {
            Answer::Reply(reply) => reply,
            Answer::Timeout => return Ok(Answer::Timeout),
            Answer::Ended => return Ok(Answer::Ended),
        };
        let root = text(&self.root);
        let failed = reply.failed.into_iter().map(|one| Failure {
            file: name_in(&self.root, &one.file),
            message: first_line(&one.message, &root),
            ..one
        });
        Ok(Answer::Reply(Reply {
            took: reply.took.into_iter().map(|(name, ms)| (name_in(&self.root, &name), ms)).collect(),
            failing: self.relative(&reply.failing),
            failed: in_order(failed.collect()),
            ..reply
        }))
    }

    /// The test files that import any of the files, themselves or through others.
    pub fn related(&self, files: &[String]) -> Result<Option<Vec<String>>> {
        let request = RelatedRequest { related: self.absolute(files) };
        Ok(match self.process.ask::<Vec<String>>(&request, Limits::default())? {
            Answer::Reply(names) => Some(self.relative(&names)),
            _ => None,
        })
    }

    pub fn close(&self) {
        self.process.end(&"close", CLOSING);
    }
}
