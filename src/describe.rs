use std::collections::HashMap;

use crate::github::notice;
use crate::replace::consecutive;
use crate::syntax::Lines;
use crate::text::{group_by, is_space};
use crate::trials::{Change, Line, Outcome, Trial, Tried, Verdict};

/// What to call the lines, and the changes, that were tried.
pub struct Called {
    pub whole: &'static str,
    pub changed: &'static str,
    /// Whether to sum up the lines that no test runs by file.
    pub by_file: bool,
}

/// What was tried, or nothing. Each one that was chosen is shown, and otherwise what survived.
pub fn describe(lines: &[Tried], chosen: bool, called: &Called) -> String {
    let tried: Vec<&Tried> = lines.iter().filter(|one| one.outcome.verdict != Verdict::Skipped).collect();
    if tried.is_empty() {
        return String::new();
    }
    let survived = || tried.iter().copied().filter(|one| one.outcome.verdict == Verdict::Survived);
    let mut shown = if chosen {
        tried.iter().flat_map(|one| result(one)).collect()
    } else {
        let of_change: Vec<&Tried> = survived().filter(|one| !one.line.unchanged).collect();
        let unseen = if called.by_file { lines_no_test_runs(&of_change) } else { HashMap::new() };
        let mut shown = Vec::new();
        for (file, found) in group_by(of_change, |one| &one.line.file) {
            let numbers = unseen.get(file.as_str());
            if let Some(numbers) = numbers {
                let (count, named) = (numbers.len(), ranges(numbers.iter().copied().collect()));
                shown.push(format!(" ✗ {file}:{named} (no test runs these {count} line(s))"));
            }
            shown.extend(grouped(found.into_iter().filter(|one| !numbers.is_some_and(|numbers| numbers.contains(&one.line.line))), "✗"));
        }
        shown.extend(around(survived().filter(|one| one.line.unchanged)));
        shown
    };
    if !shown.is_empty() {
        shown.push(String::new());
    }
    let (whole, changed): (Vec<&Tried>, Vec<&Tried>) = tried.iter().partition(|one| one.line.change.is_none());
    shown.extend(sum(&whole, called.whole, "needed", "not needed for the command to pass"));
    shown.extend(sum(&changed, called.changed, "noticed", "not noticed"));
    shown.join("\n") + "\n"
}

/// The lines of each file of which no test runs anything, where there are several.
fn lines_no_test_runs<'a>(survived: &[&'a Tried]) -> HashMap<&'a str, Lines> {
    let by_line = group_by(survived.iter().copied(), |one| (one.line.file.as_str(), one.line.line));
    let mut found: HashMap<&str, Lines> = HashMap::new();
    for ((file, line), _) in by_line.iter().filter(|(_, on)| on.iter().all(|one| one.outcome.uncovered)) {
        found.entry(file).or_default().insert(*line);
    }
    found.retain(|_, lines| lines.len() > 1);
    found
}

/// A notice for each line of the change that the command passes without, or with a change to.
pub fn notices(lines: &[Tried]) -> String {
    let survived = lines.iter().filter(|one| one.outcome.verdict == Verdict::Survived && !one.line.unchanged);
    let on_lines = group_by(survived, |one| (&one.line.file, one.line.line)).into_iter().map(|((file, line), found)| {
        let how: Vec<String> =
            found.iter().map(|one| one.line.change.as_ref().map_or_else(|| "without this line".to_owned(), summary)).collect();
        notice(file, line, &format!("the command passes {}", how.join(", or ")))
    });
    on_lines.collect()
}

fn sum(of: &[&Tried], what: &str, noticed: &str, not: &str) -> Option<String> {
    let count = |verdict| of.iter().filter(|one| one.outcome.verdict == verdict).count();
    let rest = [(count(Verdict::Types), "only by the type check"), (count(Verdict::Timeout), "by a run that did not finish")];
    let rest: String = rest.iter().filter(|(n, _)| *n > 0).map(|(n, how)| format!(", {n} {how}")).collect();
    let survived = count(Verdict::Survived);
    (!of.is_empty()).then(|| format!("{} {what}: {} {noticed}{rest}, {survived} {not}", of.len(), of.len() - survived))
}

const NO_TEST: &str = " (no test runs it)";

/// The changes to each line below it.
fn grouped<'a>(lines: impl IntoIterator<Item = &'a Tried>, mark: &str) -> Vec<String> {
    let tail = |one: &Tried| format!(" [{}]{}", one.line.id, if one.outcome.uncovered { NO_TEST } else { "" });
    let mut shown = Vec::new();
    for found in group_by(lines, |one| (&one.line.file, one.line.line)).into_values() {
        let Line { file, line, unchanged, moved, text, .. } = &found[0].line;
        let whole = found.iter().find(|one| one.line.change.is_none()).map(|one| tail(one)).unwrap_or_default();
        let (unchanged, moved) = (if *unchanged { " (unchanged)" } else { "" }, if *moved { " (moved)" } else { "" });
        shown.push(format!(" {mark} {file}:{line}{unchanged}{moved} {text}{whole}"));
        shown.extend(found.iter().filter_map(|one| Some(format!("     {}{}", summary(one.line.change.as_ref()?), tail(one)))));
    }
    shown
}

/// Where the lines are that the change leaves as they are.
fn around<'a>(survived: impl IntoIterator<Item = &'a Tried>) -> Option<String> {
    let mut count = 0;
    let places = group_by(survived, |one| &one.line.file).into_iter().map(|(file, lines)| {
        let mut numbers: Vec<usize> = lines.iter().map(|one| one.line.line).collect();
        numbers.sort_unstable();
        numbers.dedup();
        count += numbers.len();
        format!("{file}:{}", ranges(numbers))
    });
    let named = places.collect::<Vec<_>>().join(" ");
    (count > 0).then(|| format!(" ✗ {count} line(s) that the change leaves as they are, which --json has in full: {named}"))
}

/// Sorted numbers the way <file>:<lines> takes them.
pub fn ranges(numbers: Vec<usize>) -> String {
    let named =
        consecutive(numbers).into_iter().map(|(start, end)| if start == end { start.to_string() } else { format!("{start}-{end}") });
    named.collect::<Vec<_>>().join(",")
}

fn result(one: &Tried) -> Vec<String> {
    let Outcome { verdict, failed, .. } = &one.outcome;
    let mut shown = grouped([one], if *verdict == Verdict::Survived { "✗" } else { "✓" });
    match verdict {
        Verdict::Types => shown.push("       only the type check fails".to_owned()),
        Verdict::Timeout => shown.push("       the command does not finish".to_owned()),
        _ => {}
    }
    shown.extend(failed.iter().flatten().map(|failure| {
        let line = if failure.line > 0 { format!(":{}", failure.line) } else { String::new() };
        let name = if failure.name.is_empty() { String::new() } else { format!("{}: ", failure.name) };
        format!("       {}{line} {name}{}", failure.file, failure.message)
    }));
    shown
}

/// What there is to try.
pub fn list(trials: &[impl AsRef<Trial>]) -> String {
    let lines: Vec<Tried> =
        trials.iter().flat_map(|trial| untried(trial.as_ref())).map(|line| Tried { line, outcome: Outcome::default() }).collect();
    let changes = lines.iter().filter(|one| one.line.change.is_some()).count();
    let mut shown = grouped(&lines, "-");
    shown.extend([String::new(), format!("{} line(s) and {changes} change(s) to try", lines.len() - changes), String::new()]);
    shown.join("\n")
}

/// What a trial and its variants would try.
pub fn untried(trial: &Trial) -> Vec<Line> {
    let own = (trial.verdict() != Verdict::Skipped).then(|| trial.line.clone());
    own.into_iter().chain(trial.variants.iter().map(|variant| variant.line.clone())).collect()
}

pub fn summary(Change { from, to }: &Change) -> String {
    if to.is_empty() { format!("without `{}`", short(from)) } else { format!("with `{}` replaced by `{}`", short(from), short(to)) }
}

/// The code on one line of at most 80 characters.
pub fn short(code: &str) -> String {
    let mut line = String::new();
    for c in code.chars() {
        if !is_space(c) {
            line.push(c);
        } else if !line.ends_with(' ') {
            line.push(' ');
        }
    }
    if line.encode_utf16().count() <= 80 {
        return line;
    }
    let mut units = 0;
    let start: String = line
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units < 80
        })
        .collect();
    start + "…"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_code_to_one_line() {
        assert_eq!(short("a(\n\t b,  c\n)"), "a( b, c )");
        assert_eq!(short(&"a".repeat(80)), "a".repeat(80));
        assert_eq!(short(&"a".repeat(81)), "a".repeat(79) + "…");
        assert_eq!(short(&"🏏".repeat(41)), "🏏".repeat(39) + "…");
    }

    #[test]
    fn names_ranges_of_lines() {
        assert_eq!(ranges(vec![1, 2, 3, 5, 7, 8]), "1-3,5,7-8");
    }
}
