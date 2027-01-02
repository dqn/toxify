use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::child::{Answer, Env, Limits, Runner, Started};
use crate::errors::Result;
use crate::paths::{name_in, node, text};
use crate::sweep::{Plan, Spread};
use crate::text::{first_line, pattern};
use crate::vitest::{Failure, ListedTest, Names, by_file, in_order, is_vitest, reporting_to};

const PROGRAM: &str = include_str!("vitest_process.mjs");

#[derive(Serialize)]
struct OpenRequest<'a> {
    modules: Option<&'a Path>,
}

/// The changed files, and the test files to run in place of those the arguments name.
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRequest {
    pub changed: Vec<String>,
    /// Files that were written too, but that are what they were when this Vitest started.
    pub restored: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tests: Option<Vec<String>>,
    pub every_failure: bool,
    /// How many test files to run at the same time at most.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workers: Option<usize>,
}

/// Asks for the test files that import any of the files, among one part of all test files.
#[derive(Serialize)]
struct RelatedRequest {
    related: Vec<String>,
    /// Which part, and how many there are.
    part: (usize, usize),
}

/// How the workers go about a run with one change after another.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    /// How many test files to run at the same time at most.
    pub workers: usize,
    /// How long a test file may take with a change on, in milliseconds, or 0 to go by what it took.
    pub patience: usize,
    /// How long the longest of the files takes without a change then, in milliseconds.
    pub usual: usize,
    /// Whether those that have nothing left to do may join others on their test files.
    pub helps: bool,
}

/// Asks to run the tests with one change after another turned on, by a runner of its own.
#[derive(Serialize)]
struct SweepRequest {
    changed: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tests: Option<Vec<String>>,
    sweep: PathBuf,
    plan: PathBuf,
    log: PathBuf,
    /// How many test files to run at the same time at most.
    workers: usize,
    /// How long a test file may take with a change on, in milliseconds, or 0 to go by what it took.
    patience: usize,
    usual: usize,
    /// The test files whose tests many workers share, and how many workers that can be for each.
    spread: Vec<String>,
    copies: usize,
    /// Whether tests that wait for other processes run at the same time, here or in another copy.
    waits: bool,
    /// Whether each worker loads the test files again and again.
    reloads: bool,
    /// Whether workers that have nothing left to do may join others on their test files.
    helps: bool,
    /// Where the workers note what they take.
    claims: PathBuf,
}

#[derive(Serialize)]
struct ReadsRequest<'a> {
    reads: PathBuf,
    texts: &'a [String],
}

#[derive(Serialize)]
struct PutRequest<'a> {
    put: PathBuf,
    /// Each with where to write what comes of it.
    texts: &'a [(PathBuf, String)],
}

#[derive(Serialize)]
struct AlikeRequest<'a> {
    alike: PathBuf,
    text: &'a str,
    texts: &'a [String],
}

#[derive(Deserialize)]
struct SweepReply {
    /// None when this Vitest cannot run them that way.
    tests: Option<Vec<String>>,
    #[serde(default)]
    repeats: bool,
    #[serde(default)]
    outdated: bool,
}

/// What came of such a run.
pub struct Sweep {
    /// The test files that were to run.
    pub tests: Vec<String>,
    /// Whether nothing but the test files can have loaded the changed files, apart from what notes that it runs them.
    pub repeats: bool,
    /// Whether nothing ran, as the global setup did with other code. Only a new one runs it again.
    pub is_outdated: bool,
}

/// Asks for the file of each module, given with a file that asks for it.
#[derive(Serialize)]
struct ResolveRequest {
    resolve: Vec<(String, String)>,
}

/// Asks which of the files are test files.
#[derive(Serialize)]
struct AmongRequest {
    among: Vec<String>,
}

#[derive(Deserialize)]
struct Files<T> {
    files: Option<Vec<T>>,
}

/// Asks for the names of the tests in the files.
#[derive(Serialize)]
struct ListRequest {
    changed: Vec<String>,
    list: Vec<String>,
}

#[derive(Deserialize)]
struct Listed {
    names: Option<Vec<ListedTest>>,
}

#[derive(Debug, Deserialize)]
pub struct Reply {
    pub passed: bool,
    /// The test files that ran, with how long each took in milliseconds, and those in which anything failed.
    pub took: HashMap<String, f64>,
    pub failing: Vec<String>,
    pub failed: Vec<Failure>,
    /// The tests that did not run because a hook failed before them, each with what the hook said.
    pub stopped: Vec<Failure>,
    /// How many tests were not skipped.
    pub ran: usize,
    /// Whether nothing but the test files can have loaded the changed files, which a new Vitest does again.
    pub repeats: bool,
    /// Whether Vite made of a changed file what it had made of it before the change.
    pub hidden: bool,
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

/// What makes a Node take less memory, and hardly longer: otherwise, it lets its heap grow far beyond what
/// is in use before it looks for what is not. Its workers get the same and more.
const SMALL: [&str; 3] = ["--max-semi-space-size=4", "--initial-old-space-size=16", "--heap-growing-percent=40"];

/// What to start a Vitest with.
pub struct Start<'a> {
    pub root: &'a Path,
    /// Where to run, in the root.
    pub cwd: &'a Path,
    /// A directory with the same Vitest, which it loads from there while the root is not complete.
    pub like: &'a Path,
    pub env: &'a Env,
    /// A file for the JSON report of each run, which then has to name the test files.
    pub report: Option<&'a Path>,
    pub args: &'a [String],
}

impl KeptVitest {
    /// It loads Vitest, and waits with the rest until the files are there.
    pub fn load(runner: &Runner, start: &Start) -> Result<Self> {
        let Start { root, cwd, like, env, report, args } = start;
        let program = root.join(".git/maomao-vitest.mjs");
        fs::write(&program, PROGRAM)?;
        let own = [text(&program), text(like), report.map(text).unwrap_or_default()];
        let args: Vec<String> = SMALL.map(str::to_owned).into_iter().chain(own).chain(args.iter().cloned()).collect();
        Ok(Self { process: runner.start(node()?.as_os_str(), &args, cwd, env)?, root: (*root).to_owned() })
    }

    /// The files are there. What it makes of them can stay in the directory `modules` for later ones.
    pub fn open(&self, modules: Option<&Path>) {
        self.process.send(&OpenRequest { modules });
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
            restored: self.absolute(&request.restored),
            tests: request.tests.as_deref().map(|tests| self.absolute(tests)),
            ..*request
        };
        let reply: Reply = match self.process.ask(&request, limits)? {
            Answer::Reply(reply) => reply,
            Answer::Timeout => return Ok(Answer::Timeout),
            Answer::Ended => return Ok(Answer::Ended),
        };
        let root = text(&self.root);
        let named = |one: Failure| Failure { file: name_in(&self.root, &one.file), message: first_line(&one.message, &root), ..one };
        Ok(Answer::Reply(Reply {
            took: reply.took.into_iter().map(|(name, ms)| (name_in(&self.root, &name), ms)).collect(),
            failing: self.relative(&reply.failing),
            failed: in_order(reply.failed.into_iter().map(named).collect()),
            stopped: reply.stopped.into_iter().map(named).collect(),
            ..reply
        }))
    }

    /// Run the tests with one change after another turned on, as the files of the plan tell. None when
    /// this Vitest cannot run them that way.
    pub fn sweep(
        &self,
        changed: &[String],
        tests: Option<&[String]>,
        plan: &Plan,
        pace: &Pace,
        spread: Option<&Spread>,
        limits: Limits,
    ) -> Result<Answer<Option<Sweep>>> {
        let request = SweepRequest {
            changed: self.absolute(changed),
            tests: tests.map(|tests| self.absolute(tests)),
            sweep: plan.runner.clone(),
            plan: plan.plan.clone(),
            log: plan.log().to_owned(),
            workers: pace.workers,
            patience: pace.patience,
            usual: pace.usual,
            helps: pace.helps,
            spread: spread.map_or_else(Vec::new, |spread| self.absolute(&spread.names)),
            copies: spread.map_or(0, Spread::most),
            waits: spread.is_some() || plan.is_shared,
            reloads: plan.reloads.get(),
            claims: plan.claims.clone(),
        };
        Ok(match self.process.ask::<SweepReply>(&request, limits)? {
            Answer::Reply(SweepReply { tests, repeats, outdated }) => {
                Answer::Reply(tests.map(|tests| Sweep { tests: self.relative(&tests), repeats, is_outdated: outdated }))
            }
            Answer::Timeout => Answer::Timeout,
            Answer::Ended => Answer::Ended,
        })
    }

    /// The file of each module, given with a file that asks for it, where that is one of the repository.
    /// None when it cannot tell.
    pub fn resolve(&self, modules: &[(String, String)]) -> Result<Option<Vec<Option<String>>>> {
        let absolute = |(name, from): &(String, String)| (name.clone(), text(&self.root.join(from)));
        let request = ResolveRequest { resolve: modules.iter().map(absolute).collect() };
        Ok(match self.process.ask::<Files<Option<String>>>(&request, Limits::default())? {
            Answer::Reply(Files { files: Some(files) }) => {
                Some(files.into_iter().map(|file| Some(name_in(&self.root, &file?)).filter(|name| !name.starts_with(".."))).collect())
            }
            _ => None,
        })
    }

    /// Whether Vite can read each text as that of the file, which it may not where the parser here does.
    pub fn reads(&self, file: &str, texts: &[String]) -> Result<Vec<bool>> {
        let request = ReadsRequest { reads: self.root.join(file), texts };
        Ok(match self.process.ask::<Vec<bool>>(&request, Limits::default())? {
            Answer::Reply(reads) => reads,
            _ => vec![true; texts.len()],
        })
    }

    /// Write what the workers get to run of each text as that of the file. Tells which of them it could write.
    pub fn put(&self, file: &str, texts: &[(PathBuf, String)]) -> Result<Vec<bool>> {
        let request = PutRequest { put: self.root.join(file), texts };
        Ok(match self.process.ask::<Vec<bool>>(&request, Limits::default())? {
            Answer::Reply(can_load) => can_load,
            _ => vec![false; texts.len()],
        })
    }

    /// Whether what runs of each text of a file is the same as of `text`, as with other types.
    pub fn alike(&self, file: &str, text: &str, texts: &[String]) -> Result<Vec<bool>> {
        let request = AlikeRequest { alike: self.root.join(file), text, texts };
        Ok(match self.process.ask::<Vec<bool>>(&request, Limits::default())? {
            Answer::Reply(alike) => alike,
            _ => vec![false; texts.len()],
        })
    }

    /// The test files among the files, or None when every test loads one of them.
    pub fn tests_among(&self, files: &[String]) -> Result<Option<Vec<String>>> {
        let request = AmongRequest { among: self.absolute(files) };
        Ok(match self.process.ask::<Files<String>>(&request, Limits::default())? {
            Answer::Reply(Files { files: Some(files) }) => Some(self.relative(&files)),
            _ => None,
        })
    }

    /// The test files that import any of the files, themselves or through others, among those of a part,
    /// which is given by its index and how many parts there are.
    pub fn related(&self, files: &[String], part: (usize, usize)) -> Result<Option<Vec<String>>> {
        let request = RelatedRequest { related: self.absolute(files), part };
        Ok(match self.process.ask::<Vec<String>>(&request, Limits::default())? {
            Answer::Reply(names) => Some(self.relative(&names)),
            _ => None,
        })
    }

    /// The names of the tests in the files, some of which changed, without running any. None when it
    /// cannot tell.
    pub fn list(&self, changed: &[String], files: &[String]) -> Result<Option<Names>> {
        let request = ListRequest { changed: self.absolute(changed), list: self.absolute(files) };
        Ok(match self.process.ask::<Listed>(&request, Limits::default())? {
            Answer::Reply(Listed { names: Some(names) }) => Some(by_file(&self.root, names)),
            _ => None,
        })
    }

    pub fn close(&self) {
        self.process.end(&"close", CLOSING);
    }
}

impl Drop for KeptVitest {
    fn drop(&mut self) {
        self.process.stop();
    }
}
