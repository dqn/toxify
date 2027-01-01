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

pub const HELP: &str = r#"usage: maomao [options] [<commit> | <base>..<head>] [-- <command>]
       maomao [options] <file>:<lines>... [-- <command>]
       maomao tests [options] [<commit> | <base>..<head>] [-- <vitest args>]   (see maomao tests --help)
       maomao report <log>   (sums up a log of maomao tests)

Removes each line a change adds to a source file, one at a time, runs the command each time, and
lists the lines it still passes without. In JavaScript and TypeScript it then changes the parts of
the lines the command needs, such as a condition, an argument, or an await, one at a time, and lists
the changes it still passes with.

Without a command, it runs Vitest: the tests the change adds or edits, and those that use the changed
code themselves or through one other module. When the change edits no tests, it then tries what
survives with every other test that uses the code. It never runs a test in an e2e directory by itself.

Without a commit or a range, the change is what the files in the checkout, committed or not, add
since the merge base with the default branch. With <file>:<lines>, such as src/a.ts:3,10-20, it
tries those lines of the file in the checkout, changed or not. A <file> counts from the current
directory, or the way a result names it, from the root of the repository.

It works on a temporary copy, and tries the changed files in the current directory. The command runs
in the copy, also where it names the checkout by its full path, and must read those files, not a
build of them. It first prints the Git tree of the files in the copy to stderr, which tells what the
result is for.

options:
  --since <commit>     take the merge base with this commit, not with the default branch
  --source <pathspec>  also try the changed files it matches, such as .github; it counts from the
                       root of the repository (repeatable)
  --keep <pathspec>    do not try the changed files it matches; it counts from the root of the
                       repository (repeatable)
  --skip <file>:<lines>
                       do not try these lines (repeatable)
  --around             in JavaScript and TypeScript, also try the other lines of each function of at
                       most 60 lines that the change adds to
  --whole-lines        only remove lines
  --sub <regex>        only try the lines without each match of this (repeatable)
  --sub-literal <text> the same, for plain text
  --to <text>          put this in place of the matches of the --sub before it; after a --sub,
                       $1 and $<name> stand for its groups
  --list               show what it would try, and the ID of each, without a run
  --only <id>          try only this one, whatever the rest of its line does, and show the tests that
                       fail (repeatable; the start of the ID is enough)
  --again <file>       try only what an earlier run, whose --json output the file holds, says that the
                       command notices, such as one from before a change to the tests
  --timeout <seconds>  stop a run after this long, and count it as one that fails
                       (default: twice the time the command takes, plus 10)
  --budget <seconds>   stop before the runs when they would take longer, and name the batches
                       that would not
  --batch <k>/<n>      only try the k-th of n parts of the lines
  --jobs <n>           try this many of those that need a run of their own at once, each in a copy of
                       its own (default: 2 or 3 with Vitest, when they take long, and otherwise 1)
  --fresh              try each change in a run of its own, and start Vitest anew for each
  --far                without a command, also try what survives with the tests that use the code only
                       through several modules, when the change edits tests too
  --json               print the result as JSON
  --github             also print a notice for GitHub Actions to show at each line that is listed
  -h, --help           print this help

exit status:
  0  the command fails without each line and with each change
  1  it passes without a line or with a change
  2  cannot tell: wrong usage, or a command that fails with every line in place"#;

const SPECS: &[Spec] = &[
    value("since"),
    value("source"),
    value("keep"),
    value("skip"),
    flag("around"),
    flag("whole-lines"),
    value("sub"),
    value("sub-literal"),
    value("to"),
    flag("list"),
    value("only"),
    value("again"),
    value("timeout"),
    value("budget"),
    value("batch"),
    value("jobs"),
    flag("fresh"),
    flag("far"),
    flag("json"),
    flag("github"),
    flag("help"),
];

pattern! {
    TARGET = r"^(.+):([0-9]+(?:-[0-9]+)?(?:,[0-9]+(?:-[0-9]+)?)*)$";
    BATCH = r"^([0-9]+)/([0-9]+)$";
}

/// Lines of a file, as <file>:<lines> names them.
pub struct Target {
    /// As given: it counts from the current directory, or from the root.
    pub file: String,
    /// Such as 3,10-20.
    pub ranges: String,
}

impl Target {
    fn read(given: &str) -> Option<Self> {
        TARGET.captures(given).map(|found| Self { file: found[1].to_owned(), ranges: found[2].to_owned() })
    }
}

/// What the arguments of `maomao` ask for, without a command such as `tests`.
pub struct Asked {
    pub args: Args,
    /// The commit or the range, if they name one.
    pub commits: Option<String>,
    /// The lines to try in place of those of a change.
    pub targets: Vec<Target>,
    /// The lines to leave out.
    pub skip: Vec<Target>,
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
    pub fn read(given: &[String]) -> Result<Option<Self>> {
        let args = parse(SPECS, given)?;
        if args.has("help") {
            return Ok(None);
        }
        let of_change: Vec<_> = args.options.iter().filter(|(name, _)| matches!(*name, "sub" | "sub-literal" | "to")).cloned().collect();
        let replacements = read_replacements(&of_change)?;
        if args.has("whole-lines") && !replacements.is_empty() {
            return Err(Error::exit("--whole-lines goes without --sub"));
        }
        let targets: Vec<Target> = args.positionals.iter().filter_map(|name| Target::read(name)).collect();
        if args.positionals.len() > targets.len().max(1) {
            return Err(Error::exit(format!("expected one commit or range, or lines of files, got {}", args.positionals.join(" "))));
        }
        let has_targets = !targets.is_empty();
        let commits = args.positionals.first().filter(|_| !has_targets).cloned();
        if args.has("since") && !args.positionals.is_empty() {
            return Err(Error::exit("--since goes without a commit, a range, or lines"));
        }
        if has_targets && (args.has("source") || args.has("keep")) {
            return Err(Error::exit("--source and --keep choose among changed files, not lines"));
        }
        let read_skip = |name: &String| Target::read(name).ok_or_else(|| Error::exit(format!("--skip takes <file>:<lines>, got {name}")));
        let skip = args.all("skip").iter().map(read_skip).collect::<Result<_>>()?;
        if has_targets && args.has("around") {
            return Err(Error::exit("--around goes with a change, not with lines"));
        }
        if let Some(other) = ["json", "list"].iter().find(|other| args.has("github") && args.has(other)) {
            return Err(Error::exit(format!("--github goes without --{other}")));
        }
        if args.rest.as_ref().is_some_and(Vec::is_empty) {
            return Err(Error::exit("expected a command after --"));
        }
        let timeout = milliseconds("--timeout", args.get("timeout"))?;
        let budget = milliseconds("--budget", args.get("budget"))?;
        let jobs = args.get("jobs").map(read_jobs).transpose()?;
        let again = match args.get("again") {
            Some(file) => Some((file.to_owned(), noticed_in(file)?)),
            None => None,
        };
        if again.is_some() && args.has("only") {
            return Err(Error::exit("--again goes without --only"));
        }
        let batch = read_batch(args.get("batch").unwrap_or("1/1"))?;
        let given = args.rest.clone().unwrap_or_default();
        Ok(Some(Self { args, commits, targets, skip, replacements, given, timeout, budget, jobs, again, batch }))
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
        _ => Err(Error::exit(format!("--jobs takes a whole number from 1, got {given}"))),
    }
}

fn read_batch(given: &str) -> Result<Batch> {
    let batch = BATCH.captures(given).and_then(|found| Some(Batch { k: found[1].parse().ok()?, n: found[2].parse().ok()? }));
    batch.filter(|Batch { k, n }| (1..=*n).contains(k)).ok_or_else(|| Error::exit(format!("--batch takes <k>/<n>, got {given}")))
}

/// The IDs of what an earlier run says that the command notices.
fn noticed_in(file: &str) -> Result<HashSet<String>> {
    let text = fs::read(file).map_err(|error| Error::cannot_read(file, error))?;
    let result: Value = serde_json::from_slice(&text).map_err(|error| Error::cannot_read(file, error))?;
    let lines = result["lines"].as_array().ok_or_else(|| Error::exit(format!("{file} is not a result of maomao --json")))?;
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
        assert_eq!(options_in(HELP), SPECS.iter().map(|spec| spec.name).collect());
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
