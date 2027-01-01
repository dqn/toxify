use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::describe::summary;
use crate::edit::Edit;
use crate::errors::{Error, Result, log};
use crate::replace::{Replacement, replaced};
use crate::syntax::{Lines, empty_lines, line_starts, parses, parses_with};
use crate::text::{group_by, is_space, trim, unindented};
use crate::variants::{Variant, variants};
use crate::vitest::Failure;

/// What happens without the line, or with the change.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// The command fails.
    #[default]
    Killed,
    /// Only the type check fails.
    Types,
    /// The command does not finish.
    Timeout,
    /// The command passes.
    Survived,
    /// It tells nothing, for a comment or a line the code does not parse or build without.
    Skipped,
}

#[derive(Clone, Debug, Serialize)]
pub struct Change {
    pub from: String,
    pub to: String,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Clone, Debug, Serialize)]
pub struct Line {
    /// Names the line, or the change, by what is written there, so that it stays when other lines move.
    pub id: String,
    pub file: String,
    pub line: usize,
    pub text: String,
    #[serde(skip_serializing_if = "is_false")]
    pub unchanged: bool,
    /// The change only moves the line there.
    #[serde(skip_serializing_if = "is_false")]
    pub moved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<Change>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Outcome {
    pub verdict: Verdict,
    /// The tests that fail, when the command is Vitest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<Vec<Failure>>,
    /// No test that imports the file runs it.
    #[serde(skip_serializing_if = "is_false")]
    pub uncovered: bool,
}

/// A line and what came of it, as `--json` prints them.
#[derive(Clone, Debug, Serialize)]
pub struct Tried {
    #[serde(flatten)]
    pub line: Line,
    #[serde(flatten)]
    pub outcome: Outcome,
}

/// A line to remove, or a change to try.
pub struct Trial {
    pub line: Line,
    /// The file as it is, and what to do to it.
    original: Arc<str>,
    pub edit: Edit,
    /// Another edit after which the code does the same.
    alike: Option<Edit>,
    /// The offset the edit starts at.
    pub at: usize,
    /// The changes to parts of the line.
    pub variants: Vec<Arc<Trial>>,
    /// The option that asks for it.
    pub given: Option<String>,
    outcome: Mutex<Outcome>,
}

impl Trial {
    fn new(line: Line, original: &Arc<str>, edit: Edit, verdict: Verdict) -> Self {
        let at = edit.first_difference(original);
        let outcome = Mutex::new(Outcome { verdict, ..Outcome::default() });
        Self { line, original: Arc::clone(original), edit, alike: None, at, variants: Vec::new(), given: None, outcome }
    }

    pub fn original(&self) -> &str {
        &self.original
    }

    /// The file without the line, or with the change.
    pub fn mutated(&self) -> String {
        self.edit.apply(&self.original)
    }

    /// The file with a change that does the same, if there is one.
    pub fn mutated_alike(&self) -> Option<String> {
        self.alike.as_ref().map(|edit| edit.apply(&self.original))
    }

    pub fn verdict(&self) -> Verdict {
        self.outcome.lock().unwrap().verdict
    }

    pub fn update(&self, change: impl FnOnce(&mut Outcome)) {
        change(&mut self.outcome.lock().unwrap());
    }

    pub fn tried(&self) -> Tried {
        Tried { line: self.line.clone(), outcome: self.outcome.lock().unwrap().clone() }
    }

    /// How often it runs the command at most.
    pub fn runs(&self) -> usize {
        usize::from(self.verdict() != Verdict::Skipped) + self.variants.len()
    }
}

/// The trials, to tell them apart by which one they are.
pub fn address(trial: &Arc<Trial>) -> usize {
    Arc::as_ptr(trial) as usize
}

/// Which lines of a file to try.
pub struct Wanted<'a> {
    pub lines: Lines,
    /// Lines that the change leaves as they are.
    pub around: Lines,
    pub moved: Option<&'a Lines>,
    pub with_variants: bool,
}

/// The lines that are not blank. The verdict of each that is not skipped is still to come. A line
/// around the change has its parts tried only if it cannot be removed.
pub fn trials_in(file: &str, text: &str, wanted: &Wanted) -> Vec<Arc<Trial>> {
    let source = Source::new(file, text);
    let is_blank = |line: usize| source.lines.get(line - 1).is_none_or(|text| trim(text).is_empty());
    let to_try: Lines = wanted.lines.union(&wanted.around).copied().filter(|line| !is_blank(*line)).collect();
    let code: Lines = to_try.difference(&source.empty).copied().collect();
    let needed = source.needed_to_parse(&code);
    let found = if wanted.with_variants { variants(file, text, &code) } else { Vec::new() };
    let mut by_line = group_by(found, |variant| variant.line);

    let trial = |line: usize| {
        let is_around = wanted.around.contains(&line);
        let is_moved = wanted.moved.is_some_and(|moved| moved.contains(&line));
        let entry = |variant: Option<&Variant>| Line { unchanged: is_around, moved: is_moved, ..source.entry(line, variant) };
        let is_skipped = !code.contains(&line) || needed.contains(&line);
        let parts = by_line.swap_remove(&line).filter(|_| !is_around || is_skipped).unwrap_or_default();
        let part = |variant: Variant| {
            let trial = Trial::new(entry(Some(&variant)), &source.text, variant.edit, Verdict::Killed);
            Arc::new(Trial { alike: variant.alike, ..trial })
        };
        let verdict = if is_skipped { Verdict::Skipped } else { Verdict::Killed };
        let whole = Trial::new(entry(None), &source.text, source.without(line), verdict);
        Arc::new(Trial { variants: parts.into_iter().map(part).collect(), ..whole })
    };
    to_try.into_iter().map(trial).collect()
}

/// The changes the replacements make to the lines that hold code.
pub fn replacements_in(file: &str, text: &str, wanted: &Lines, replacements: &[Replacement]) -> Vec<Arc<Trial>> {
    let source = Source::new(file, text);
    let is_checked = parses(file, text) == Some(true);
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for replacement in replacements {
        for variant in replaced(text, wanted, replacement) {
            if source.empty.contains(&variant.line) || !variant.edit.result(text).is_some_and(|result| seen.insert(result)) {
                continue;
            }
            let entry = source.entry(variant.line, Some(&variant));
            let is_broken = is_checked && !parses_with(file, text, &[&variant.edit])[0];
            if let Some(change) = entry.change.as_ref().filter(|_| is_broken) {
                log(format!("not tried, the file does not parse with it: {file}:{} {}", entry.line, summary(change)));
            }
            let verdict = if is_broken { Verdict::Skipped } else { Verdict::Killed };
            let given = Some(replacement.given.clone());
            found.push(Arc::new(Trial { given, ..Trial::new(entry, &source.text, variant.edit, verdict) }));
        }
    }
    found.sort_by_key(|trial| trial.line.line);
    found
}

/// A file to try things in.
struct Source<'a> {
    file: &'a str,
    text: Arc<str>,
    lines: Vec<&'a str>,
    /// The offset each line starts at.
    starts: Vec<usize>,
    /// How many lines before each have the same text.
    repeated: Vec<usize>,
    /// The lines that hold no code.
    empty: Lines,
}

impl<'a> Source<'a> {
    fn new(file: &'a str, text: &'a str) -> Self {
        let lines: Vec<&str> = text.split('\n').collect();
        let mut seen = HashMap::new();
        let repeated = lines.iter().map(|line| {
            let count = seen.entry(trim(line)).or_insert(0);
            *count += 1;
            *count - 1
        });
        Self { file, text: text.into(), starts: line_starts(text), repeated: repeated.collect(), empty: empty_lines(file, &lines), lines }
    }

    /// A line, or a change on it.
    fn entry(&self, line: usize, variant: Option<&Variant>) -> Line {
        Line {
            id: self.id(line, variant),
            file: self.file.to_owned(),
            line,
            text: trim(self.lines[line - 1]).to_owned(),
            unchanged: false,
            moved: false,
            change: variant.map(|Variant { from, to, .. }| Change { from: from.clone(), to: to.clone() }),
        }
    }

    fn id(&self, line: usize, variant: Option<&Variant>) -> String {
        let code = self.lines[line - 1];
        let repeated = self.repeated[line - 1];
        let place = match variant {
            None => serde_json::to_string(&(self.file, trim(code), repeated)),
            Some(Variant { from, to, edit, .. }) => {
                serde_json::to_string(&(self.file, trim(code), repeated, unindented(from), unindented(to), self.units_to(line, edit)))
            }
        };
        let digest = Sha256::digest(place.expect("strings and numbers are JSON"));
        digest[..4].iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// How far the first difference is from the code of the line, in UTF-16 code units, without the blanks
    /// around the line breaks in between.
    fn units_to(&self, line: usize, edit: &Edit) -> isize {
        let code = self.lines[line - 1];
        let start = self.starts[line - 1] + code.len() - code.trim_start_matches(is_space).len();
        let at = edit.first_difference(&self.text);
        let units = |text: &str| unindented(text).encode_utf16().count() as isize;
        let far = if at < start { -units(&self.text[at..start]) } else { units(&self.text[start..at]) };
        let first = |text: &str| text[at..].chars().next().filter(|c| c.len_utf16() == 2).map(|c| c.encode_utf16(&mut [0; 2])[0]);
        // Characters outside the BMP can share their first unit.
        far + isize::from(first(&self.text).is_some_and(|unit| first(&edit.apply(&self.text)) == Some(unit)))
    }

    /// Leaves a line empty, so that the others keep their numbers.
    fn without(&self, line: usize) -> Edit {
        let (start, code) = (self.starts[line - 1], self.lines[line - 1]);
        Edit::new(start, start + code.strip_suffix('\r').unwrap_or(code).len(), "")
    }

    /// Which of the lines the file does not parse without, if it parses with them.
    fn needed_to_parse(&self, lines: &Lines) -> Lines {
        if parses(self.file, &self.text) != Some(true) {
            return Lines::new();
        }
        let removals: Vec<Edit> = lines.iter().map(|line| self.without(*line)).collect();
        let parsing = parses_with(self.file, &self.text, &removals.iter().collect::<Vec<_>>());
        lines.iter().zip(parsing).filter(|(_, parses)| !parses).map(|(line, _)| *line).collect()
    }
}

/// Each line and each change by itself, whether or not the line can be removed.
pub fn each_of(trials: &[Arc<Trial>]) -> Vec<Arc<Trial>> {
    let alone = |trial: &Arc<Trial>| {
        if trial.variants.is_empty() {
            return Arc::clone(trial);
        }
        let own = Trial::new(trial.line.clone(), &trial.original, trial.edit.clone(), trial.verdict());
        Arc::new(Trial { given: trial.given.clone(), ..own })
    };
    trials
        .iter()
        .flat_map(|trial| [alone(trial)].into_iter().chain(trial.variants.iter().cloned()))
        .filter(|trial| trial.runs() > 0)
        .collect()
}

/// The ones that `ids` name, or name the start of.
pub fn chosen(trials: &[Arc<Trial>], ids: &[String], label: &str) -> Result<Vec<Arc<Trial>>> {
    let each = each_of(trials);
    let mut wanted = HashSet::new();
    for id in ids {
        if id.encode_utf16().count() < 4 {
            return Err(Error::exit(format!("--only takes 4 characters or more of an ID, got {id}")));
        }
        let found: Vec<_> = each.iter().filter(|trial| trial.line.id.starts_with(id.as_str())).collect();
        match found[..] {
            [] => return Err(Error::exit(format!("--only {id} names nothing in {label}"))),
            [one] => wanted.insert(address(one)),
            _ => return Err(Error::exit(format!("--only {id} names more than one thing in {label}"))),
        };
    }
    Ok(each.into_iter().filter(|trial| wanted.contains(&address(trial))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replace::read_replacements;

    fn texts(text: &str, sub: &str) -> Vec<String> {
        let lines = (1..=text.split('\n').count()).collect();
        replacements_in("a.ts", text, &lines, &read_replacements(&[("sub", sub.to_owned())]).unwrap())
            .iter()
            .map(|trial| trial.mutated())
            .collect()
    }

    #[test]
    fn leaves_out_a_replacement_that_changes_nothing_or_repeats_another() {
        // The empty line in place of the one that goes puts the break back.
        assert_eq!(texts("a;\nb;\n", "\\n"), [""; 0]);
        assert_eq!(texts("aa;\n", "a"), ["a;\n"]);
        assert_eq!(texts("a;\n// a\n", "a"), [";\n// a\n"]);
    }

    #[test]
    fn puts_an_empty_line_in_place_of_one_and_keeps_how_it_ends() {
        let wanted = Wanted { lines: Lines::from([1, 2, 3]), around: Lines::new(), moved: None, with_variants: false };
        let trials = trials_in("a.js", "a;\r\nif (b) {\r\n}\r\n", &wanted);
        assert_eq!(
            trials.iter().map(|trial| trial.mutated()).collect::<Vec<_>>(),
            ["\r\nif (b) {\r\n}\r\n", "a;\r\n\r\n}\r\n", "a;\r\nif (b) {\r\n\r\n"]
        );
        assert_eq!(trials.iter().map(|trial| trial.verdict()).collect::<Vec<_>>(), [Verdict::Killed, Verdict::Skipped, Verdict::Skipped]);
    }
}
