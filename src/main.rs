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

use crate::errors::{Error, Result, log};

fn main() {
    let given: Vec<String> = env::args_os().skip(1).map(|word| word.to_string_lossy().into_owned()).collect();
    let (help, status) = match given.first().map(String::as_str) {
        Some("lines") => (asked::HELP, lines::judge_lines(&given[1..])),
        Some("report") => (tests_added::HELP, report::print_report(&given[1..])),
        _ => (tests_added::HELP, tests_added::judge_and_log(&given, |result| status_of(result, tests_added::HELP))),
    };
    exit(status_of(&status, help));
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
