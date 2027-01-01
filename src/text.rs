//! Text the way JavaScript takes it, where results and IDs depend on it.

use std::hash::Hash;

use indexmap::{IndexMap, IndexSet};

pub fn is_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
            | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

pub fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// Code without the blanks around its line breaks, which change with the indentation.
pub fn unindented(code: &str) -> String {
    let mut lines: Vec<&str> = code.split('\n').collect();
    let last = lines.len() - 1;
    lines[..last].iter_mut().for_each(|line| *line = line.trim_end_matches(is_space));
    lines[1..].iter_mut().for_each(|line| *line = line.trim_start_matches(is_space));
    lines.join("\n")
}

/// The first line of a message, without the directory its paths start with.
pub fn first_line(text: &str, root: &str) -> String {
    let line = trim(text).split('\n').next().unwrap_or_default();
    line.replace(&format!("{root}/"), "")
}

/// The last 20 lines.
pub fn tail(text: &str) -> String {
    let lines: Vec<&str> = trim(text).split('\n').collect();
    lines[lines.len().saturating_sub(20)..].join("\n")
}

/// The items by key, both in the order they come in.
pub fn group_by<K: Hash + Eq, T>(items: impl IntoIterator<Item = T>, key: impl Fn(&T) -> K) -> IndexMap<K, Vec<T>> {
    let mut groups: IndexMap<K, Vec<T>> = IndexMap::new();
    for item in items {
        groups.entry(key(&item)).or_default().push(item);
    }
    groups
}

/// The names, each once, in the order they come in.
pub fn distinct<'a>(names: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    names.into_iter().collect::<IndexSet<_>>().into_iter().cloned().collect()
}

/// A pattern that is compiled when it is first used.
macro_rules! pattern {
    ($($name:ident = $source:expr;)*) => {
        $(static $name: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new($source).unwrap());)*
    };
}
pub(crate) use pattern;
