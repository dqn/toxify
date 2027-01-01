use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::args::{Args, Spec, flag, parse, value};
use crate::batch::Batch;
use crate::bench::Command;
use crate::errors::{Error, Result};
use crate::paths::{normalize, text as path_text};
use crate::replace::{Replacement, read_replacements};
use crate::text::pattern;

/// The options that choose what to try, for `run` and `list`.
macro_rules! choosing {
    () => {
        r#"  --since <commit>     try what the files in the checkout, committed or not, add since the merge base
                       of HEAD and this commit
  --commit <commit>    try what this commit adds, or a range as <base>..<head>, in the files as they are
                       there
  --source <pathspec>  also try the files it matches that are not taken for source, such as .github or
                       helpers of tests (repeatable)
  --exclude <pathspec>[:<lines>]
                       do not try the files it matches, or these lines of a file (repeatable)
  --around             with --since or --commit, also try the other lines of each function of at most 60
                       lines that the change adds to, in JavaScript and TypeScript
  --whole-lines        only remove lines
  --sub <regex>        only try the lines without each match of this (repeatable)
  --sub-literal <text> the same, for plain text
  --to <text>          put this in place of the matches of the --sub before it; after a --sub,
                       $1 and $<name> stand for its groups
  --only <id>          try only this one, whatever the rest of its line does, and show the tests that
                       fail (repeatable; the start of the ID is enough)
  --again <file>       try only what an earlier run, whose --json output the file holds, says that the
                       command notices, such as one from before a change to the tests
  --shard <k>/<n>      only try the k-th of n parts of the lines
"#
    };
}

pub const HELP: &str = concat!(
    r#"usage: maomao run [options] [<path>[:<lines>]...] [-- <command>]

Removes each line of the source files, one at a time, runs the tests each time, and lists the lines
they still pass without. In JavaScript and TypeScript it then changes the parts of the lines the tests
need, such as a condition, an argument, or an await, one at a time, and lists the changes they still
pass with.

Without a path, it tries every JavaScript and TypeScript source file in the current directory. A path
is a directory, a file, or lines of one, such as src/a.ts:3,10-20. It counts from the current directory,
or the way a result names it, from the root of the repository. With --since or --commit, it only tries
the lines that the change adds, in the paths if there are any. Lines that hold only types are left out,
unless they are named or a change adds them.

Without a command, it runs Vitest: the tests that use the code themselves or through one other module,
and then, with what survives, every other test that uses the code. For a change that adds or edits
tests, those go first, and the ones that use the code only through several modules are left out. It
never runs a test in an e2e directory by itself. With a command, name what to try: a path, or a change.

It works on a temporary copy. The command runs in the copy, also where it names the checkout by its full
path, and must read those files, not a build of them. It first prints the Git tree of the files in the
copy to stderr, which tells what the result is for.

options:
"#,
    choosing!(),
    r#"  --timeout <seconds>  stop a run after this long, and count it as one that fails
                       (default: twice the time the command takes, plus 10)
  --budget <seconds>   stop before the runs when they would take longer, and name the shards
                       that would not
  --concurrency <n>    try this many of those that need a run of their own at once, each in a copy of
                       its own (default: 2 or 3 with Vitest, when they take long, and otherwise 1)
  --fresh              try each change in a run of its own, and start Vitest anew for each
  --far                without a command, also try what survives with the tests that use the code only
                       through several modules, when the change edits tests too
  --json               print the result as JSON
  --github             also print a notice for GitHub Actions to show at each line that is listed
  -h, --help           print this help

exit status:
  0  the tests fail without each line and with each change
  1  they pass without a line or with a change
  2  cannot tell: wrong usage, or tests that fail with every line in place"#
);

pub const LIST_HELP: &str = concat!(
    r#"usage: maomao list [options] [<path>[:<lines>]...] [-- <command>]

Shows what maomao run would try with the same arguments, and the ID of each, without running anything.

options:
"#,
    choosing!(),
    r#"  --json               print the result as JSON
  -h, --help           print this help"#
);

const CHOOSING: [Spec; 14] = [
    value("since"),
    value("commit"),
    value("source"),
    value("exclude"),
    flag("around"),
    flag("whole-lines"),
    value("sub"),
    value("sub-literal"),
    value("to"),
    value("only"),
    value("again"),
    value("shard"),
    flag("json"),
    flag("help"),
];

const RUNNING: [Spec; 6] = [value("timeout"), value("budget"), value("concurrency"), flag("fresh"), flag("far"), flag("github")];

pattern! {
    TARGET = r"^(.+):([0-9]+(?:-[0-9]+)?(?:,[0-9]+(?:-[0-9]+)?)*)$";
    SHARD = r"^([0-9]+)/([0-9]+)$";
}

/// What <path> or <path>:<lines> names.
pub struct Target {
    /// As given: it counts from the current directory, or from the root.
    pub path: String,
    /// Such as 3,10-20, or None for all of it.
    pub ranges: Option<String>,
}

impl Target {
    fn read(given: &str) -> Self {
        match TARGET.captures(given) {
            Some(found) => Self { path: found[1].to_owned(), ranges: Some(found[2].to_owned()) },
            None => Self { path: given.to_owned(), ranges: None },
        }
    }
}

/// What the arguments of `run` or `list` ask for.
pub struct Asked {
    pub args: Args,
    /// What to try, or to which the change is limited. All of the current directory if there is none.
    pub targets: Vec<Target>,
    /// What to leave out.
    pub exclude: Vec<Target>,
    pub replacements: Vec<Replacement>,
    /// The words of the command, if there is one.
    pub given: Vec<String>,
    /// In milliseconds, as all times here are.
    pub timeout: Option<f64>,
    pub budget: Option<f64>,
    pub jobs: Option<usize>,
    /// The file that `--again` names, with the IDs of what the run that wrote it noticed.
    pub again: Option<(String, HashSet<String>)>,
    pub batch: Batch,
}

impl Asked {
    /// None when they ask for the help.
    pub fn read(given: &[String], runs: bool) -> Result<Option<Self>> {
        let args = if runs { parse(&[&CHOOSING[..], &RUNNING].concat(), given)? } else { parse(&CHOOSING, given)? };
        if args.has("help") {
            return Ok(None);
        }
        let of_change: Vec<_> = args.options.iter().filter(|(name, _)| matches!(*name, "sub" | "sub-literal" | "to")).cloned().collect();
        let replacements = read_replacements(&of_change)?;
        if args.has("whole-lines") && !replacements.is_empty() {
            return Err(Error::exit("--whole-lines goes without --sub"));
        }
        let read = |names: &[String]| names.iter().map(|name| Target::read(name)).collect::<Vec<_>>();
        let (targets, exclude) = (read(&args.positionals), read(&args.all("exclude")));
        if args.has("since") && args.has("commit") {
            return Err(Error::exit("--since goes without --commit"));
        }
        let is_of_change = args.has("since") || args.has("commit");
        if args.has("around") && !is_of_change {
            return Err(Error::exit("--around goes with --since or --commit"));
        }
        if args.has("source") && !is_of_change && !targets.is_empty() && targets.iter().all(|target| target.ranges.is_some()) {
            return Err(Error::exit("--source chooses among files, not lines"));
        }
        if args.has("github") && args.has("json") {
            return Err(Error::exit("--github goes without --json"));
        }
        if args.rest.as_ref().is_some_and(Vec::is_empty) {
            return Err(Error::exit("expected a command after --"));
        }
        if let Some(command) = args.rest.as_ref().filter(|_| targets.is_empty() && !is_of_change) {
            let command = command.join(" ");
            return Err(Error::exit(format!("name what to try, as in maomao run src -- {command}, or a change with --since or --commit")));
        }
        let timeout = milliseconds("--timeout", args.get("timeout"))?;
        let budget = milliseconds("--budget", args.get("budget"))?;
        let jobs = args.get("concurrency").map(read_jobs).transpose()?;
        let again = match args.get("again") {
            Some(file) => Some((file.to_owned(), noticed_in(file)?)),
            None => None,
        };
        if again.is_some() && args.has("only") {
            return Err(Error::exit("--again goes without --only"));
        }
        let batch = read_shard(args.get("shard").unwrap_or("1/1"))?;
        let given = args.rest.clone().unwrap_or_default();
        Ok(Some(Self { args, targets, exclude, replacements, given, timeout, budget, jobs, again, batch }))
    }

    /// The pathspecs of the files to leave out.
    pub fn excluded_files(&self) -> Vec<String> {
        self.exclude.iter().filter(|target| target.ranges.is_none()).map(|target| target.path.clone()).collect()
    }

    /// Whether more than lines that are named is to be tried.
    pub fn has_whole(&self) -> bool {
        self.targets.is_empty() || self.targets.iter().any(|target| target.ranges.is_none())
    }

    /// Whether to try what a change adds.
    pub fn is_of_change(&self) -> bool {
        self.args.has("since") || self.args.has("commit")
    }

    /// The command, if there is one, for a copy of the checkout. `names` are the full paths that lead
    /// into the checkout, each with what it is, relative to the root.
    pub fn command(&self, names: &[(&Path, &Path)]) -> Option<Command> {
        if self.given.is_empty() {
            return None;
        }
        let names: Vec<(String, PathBuf)> = names.iter().map(|(name, within)| (path_text(name), within.to_path_buf())).collect();
        let words = self.given.clone();
        let words = Arc::new(move |copy: &Path| {
            let place = |within: &Path| path_text(&normalize(&copy.join(within)));
            let places: Vec<(&str, String)> = names.iter().map(|(name, within)| (name.as_str(), place(within))).collect();
            words.iter().map(|word| in_copy(word, &places)).collect()
        });
        Some(Command { words, tests: None })
    }
}

/// The number that a text is as a whole, or NaN.
fn number(text: &str) -> f64 {
    let is_plain = !text.contains(|c: char| c.is_ascii_alphabetic() && !matches!(c, 'e' | 'E'));
    text.trim().parse().ok().filter(|_| is_plain).unwrap_or(f64::NAN)
}

fn milliseconds(option: &str, seconds: Option<&str>) -> Result<Option<f64>> {
    let Some(given) = seconds else { return Ok(None) };
    match number(given) {
        seconds if seconds > 0.0 => Ok(Some(seconds * 1000.0)),
        _ => Err(Error::exit(format!("{option} takes seconds, got {given}"))),
    }
}

fn read_jobs(given: &str) -> Result<usize> {
    match number(given) {
        jobs if jobs >= 1.0 && jobs.fract() == 0.0 => Ok(jobs as usize),
        _ => Err(Error::exit(format!("--concurrency takes a whole number from 1, got {given}"))),
    }
}

fn read_shard(given: &str) -> Result<Batch> {
    let batch = SHARD.captures(given).and_then(|found| Some(Batch { k: found[1].parse().ok()?, n: found[2].parse().ok()? }));
    batch.filter(|Batch { k, n }| (1..=*n).contains(k)).ok_or_else(|| Error::exit(format!("--shard takes <k>/<n>, got {given}")))
}

/// The IDs of what an earlier run says that the command notices.
fn noticed_in(file: &str) -> Result<HashSet<String>> {
    let text = fs::read(file).map_err(|error| Error::cannot_read(file, error))?;
    let result: Value = serde_json::from_slice(&text).map_err(|error| Error::cannot_read(file, error))?;
    let lines = result["lines"].as_array().ok_or_else(|| Error::exit(format!("{file} is not a result of maomao run --json")))?;
    let is_noticed = |line: &&Value| !matches!(line["verdict"].as_str(), Some("survived" | "skipped"));
    Ok(lines.iter().filter(is_noticed).filter_map(|line| line["id"].as_str().map(str::to_owned)).collect())
}

/// `word` of a command, with each full path into the checkout replaced by that of the same place in
/// its copy.
fn in_copy(word: &str, places: &[(&str, String)]) -> String {
    let goes_on = |after: &str| after.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    let mut replaced = String::new();
    let mut rest = word;
    while let Some(first) = rest.chars().next() {
        // One of the paths can start with another: the longest that ends there is the one that is meant.
        let ends = places.iter().filter_map(|(name, copy)| Some((rest.strip_prefix(name)?, copy))).filter(|(after, _)| !goes_on(after));
        match ends.min_by_key(|(after, _)| after.len()) {
            Some((after, copy)) => {
                replaced += copy;
                rest = after;
            }
            None => {
                replaced.push(first);
                rest = &rest[first.len_utf8()..];
            }
        }
    }
    replaced
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::options_in;

    #[test]
    fn names_in_the_help_the_options_it_takes_and_no_other() {
        let named = |specs: &[Spec]| specs.iter().map(|spec| spec.name).collect();
        assert_eq!(options_in(HELP), named(&[&CHOOSING[..], &RUNNING].concat()));
        assert_eq!(options_in(LIST_HELP), named(&CHOOSING));
    }

    #[test]
    fn replaces_the_checkout_in_a_word_of_a_command() {
        for (word, replaced) in
            [("/a/b", "/c"), ("--x=/a/b/d:/a/b", "--x=/c/d:/c"), ("/a/b-old/x", "/a/b-old/x"), ("/a/b.x /a/b", "/a/b.x /c"), ("x", "x")]
        {
            assert_eq!(in_copy(word, &[("/a/b", "/c".to_owned())]), replaced);
        }
        // The real path can end with the one that a link gives, as /private/tmp does with /tmp.
        let both = |copy: &str| ["/real/a/b", "/a/b"].map(|root| (root, copy.to_owned()));
        for (word, replaced) in [
            ("/a/b/d", "/c/d"),
            ("/real/a/b/d:/a/b", "/c/d:/c"),
            ("/real/a/b-old/x /a/b", "/real/a/b-old/x /c"),
            ("/a/b.x:/real/a/b", "/a/b.x:/c"),
        ] {
            assert_eq!(in_copy(word, &both("/c")), replaced);
        }
        // The copy can be in the checkout.
        assert_eq!(in_copy("/real/a/b/d", &both("/a/b/c")), "/a/b/c/d");
        // A link can lead below the root.
        assert_eq!(in_copy("/e/x:/a/b/d/x", &[("/a/b", "/c".to_owned()), ("/e", "/c/d".to_owned())]), "/c/d/x:/c/d/x");
    }

    #[test]
    fn reads_numbers() {
        assert_eq!([number("1.5"), number("1e1"), number("20")], [1.5, 10.0, 20.0]);
        assert!(["", "x", "inf", "1s"].iter().all(|text| number(text).is_nan()));
    }
}
