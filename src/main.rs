mod args;
mod asked;
mod attempts;
mod batch;
mod bench;
mod build_error;
mod change;
mod checkout;
mod child;
mod comparison;
mod copy;
mod declared;
mod describe;
mod describe_tests;
mod directories;
mod disk;
mod edit;
mod errors;
mod files;
mod functions;
mod git;
mod github;
mod kept_vitest;
mod leftovers;
mod lines;
mod log;
mod memory;
mod paths;
mod pool;
mod probe;
mod queue;
mod reach;
mod regex_cut;
mod related;
mod replace;
mod report;
mod store;
mod sweep;
mod switched;
mod syntax;
mod task;
mod tests_added;
mod text;
mod trials;
mod type_lines;
mod typecheck;
mod types;
mod uses;
mod variants;
mod verdict;
mod vitest;
mod watch;

use std::env;
use std::process::exit;

use signal_hook::low_level::signal_name;

use crate::errors::{Error, Result, log, only_print};

const HELP: &str = "usage: maomao <command> [options]

Finds what the tests of a project do not notice.

commands:
  run           remove each line of the code, and change parts of it, one at a time, and list what the
                tests still pass without: in the whole project, in the paths that it is given, or in
                what a change adds
  list          show what run would try, without running anything
  tests         tell which tests that a change adds or edits prove it, by failing without it
  tests report  sum up what maomao tests --log wrote

options:
  -h, --help     print this help, or that of a command, as in maomao run --help
  -v, --version  print the version";

fn main() {
    let given: Vec<String> = env::args_os().skip(1).map(|word| word.to_string_lossy().into_owned()).collect();
    let words: Vec<&str> = given.iter().map(String::as_str).collect();
    let (help, status) = match words[..] {
        ["tests", "report", ..] => (tests_added::HELP, report::print_report(&given[2..])),
        ["tests", ..] => (tests_added::HELP, tests_added::judge_and_log(&given[1..], |result| status_of(result, tests_added::HELP))),
        ["run", ..] => (asked::HELP, lines::run(&given[1..])),
        ["list", ..] => (asked::LIST_HELP, lines::print_list(&given[1..])),
        ["--help" | "-h", ..] => (HELP, only_print(HELP)),
        ["--version" | "-v", ..] => (HELP, only_print(env!("CARGO_PKG_VERSION"))),
        _ => (HELP, Err(Error::Usage(no_command(&words)))),
    };
    exit(status_of(&status, help));
}

/// What is wrong with arguments that do not start with a command.
fn no_command(words: &[&str]) -> String {
    match words.first() {
        None => "expected a command".to_owned(),
        Some(option) if option.starts_with('-') => {
            format!("Unknown option '{option}'; it can be one of a command, as in maomao run {option}")
        }
        Some(&"report") => "there is no command report; it is maomao tests report".to_owned(),
        Some(word) => format!("there is no command {word}; to try lines, run maomao run {word}"),
    }
}

/// The exit status of a run, after telling what went wrong.
fn status_of(result: &Result<i32>, help: &str) -> i32 {
    match result {
        Ok(status) => *status,
        Err(Error::Exit(message)) => {
            log(message);
            2
        }
        Err(Error::Usage(message)) => {
            log(format!("{message}\n\n{help}"));
            2
        }
        Err(Error::Interrupted(signal)) => {
            log(format!("stopped by {}", signal_name(*signal).unwrap_or("a signal")));
            128 + signal
        }
    }
}
