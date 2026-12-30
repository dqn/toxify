use oxc_allocator::Allocator;
use oxc_regular_expression::{LiteralParser, Options};

use crate::text::pattern;

pattern! {
    // Escapes and classes match as one, so that nothing inside them counts.
    TOKEN = r"\\.|\[(?:\\.|[^\]\\])*\]|\((?:\?(?:[:=!]|<[=!]|<[^>]*>))?|[)|^$]";
}

struct Group {
    start: usize,
    content: usize,
    bars: Vec<usize>,
    looks_around: bool,
}

/// A regex literal without one part of it at a time: an assertion (`^`, `$`, `\b`, `\B`, a lookaround),
/// an alternative, or a flag that changes what it matches. Only those that are still valid.
pub fn shorter_regexes(literal: &str) -> Vec<String> {
    let end = literal.rfind('/').unwrap_or(literal.len());
    let (pattern, flags) = (literal.get(1..end).unwrap_or_default(), literal.get(end + 1..).unwrap_or_default());
    let mut found = Vec::new();
    let mut add = |pattern: &str, flags: &str| {
        if !pattern.is_empty() && is_valid(pattern, flags) {
            found.push(format!("/{pattern}/{flags}"));
        }
    };
    let mut cut = |from: usize, to: usize| add(&[&pattern[..from], &pattern[to..]].concat(), flags);
    let cut_alternatives = |cut: &mut dyn FnMut(usize, usize), group: &Group, end: usize| {
        if let Some(first) = group.bars.first() {
            cut(group.content, first + 1);
        }
        for (index, bar) in group.bars.iter().enumerate() {
            cut(*bar, group.bars.get(index + 1).copied().unwrap_or(end));
        }
    };

    let mut open = vec![Group { start: 0, content: 0, bars: Vec::new(), looks_around: false }];
    for token in TOKEN.find_iter(pattern) {
        let at = token.start();
        match token.as_str() {
            "^" | "$" | "\\b" | "\\B" => cut(at, token.end()),
            "|" => open.last_mut().expect("the whole is open").bars.push(at),
            ")" if open.len() > 1 => {
                let group = open.pop().expect("a group is open");
                if group.looks_around {
                    cut(group.start, at + 1);
                }
                cut_alternatives(&mut cut, &group, at);
            }
            opening if opening.starts_with('(') => {
                open.push(Group { start: at, content: token.end(), bars: Vec::new(), looks_around: opening.contains(['=', '!']) });
            }
            _ => {}
        }
    }
    cut_alternatives(&mut cut, &open[0], pattern.len());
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
            ("/a/gims", &["/a/gms", "/a/gis", "/a/gim"]),
            (r"/[$^|(]\$\|\^\(/", &[]),
            ("/[]|]a/", &["/]a/", "/[]/"]),
            (r"/[\]$]/", &[]),
            ("/a+/gu", &[]),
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
