//! Text the way JavaScript takes it, where results and IDs depend on it.

use std::borrow::Cow;
use std::hash::Hash;

use indexmap::{IndexMap, IndexSet};
use regex::bytes::Captures;
use serde::de::DeserializeOwned;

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

/// Read JSON that JavaScript wrote, where a string can have one half of a character without the other.
pub fn from_json<T: DeserializeOwned>(json: &[u8]) -> serde_json::Result<T> {
    serde_json::from_slice(json).or_else(|error| {
        let whole =
            ESCAPE.replace_all(json, |found: &Captures| if found.get(1).is_some() { b"\\ufffd".to_vec() } else { found[0].to_vec() });
        if let Cow::Owned(whole) = whole { serde_json::from_slice(&whole) } else { Err(error) }
    })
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

/// Each escape in JSON, of which the group is half of a character by itself.
static ESCAPE: std::sync::LazyLock<regex::bytes::Regex> = std::sync::LazyLock::new(|| {
    let (first, second) = (r"u[dD][89abAB][0-9a-fA-F]{2}", r"u[dD][c-fC-F][0-9a-fA-F]{2}");
    regex::bytes::Regex::new(&format!(r"\\(?:{first}\\{second}|({first}|{second})|.)")).unwrap()
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_json_that_has_half_of_a_character() {
        let read = |json: &str| from_json::<String>(json.as_bytes()).ok();
        assert_eq!(read(r#""a\ud83db""#).as_deref(), Some("a\u{fffd}b"));
        assert_eq!(read(r#""\ude00\ud83d\ud83d\ude00\n""#).as_deref(), Some("\u{fffd}\u{fffd}\u{1f600}\n"));
        // Here the backslash is one of the text.
        assert_eq!(read(r#""\ud83d \\ud83d""#).as_deref(), Some("\u{fffd} \\ud83d"));
        assert_eq!(read(r#""\ud83d"#), None);
    }
}
