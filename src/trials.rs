use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::describe::summary;
use crate::edit::Edit;
use crate::errors::{Error, Result, log};
use crate::replace::{Replacement, replaced};
use crate::syntax::{Lines, empty_lines, line_starts, parses, parses_with};
use crate::text::{group_by, is_space, trim};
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
    edit: Edit,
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
        Self { line, original: Arc::clone(original), edit, at, variants: Vec::new(), given: None, outcome }
    }

    /// The file without the line, or with the change.
    pub fn mutated(&self) -> String {
        self.edit.apply(&self.original)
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
    let all: Vec<&str> = text.split('\n').collect();
    let empty = empty_lines(file, &all);
    let original: Arc<str> = text.into();
    let named = Names::new(file, text);
    let to_try: Lines =
        wanted.lines.union(&wanted.around).copied().filter(|line| all.get(line - 1).is_some_and(|text| !trim(text).is_empty())).collect();
    let code: Lines = to_try.difference(&empty).copied().collect();
    let found = if wanted.with_variants { variants(file, text, &code) } else { Vec::new() };
    let mut by_line = group_by(found, |variant| variant.line);

    let removals: HashMap<usize, Edit> = code.iter().map(|line| (*line, without(&all, &named.starts, *line))).collect();
    let checked: Vec<usize> = if parses(file, text) == Some(true) { code.iter().copied().collect() } else { Vec::new() };
    let parsing = parses_with(file, text, &checked.iter().map(|line| &removals[line]).collect::<Vec<_>>());
    let needed: HashSet<usize> = checked.into_iter().zip(parsing).filter(|(_, parses)| !parses).map(|(line, _)| line).collect();

    let trial = |line: usize| {
        let is_around = wanted.around.contains(&line);
        let entry = |change: Option<(&Variant, Change)>| Line {
            id: named.id(line, change.as_ref().map(|(variant, _)| *variant)),
            file: file.to_owned(),
            line,
            text: trim(all[line - 1]).to_owned(),
            unchanged: is_around,
            moved: wanted.moved.is_some_and(|moved| moved.contains(&line)),
            change: change.map(|(_, change)| change),
        };
        let is_skipped = !code.contains(&line) || needed.contains(&line);
        let parts = by_line.swap_remove(&line).filter(|_| !is_around || is_skipped).unwrap_or_default();
        let part = |variant: Variant| {
            let change = Change { from: variant.from.clone(), to: variant.to.clone() };
            Arc::new(Trial::new(entry(Some((&variant, change))), &original, variant.edit, Verdict::Killed))
        };
        let edit = removals.get(&line).cloned().unwrap_or_else(|| without(&all, &named.starts, line));
        let mut trial = Trial::new(entry(None), &original, edit, if is_skipped { Verdict::Skipped } else { Verdict::Killed });
        trial.variants = parts.into_iter().map(part).collect();
        Arc::new(trial)
    };
    to_try.iter().copied().map(trial).collect()
}

/// The changes the replacements make to the lines that hold code.
pub fn replacements_in(file: &str, text: &str, wanted: &Lines, replacements: &[Replacement]) -> Vec<Arc<Trial>> {
    let all: Vec<&str> = text.split('\n').collect();
    let empty = empty_lines(file, &all);
    let original: Arc<str> = text.into();
    let named = Names::new(file, text);
    let is_checked = parses(file, text) == Some(true);
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for replacement in replacements {
        for variant in replaced(text, wanted, replacement) {
            let line = variant.line;
            if empty.contains(&line) || !variant.edit.result(text).is_some_and(|result| seen.insert(result)) {
                continue;
            }
            let id = named.id(line, Some(&variant));
            let change = Change { from: variant.from, to: variant.to };
            let is_broken = is_checked && !parses_with(file, text, &[&variant.edit])[0];
            if is_broken {
                log(format!("not tried, the file does not parse with it: {file}:{line} {}", summary(&change)));
            }
            let entry = Line {
                id,
                file: file.to_owned(),
                line,
                text: trim(all[line - 1]).to_owned(),
                unchanged: false,
                moved: false,
                change: Some(change),
            };
            let mut trial = Trial::new(entry, &original, variant.edit, if is_broken { Verdict::Skipped } else { Verdict::Killed });
            trial.given = Some(replacement.given.clone());
            found.push(Arc::new(trial));
        }
    }
    found.sort_by_key(|trial| trial.line.line);
    found
}

/// Gives the ID of the removal of a line, or of a change on it.
struct Names<'a> {
    file: &'a str,
    text: &'a str,
    all: Vec<&'a str>,
    starts: Vec<usize>,
    /// How many lines before each have the same text.
    repeated: Vec<usize>,
}

impl<'a> Names<'a> {
    fn new(file: &'a str, text: &'a str) -> Self {
        let all: Vec<&str> = text.split('\n').collect();
        let mut seen = HashMap::new();
        let repeated = all.iter().map(|line| {
            let count = seen.entry(trim(line)).or_insert(0);
            *count += 1;
            *count - 1
        });
        Self { file, text, repeated: repeated.collect(), starts: line_starts(text), all }
    }

    fn id(&self, line: usize, variant: Option<&Variant>) -> String {
        let code = self.all[line - 1];
        let repeated = self.repeated[line - 1];
        let place = match variant {
            None => serde_json::to_string(&(self.file, trim(code), repeated)),
            Some(Variant { from, to, edit, .. }) => {
                let indent = code.chars().take_while(|c| is_space(*c)).count() as isize;
                serde_json::to_string(&(self.file, trim(code), repeated, from, to, self.units_to(line, edit) - indent))
            }
        };
        let digest = Sha256::digest(place.expect("strings and numbers are JSON"));
        digest[..4].iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// How far the first difference is from the start of the line, in UTF-16 code units.
    fn units_to(&self, line: usize, edit: &Edit) -> isize {
        let (start, at) = (self.starts[line - 1], edit.first_difference(self.text));
        let units = |text: &str| text.encode_utf16().count() as isize;
        let far = if at < start { -units(&self.text[at..start]) } else { units(&self.text[start..at]) };
        let first = |text: &str| text[at..].chars().next().filter(|c| c.len_utf16() == 2).map(|c| c.encode_utf16(&mut [0; 2])[0]);
        // Characters outside the BMP can share their first unit.
        far + isize::from(first(self.text).is_some_and(|unit| first(&edit.apply(self.text)) == Some(unit)))
    }
}

/// Each line and each change by itself, whether or not the line can be removed.
pub fn each_of(trials: &[Arc<Trial>]) -> Vec<Arc<Trial>> {
    let alone = |trial: &Arc<Trial>| {
        if trial.variants.is_empty() {
            return Arc::clone(trial);
        }
        let mut own = Trial::new(trial.line.clone(), &trial.original, trial.edit.clone(), trial.verdict());
        own.given.clone_from(&trial.given);
        Arc::new(own)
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

/// Leaves a line empty, so that the others keep their numbers.
fn without(all: &[&str], starts: &[usize], line: usize) -> Edit {
    let (start, code) = (starts[line - 1], all[line - 1]);
    Edit::new(start, start + code.strip_suffix('\r').unwrap_or(code).len(), "")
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
