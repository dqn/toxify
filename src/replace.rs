use regex::Captures;

use crate::edit::Edit;
use crate::errors::{Error, Result};
use crate::syntax::{Lines, line_at, line_starts};
use crate::text::pattern;
use crate::variants::Variant;

enum What {
    /// A regular expression of JavaScript, and what to put in place of a match, with its groups.
    Pattern(Box<regress::Regex>, String),
    Literal(String, String),
}

/// What to look for, and what to put in place of a match.
pub struct Replacement {
    /// The option that asks for it.
    pub given: String,
    what: What,
}

pattern! {
    GROUP = r"\$(?:([1-9])|<([^>]+)>|([$&]))";
    BACKSLASH = r"\\([1-9])";
}

/// Read `--sub` and `--sub-literal`, each with the `--to` right after it, in the order given.
pub fn read_replacements(options: &[(&str, String)]) -> Result<Vec<Replacement>> {
    let mut found = Vec::new();
    for (index, (name, value)) in options.iter().enumerate() {
        if *name == "to" {
            if index == 0 || options[index - 1].0 == "to" {
                return Err(Error::exit("--to goes right after a --sub or a --sub-literal"));
            }
            continue;
        }
        let to = options.get(index + 1).filter(|(next, _)| *next == "to").map(|(_, to)| to.clone()).unwrap_or_default();
        let given = format!("--{name} {value}");
        let what = if *name == "sub-literal" {
            What::Literal(value.clone(), to)
        } else {
            let pattern = regress::Regex::with_flags(value, "gm").map_err(|error| Error::exit(format!("--sub {value}: {error}")))?;
            check_groups(&given, value, &to)?;
            What::Pattern(Box::new(pattern), to)
        };
        found.push(Replacement { given, what });
    }
    Ok(found)
}

fn check_groups(given: &str, source: &str, to: &str) -> Result<()> {
    // It matches nothing, which gives a match that has the groups.
    let groups = regress::Regex::new(&format!("{source}|"))
        .ok()
        .and_then(|regex| regex.find(""))
        .ok_or_else(|| Error::exit(format!("{given} is no regex")))?;
    for reference in GROUP.captures_iter(to) {
        let is_missing = match (reference.get(1), reference.get(2)) {
            (Some(number), _) => number.as_str().parse::<usize>().is_ok_and(|number| number > groups.captures.len()),
            (_, Some(name)) => !groups.named_groups().any(|(known, _)| known == name.as_str()),
            _ => false,
        };
        if is_missing {
            return Err(Error::exit(format!("--to {to} names a group that {given} does not have: {}", &reference[0])));
        }
    }
    match BACKSLASH.captures(to) {
        Some(found) => Err(Error::exit(format!("--to {to}: write ${}, not {}, for a group", &found[1], &found[0]))),
        None => Ok(()),
    }
}

fn expand(found: &regress::Match, text: &str, to: &str) -> String {
    GROUP
        .replace_all(to, |reference: &Captures| {
            let range = match (reference.get(1), reference.get(2), &reference[0]) {
                (_, _, "$$") => return "$".to_owned(),
                (_, _, "$&") => Some(found.range()),
                (Some(number), _, _) => number.as_str().parse().ok().and_then(|number| found.group(number)),
                (_, Some(name), _) => found.named_group(name.as_str()),
                _ => None,
            };
            range.map(|range| text[range].to_owned()).unwrap_or_default()
        })
        .into_owned()
}

impl Replacement {
    /// Where each match is, and what to put in its place.
    fn matches(&self, text: &str) -> Vec<(usize, usize, String)> {
        match &self.what {
            What::Literal(from, to) => text.match_indices(from.as_str()).map(|(at, _)| (at, at + from.len(), to.clone())).collect(),
            What::Pattern(pattern, to) => {
                pattern.find_iter(text).map(|found| (found.start(), found.end(), expand(&found, text, to))).collect()
            }
        }
    }
}

/// The text with one match changed at a time. A match lies in `lines`, and can span consecutive ones.
/// The lines a match loses come back as empty ones after it, so that the others keep their numbers.
pub fn replaced(text: &str, lines: &Lines, replacement: &Replacement) -> Vec<Variant> {
    let starts = line_starts(text);
    let breaks = |code: &str| code.matches('\n').count();
    let mut variants = Vec::new();
    for (first, last) in consecutive(lines.iter().copied()) {
        let offset = starts[first - 1];
        let part = &text[offset..starts.get(last).copied().unwrap_or(text.len())];
        for (start, end, to) in replacement.matches(part) {
            let from = &part[start..end];
            if from.is_empty() || from == to {
                continue;
            }
            let padding = "\n".repeat(breaks(from).saturating_sub(breaks(&to)));
            let (start, end) = (offset + start, offset + end);
            let edit = Edit::new(start, end, format!("{to}{padding}"));
            variants.push(Variant { line: line_at(&starts, start), from: from.to_owned(), to, edit, alike: None });
        }
    }
    variants
}

/// Sorted numbers, as the first and the last of each run of consecutive ones.
pub fn consecutive(numbers: impl IntoIterator<Item = usize>) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for number in numbers {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == number => *last = number,
            _ => runs.push((number, number)),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    type Given<'a> = &'a [(&'a str, &'a str)];

    fn read(options: Given) -> Result<Vec<Replacement>> {
        read_replacements(&options.iter().map(|(name, value)| (*name, (*value).to_owned())).collect::<Vec<_>>())
    }

    fn on(text: &str, options: Given, lines: &Lines) -> Vec<Variant> {
        read(options).unwrap().iter().flat_map(|replacement| replaced(text, lines, replacement)).collect()
    }

    fn all(text: &str) -> Lines {
        (1..=text.split('\n').count()).collect()
    }

    fn changes(text: &str, options: Given, lines: &Lines) -> Vec<(usize, String, String)> {
        on(text, options, lines).into_iter().map(|one| (one.line, one.from, one.to)).collect()
    }

    fn texts(text: &str, options: Given) -> Vec<String> {
        on(text, options, &all(text)).iter().map(|one| one.edit.apply(text)).collect()
    }

    fn change(line: usize, from: &str, to: &str) -> (usize, String, String) {
        (line, from.to_owned(), to.to_owned())
    }

    #[test]
    fn removes_each_match_one_at_a_time() {
        assert_eq!(texts("a -s b -s\n", &[("sub", " -s")]), ["a b -s\n", "a -s b\n"]);
    }

    #[test]
    fn puts_the_text_of_to_in_place_of_the_sub_before_it() {
        let options = [("sub", "a"), ("to", "x"), ("sub", "b"), ("sub", "c"), ("to", "")];
        assert_eq!(changes("a b c", &options, &all("a b c")), [change(1, "a", "x"), change(1, "b", ""), change(1, "c", "")]);
    }

    #[test]
    fn fills_in_the_groups() {
        assert_eq!(texts("f(a, b)", &[("sub", r"(\w), (?<last>\w)"), ("to", "$<last>, $1")]), ["f(b, a)"]);
        assert_eq!(texts("a", &[("sub", "(a)|(b)"), ("to", "[$&$2$$]${1}")]), ["[a$]${1}"]);
    }

    #[test]
    fn takes_sub_literal_and_its_to_as_plain_text() {
        assert_eq!(texts("/^a|b$/ $1", &[("sub-literal", "^a|b$"), ("to", r"$1\1")]), [r"/$1\1/ $1"]);
    }

    #[test]
    fn takes_the_regular_expressions_of_javascript() {
        assert_eq!(texts("retries: 3 {", &[("sub", r"(?<=retries: )\d(?= )"), ("to", "0")]), ["retries: 0 {"]);
        assert_eq!(texts("a{ b]", &[("sub", "a{"), ("sub", "]")]), [" b]", "a{ b"]);
        assert_eq!(texts("aa ab", &[("sub", r"(\w)\1")]), [" ab"]);
        assert_eq!(texts("空振り 🏏", &[("sub", r"\S+"), ("to", "x")]), ["x 🏏", "空振り x"]);
    }

    #[test]
    fn matches_across_lines_and_keeps_the_numbers_of_the_lines_after_them() {
        assert_eq!(texts("if (a) {\n  b();\n}\nc();\n", &[("sub", r"if \(a\) \{\n\s*(.*)\n\}"), ("to", "$1")]), ["b();\n\n\nc();\n"]);
        assert_eq!(texts("a\nb\n", &[("sub", "^b$"), ("to", "x\ny")]), ["a\nx\ny\n"]);
    }

    #[test]
    fn keeps_to_the_given_lines() {
        let text = "a\na\nb\na\nb\n";
        assert_eq!(changes(text, &[("sub", "a")], &Lines::from([2, 4])), [change(2, "a", ""), change(4, "a", "")]);
        assert_eq!(changes(text, &[("sub", r"a\nb")], &Lines::from([2, 4, 5])), [change(4, "a\nb", "")]);
        assert!(changes(text, &[("sub", "^"), ("to", "x")], &all(text)).is_empty());
        assert!(changes(text, &[("sub", "a"), ("to", "a")], &all(text)).is_empty());
    }

    #[test]
    fn rejects_what_cannot_be_meant() {
        for (options, message) in [
            (&[("to", "x")][..], "--to goes right after a --sub or a --sub-literal"),
            (&[("sub", "a"), ("to", "x"), ("to", "y")], "--to goes right after"),
            (&[("sub", "(")], "--sub ("),
            (&[("sub", "(a)"), ("to", "$2")], "--to $2 names a group that --sub (a) does not have"),
            (&[("sub", "(?<x>a)"), ("to", "$<y>")], "names a group"),
            (&[("sub", "(a)"), ("to", r"\1")], r"write $1, not \1"),
            (&[("sub", "a"), ("to", r"\1")], r"write $1, not \1"),
        ] {
            let Err(Error::Exit(found)) = read(options) else { panic!("{options:?} is taken") };
            assert!(found.contains(message), "{found}");
        }
    }
}
