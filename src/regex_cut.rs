use std::ops::Range;

use oxc_allocator::Allocator;
use oxc_regular_expression::{LiteralParser, Options};

use crate::text::pattern;

pattern! {
    // Escapes and classes match as one, so that nothing inside them counts.
    TOKEN = r"\\.|\[(?:\\.|[^\]\\])*\]|\((?:\?(?:[:=!]|<[=!]|<[^>]*>|[ims-]+:))?|[)|^$]|(?:[*+?]|\{\d+(?:,\d*)?\})\??";
}

/// The class of every character.
const ANY: &str = "[^]";

/// What stands for the code that a template puts in: a character that no regex gives a meaning.
const PUT_IN: char = '\u{e000}';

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
    let cut =
        cuts(pattern, flags).into_iter().map(|(part, with)| format!("/{}{with}{}/{flags}", &pattern[..part.start], &pattern[part.end..]));
    let without_flag = shorter_flags(flags).into_iter().filter(|_| !pattern.is_empty()).map(|flags| format!("/{pattern}/{flags}"));
    cut.chain(without_flag).collect()
}

/// The flags of a regex without one that changes what it matches.
pub fn shorter_flags(flags: &str) -> Vec<String> {
    flags.chars().filter(|flag| "ims".contains(*flag)).map(|flag| flags.replacen(flag, "", 1)).collect()
}

/// The code of a string or a template that holds a regex, with one part of the regex changed at a time
/// as in a literal. `pieces` are the places of its text, between which a template puts something in.
/// None for an escape that is not read here.
pub fn shorter_patterns(code: &str, pieces: &[Range<usize>], flags: &str) -> Option<Vec<String>> {
    let mut pattern = String::new();
    // Where the code of each byte of the pattern starts.
    let mut starts = Vec::new();
    for (index, piece) in pieces.iter().enumerate() {
        if index > 0 {
            pattern.push(PUT_IN);
            starts.resize(pattern.len(), pieces[index - 1].end);
        }
        let mut at = piece.start;
        while at < piece.end {
            let (read, length) = read_character(&code[at..piece.end])?;
            pattern.extend(read);
            starts.resize(pattern.len(), at);
            at += length;
        }
    }
    starts.push(pieces.last()?.end);
    let cut = cuts(&pattern, flags).into_iter().filter_map(|(part, with)| {
        let (before, after) = (&code[..starts[part.start]], &code[starts[part.end]..]);
        // Side by side, these would have a template put something in.
        let joins = with.is_empty() && before.ends_with('$') && after.starts_with('{');
        (!joins).then(|| [before, with, after].concat())
    });
    Some(cut.collect())
}

/// The character that the code of a string starts with, if any, and how long its code is.
fn read_character(code: &str) -> Option<(Option<char>, usize)> {
    let mut characters = code.chars();
    let first = characters.next()?;
    if first != '\\' {
        return Some((Some(first), first.len_utf8()));
    }
    let escaped = characters.next()?;
    let hex = |from: usize, to: usize| u32::from_str_radix(code.get(from..to)?, 16).ok().and_then(char::from_u32);
    Some(match escaped {
        'n' => (Some('\n'), 2),
        'r' => (Some('\r'), 2),
        't' => (Some('\t'), 2),
        'b' => (Some('\u{8}'), 2),
        'f' => (Some('\u{c}'), 2),
        'v' => (Some('\u{b}'), 2),
        'x' => (Some(hex(2, 4)?), 4),
        'u' if code[2..].starts_with('{') => {
            let end = code.find('}')?;
            (Some(hex(3, end)?), end + 1)
        }
        'u' => (Some(hex(2, 6)?), 6),
        '0' if !characters.next().is_some_and(|next| next.is_ascii_digit()) => (Some('\0'), 2),
        '0'..='9' => return None,
        '\r' if code[2..].starts_with('\n') => (None, 3),
        '\r' | '\n' | '\u{2028}' | '\u{2029}' => (None, 1 + escaped.len_utf8()),
        itself => (Some(itself), 1 + itself.len_utf8()),
    })
}

/// The parts of a pattern to change, and what to put in place of each.
fn cuts(pattern: &str, flags: &str) -> Vec<(Range<usize>, &'static str)> {
    let mut found = Vec::new();
    let mut put = |from: usize, to: usize, with: &'static str| {
        let cut = [&pattern[..from], with, &pattern[to..]].concat();
        if !cut.is_empty() && is_valid(&cut, flags) {
            found.push((from..to, with));
        }
    };
    let cut_alternatives = |put: &mut dyn FnMut(usize, usize, &'static str), group: &Group, end: usize| {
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
    fn finds_the_code_of_each_part_of_a_string() {
        let all = |code: &str| shorter_patterns(code, std::slice::from_ref(&(1..code.len() - 1)), "");
        for (code, cut) in [
            (r#""^\\b""#, &[r#""\\b""#, r#""^""#][..]),
            (r"'\x5ea\u0024'", &[r"'a\u0024'", r"'\x5ea'"]),
            (r"'\u{5e}\n\/\0'", &[r"'\n\/\0'"]),
            ("'a\\\n$'", &["'a\\\n'"]),
            ("'あ$'", &["'あ'"]),
            // A backspace, and not the edge of a word.
            (r"'a\b'", &[]),
        ] {
            assert_eq!(all(code).unwrap(), cut, "{code}");
        }
        // An octal escape, and a half of a character.
        assert_eq!((all(r"'^\1'"), all(r"'^\ud83d'")), (None, None));
    }

    #[test]
    fn leaves_out_a_cut_that_is_no_longer_a_regex() {
        assert!(shorter_regexes("/^/").is_empty());
        assert_eq!(shorter_regexes(r"/(?<a>x)|(?<b>y)\k<a>/"), ["/(?<a>x)/"]);
    }
}
