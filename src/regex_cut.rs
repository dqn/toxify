use oxc_allocator::Allocator;
use oxc_regular_expression::{LiteralParser, Options};

use crate::text::pattern;

pattern! {
    // Escapes and classes match as one, so that nothing inside them counts.
    TOKEN = r"\\.|\[(?:\\.|[^\]\\])*\]|\((?:\?(?:[:=!]|<[=!]|<[^>]*>|[ims-]+:))?|[)|^$]|(?:[*+?]|\{\d+(?:,\d*)?\})\??";
}

/// The class of every character.
const ANY: &str = "[^]";

struct Group {
    start: usize,
    content: usize,
    bars: Vec<usize>,
    looks_around: bool,
}

/// A regex literal with one part of it changed at a time. An assertion (`^`, `$`, `\b`, `\B`, a
/// lookaround), an alternative, or a flag that changes what it matches goes, what can be missing has to
/// be there, and a class matches anything. Only those that are still valid.
pub fn shorter_regexes(literal: &str) -> Vec<String> {
    let end = literal.rfind('/').unwrap_or(literal.len());
    let (pattern, flags) = (literal.get(1..end).unwrap_or_default(), literal.get(end + 1..).unwrap_or_default());
    let mut found = Vec::new();
    let mut add = |pattern: &str, flags: &str| {
        if !pattern.is_empty() && is_valid(pattern, flags) {
            found.push(format!("/{pattern}/{flags}"));
        }
    };
    let mut put = |from: usize, to: usize, with: &str| add(&[&pattern[..from], with, &pattern[to..]].concat(), flags);
    let cut_alternatives = |put: &mut dyn FnMut(usize, usize, &str), group: &Group, end: usize| {
        if let Some(first) = group.bars.first() {
            put(group.content, first + 1, "");
        }
        for (index, bar) in group.bars.iter().enumerate() {
            put(*bar, group.bars.get(index + 1).copied().unwrap_or(end), "");
        }
    };

    let mut open = vec![Group { start: 0, content: 0, bars: Vec::new(), looks_around: false }];
    for token in TOKEN.find_iter(pattern) {
        let at = token.start();
        match token.as_str() {
            "^" | "$" | "\\b" | "\\B" => put(at, token.end(), ""),
            optional if optional.starts_with('?') => put(at, token.end(), ""),
            any if any.starts_with('*') => put(at, at + 1, "+"),
            "\\d" | "\\D" | "\\w" | "\\W" | "\\s" | "\\S" => put(at, token.end(), ANY),
            class if class.starts_with('[') && class != ANY => put(at, token.end(), ANY),
            "|" => open.last_mut().expect("the whole is open").bars.push(at),
            ")" if open.len() > 1 => {
                let group = open.pop().expect("a group is open");
                if group.looks_around {
                    put(group.start, at + 1, "");
                }
                cut_alternatives(&mut put, &group, at);
            }
            opening if opening.starts_with('(') => {
                open.push(Group { start: at, content: token.end(), bars: Vec::new(), looks_around: opening.contains(['=', '!']) });
            }
            _ => {}
        }
    }
    cut_alternatives(&mut put, &open[0], pattern.len());
    for flag in flags.chars().filter(|flag| "ims".contains(*flag)) {
        add(pattern, &flags.replacen(flag, "", 1));
    }
    found
}

fn is_valid(pattern: &str, flags: &str) -> bool {
    LiteralParser::new(&Allocator::default(), pattern, Some(flags), Options::default()).parse().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_each_part() {
        for (regex, cut) in [
            ("/^a$/", &["/a$/", "/^a/"][..]),
            (r"/\ba\B/", &[r"/a\B/", r"/\ba/"]),
            ("/a|b|c/", &["/b|c/", "/a|c/", "/a|b/"]),
            ("/x(?:a|b)/", &["/x(?:b)/", "/x(?:a)/"]),
            ("/x(?<n>a|b)/", &["/x(?<n>b)/", "/x(?<n>a)/"]),
            ("/a(?=b)(?<!c)/", &["/a(?<!c)/", "/a(?=b)/"]),
            ("/(?i:a)b?/", &["/(?i:a)b/"]),
            ("/(?i-s:a|b)/", &["/(?i-s:b)/", "/(?i-s:a)/"]),
            ("/a/gims", &["/a/gms", "/a/gis", "/a/gim"]),
            (r"/[$^|(]\$\|\^\(/", &[r"/[^]\$\|\^\(/"]),
            ("/[]|]a/", &["/[^]|]a/", "/]a/", "/[]/"]),
            (r"/[\]$]/", &["/[^]/"]),
            ("/a+/gu", &[]),
            ("/a?b*c??/", &["/ab*c??/", "/a?b+c??/", "/a?b*c/"]),
            ("/a*?/", &["/a+?/"]),
            (r"/\d\S\n/", &[r"/[^]\S\n/", r"/\d[^]\n/"]),
            ("/[^]a{2}/", &[]),
        ] {
            assert_eq!(shorter_regexes(regex), cut, "{regex}");
        }
    }

    #[test]
    fn leaves_out_a_cut_that_is_no_longer_a_regex() {
        assert!(shorter_regexes("/^/").is_empty());
        assert_eq!(shorter_regexes(r"/(?<a>x)|(?<b>y)\k<a>/"), ["/(?<a>x)/"]);
    }
}
