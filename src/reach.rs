use std::collections::HashMap;
use std::sync::Arc;

use crate::bench::{Probed, Reached};
use crate::trials::{Trial, address};

/// Which tests reach which trials, and how long they take, as runs that noted it tell.
pub struct Reach {
    /// Whether every run finished.
    pub is_complete: bool,
    /// The test files in which something fails without a change.
    pub failing: Vec<String>,
    /// The ones that ran and pass.
    usable: Vec<String>,
    took: HashMap<String, f64>,
    /// What each run costs besides the tests.
    startup: f64,
    /// How many test files run at the same time.
    workers: usize,
    /// How much longer a run takes than what the report of Vitest adds up to.
    scale: f64,
    reached: Vec<Reached>,
}

impl Reach {
    /// `runs` has the part of `tests` that each run was for, with what came of it, or None for one that
    /// did not finish.
    pub fn new(tests: &[String], runs: Vec<Option<(Vec<String>, Probed)>>, startup: f64, workers: usize) -> Self {
        let is_complete = runs.iter().all(Option::is_some);
        let runs: Vec<(Vec<String>, Probed)> = runs.into_iter().flatten().collect();
        let took: HashMap<String, f64> = runs.iter().flat_map(|(_, run)| run.reply.took.clone()).collect();
        let (failing, others): (Vec<String>, Vec<String>) =
            tests.iter().cloned().partition(|name| runs.iter().any(|(_, run)| run.reply.failing.contains(name)));
        let usable = others.into_iter().filter(|name| took.contains_key(name)).collect();
        let mut found = Self { is_complete, failing, usable, took, startup, workers, scale: 1.0, reached: Vec::new() };
        // The report leaves out some of what it takes to load the test files.
        found.scale = runs.iter().map(|(tests, run)| run.ms / found.cost(tests).max(1.0)).fold(1.0, f64::max);
        found.reached = runs.into_iter().map(|(_, run)| run.reached).collect();
        found
    }

    /// Whether a test reaches the trial, as far as can be told, and the tests that do.
    pub fn tests_of(&self, trial: &Arc<Trial>) -> (bool, Vec<String>) {
        let each: Option<Vec<_>> = self.reached.iter().map(|reached| reached.get(&address(trial))?.as_ref()).collect();
        let Some(each) = each else { return (true, self.usable.clone()) };
        let is_reached = each.iter().any(|names| !names.is_empty());
        (is_reached, self.usable.iter().filter(|name| each.iter().any(|names| names.contains(*name))).cloned().collect())
    }

    /// The tests that reach the trial, other than `tests`.
    pub fn others(&self, trial: &Arc<Trial>, tests: &[String]) -> Vec<String> {
        self.tests_of(trial).1.into_iter().filter(|name| !tests.contains(name)).collect()
    }

    /// About how long a run of the tests takes.
    pub fn cost(&self, names: &[String]) -> f64 {
        if names.is_empty() {
            return 0.0;
        }
        let each = || names.iter().map(|name| self.took.get(name).copied().unwrap_or(0.0));
        (self.startup + each().fold(each().sum::<f64>() / self.workers as f64, f64::max)) * self.scale
    }
}
