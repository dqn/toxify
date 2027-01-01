use std::collections::BTreeSet;
use std::path::Path;

use oxc_allocator::Allocator;
use oxc_ast::ast::{JSXExpression, JSXExpressionContainer, Program, Statement, TSModuleReference};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::{ParseOptions, Parser, ParserReturn};
use oxc_span::{SourceType, Span};

use crate::edit::Edit;
use crate::paths::{normalize, text as path_text};
use crate::task::{cores, spread_with};
use crate::text::{pattern, trim};

/// Numbers of lines, counted from 1.
pub type Lines = BTreeSet<usize>;

pattern! {
    HASH = r"\.(sh|bash|zsh|ya?ml|toml|py|rb|tf)$|(^|/)(Dockerfile|Makefile)$";
    SLASH = r"\.([cm]?[jt]sx?|go|rs|java|kt|swift|c|cc|cpp|h|hpp|cs)$";
    PARSED = r"\.[cm]?[jt]sx?$";
    PACKAGE_ROOT = r"^[#@~]/";
}

/// The numbers of the lines that hold nothing but blanks or a comment: what the parser reads as one, and
/// in a file it does not read, a line that starts as one.
pub fn empty_lines(file: &str, lines: &[&str]) -> Lines {
    let text = lines.join("\n");
    let allocator = Allocator::default();
    let Some(program) = parse(&allocator, file, &text) else { return lines_that_start_as_comments(file, lines) };
    let code = without_comments(&program, &text);
    code.split('\n').enumerate().filter(|(_, line)| trim(line).is_empty()).map(|(index, _)| index + 1).collect()
}

/// The text with blanks in place of its comments, and of the braces around one in JSX.
pub fn without_comments(program: &Program, text: &str) -> String {
    let mut braces = Braces(Vec::new());
    braces.visit_program(program);
    let mut code = text.as_bytes().to_vec();
    for span in program.comments.iter().map(|comment| comment.span).chain(braces.0) {
        let within = &mut code[span.start as usize..span.end as usize];
        within.iter_mut().filter(|byte| **byte != b'\n').for_each(|byte| *byte = b' ');
    }
    String::from_utf8(code).expect("a comment starts and ends between characters")
}

/// Where JSX has braces with no expression in them, which is how it holds a comment.
struct Braces(Vec<Span>);

impl<'a> Visit<'a> for Braces {
    fn visit_jsx_expression_container(&mut self, node: &JSXExpressionContainer<'a>) {
        match node.expression {
            JSXExpression::EmptyExpression(_) => self.0.push(node.span),
            _ => walk::walk_jsx_expression_container(self, node),
        }
    }
}

/// The same for a file the parser does not read, going by how each line starts.
fn lines_that_start_as_comments(file: &str, lines: &[&str]) -> Lines {
    let (hash, slash) = (HASH.is_match(file), SLASH.is_match(file));
    let mut empty = Lines::new();
    let mut in_block = false;
    for (index, raw) in lines.iter().enumerate() {
        let line = trim(raw);
        let is_empty = if line.is_empty() || (hash && line.starts_with('#') && !line.starts_with("#!")) {
            true
        } else if !slash {
            false
        } else if !in_block && line.starts_with("//") {
            true
        } else if in_block || line.starts_with("/*") {
            let from = if in_block { 0 } else { 2 };
            let end = line[from..].find("*/").map(|at| from + at + 2);
            in_block = end.is_none();
            end.is_none_or(|end| end == line.len())
        } else {
            false
        };
        if is_empty {
            empty.insert(index + 1);
        }
    }
    empty
}

/// The offset each line starts at.
pub fn line_starts(text: &str) -> Vec<usize> {
    [0].into_iter().chain(text.match_indices('\n').map(|(at, _)| at + 1)).collect()
}

/// The number of the line an offset is on.
pub fn line_at(starts: &[usize], offset: usize) -> usize {
    starts.partition_point(|start| *start <= offset)
}

fn read<'a>(allocator: &'a Allocator, file: &str, text: &'a str) -> ParserReturn<'a> {
    let name = Path::new(file).file_name().unwrap_or_default();
    let options = ParseOptions { enable_ident_hashes: false, ..ParseOptions::default() };
    Parser::new(allocator, text, SourceType::from_path(name).unwrap_or_default()).with_options(options).parse()
}

/// The syntax tree of a JavaScript or TypeScript file, or None when it does not parse, or is in another
/// language.
pub fn parse<'a>(allocator: &'a Allocator, file: &str, text: &'a str) -> Option<Program<'a>> {
    if !is_parsed(file) {
        return None;
    }
    let read = read(allocator, file, text);
    read.diagnostics.is_empty().then_some(read.program)
}

pub fn is_parsed(file: &str) -> bool {
    PARSED.is_match(file)
}

/// Whether the file parses, or None for a language there is no parser for.
pub fn parses(file: &str, text: &str) -> Option<bool> {
    is_parsed(file).then(|| parse(&Allocator::default(), file, text).is_some())
}

/// Whether what a declaration file declares counts in files that do not import it: the file is a script,
/// with no `import` or `export` of its own, or it has a `declare global` or a `declare module` with a
/// name in quotes. Not so for one that does not parse.
pub fn declares_for_all(file: &str, text: &str) -> bool {
    let allocator = Allocator::default();
    let Some(program) = parse(&allocator, file, text) else { return false };
    let is_of_module = |statement: &Statement| match statement {
        Statement::TSImportEqualsDeclaration(import) => matches!(import.module_reference, TSModuleReference::ExternalModuleReference(_)),
        _ => statement.is_module_declaration(),
    };
    let is_for_all =
        |statement: &Statement| matches!(statement, Statement::TSGlobalDeclaration(_) | Statement::TSExternalModuleDeclaration(_));
    !program.body.iter().any(is_of_module) || program.body.iter().any(is_for_all)
}

/// How much text is worth another thread to parse it.
const WORTH_A_THREAD: usize = 200_000;

/// Whether the file, which has a parser, still parses with each edit by itself.
pub fn parses_with(file: &str, text: &str, edits: &[&Edit]) -> Vec<bool> {
    let workers = (edits.len() * text.len() / WORTH_A_THREAD).clamp(1, cores());
    spread_with(edits, workers, Allocator::default, |allocator, edit| {
        allocator.reset();
        parse(allocator, file, &edit.apply(text)).is_some()
    })
}

/// Whether a JavaScript or TypeScript file imports another, going by the names it imports from.
pub fn imports(from: &str, text: &str, file: &str) -> bool {
    if !is_parsed(from) {
        return false;
    }
    let bare = |name: &str| {
        let name = PARSED.replace(name, "");
        name.strip_suffix("/index").unwrap_or(&name).to_owned()
    };
    let directory = Path::new(from).parent().unwrap_or(Path::new(""));
    let allocator = Allocator::default();
    read(&allocator, from, text).module_record.requested_modules.keys().any(|name| {
        let name = name.as_str();
        if name.starts_with('.') {
            bare(&path_text(&normalize(&directory.join(name)))) == bare(file)
        } else {
            PACKAGE_ROOT.is_match(name) && bare(file).ends_with(&bare(&name[1..]))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty(file: &str, text: &str) -> Vec<usize> {
        empty_lines(file, &text.split('\n').collect::<Vec<_>>()).into_iter().collect()
    }

    #[test]
    fn finds_the_lines_that_hold_only_a_comment_or_blanks() {
        let code = "a(); // one\n// two\n/* three */\n/* four */ b();\n/**\n * six\n */\n  * nine;\n";
        assert_eq!(empty("a.ts", code), [2, 3, 5, 6, 7, 9]);
        // A file that parses has the comments the parser reads, wherever a line starts.
        assert_eq!(empty("a.ts", "a(); /* one\n two */\n/* three */ /* four */\nb(); /*\n*/ c();\n"), [2, 3, 6]);
        assert_eq!(empty("a.ts", "const a = `\n/* two\n// three\n`;\nb();\n"), [6]);
        let jsx = "const a = (\n  <p>\n    {/* three */}\n    <b />\n    {/*\n      six\n    */}\n    // eight\n    {}\n  </p>\n);\n";
        assert_eq!(empty("a.tsx", jsx), [3, 5, 6, 7, 9, 12]);
        assert_eq!(empty("a.ts", "a(\n  { /* two */ },\n  // three\n);\n"), [3, 5]);
        assert_eq!(empty("a.sh", "#!/bin/sh\n# two\necho '#'\n"), [2, 4]);
        assert_eq!(empty("a.txt", "# one\n// two\n"), [3]);
    }

    #[test]
    fn tells_broken_syntax_from_syntax_it_does_not_know() {
        for (file, text, expected) in [
            ("a.ts", "const a: number = 1;", Some(true)),
            ("a.ts", "enum A { B }", Some(true)),
            ("a.ts", "const a = {", Some(false)),
            ("a.tsx", "const a = <p>{b}</p>;", Some(true)),
            ("a.tsx", "const a = {", Some(false)),
            ("a.yml", "a: [", None),
        ] {
            assert_eq!(parses(file, text), expected, "{text}");
        }
    }

    #[test]
    fn tells_the_declaration_files_that_count_without_an_import() {
        for (text, expected) in [
            ("declare const __PORT__: string | undefined;\n", true),
            ("/// <reference types=\"vite/client\" />\n", true),
            ("declare module \"*.svg\" {\n  const url: string;\n  export default url;\n}\n", true),
            ("import a = A.b;\ndeclare namespace A {\n  const b: number;\n}\n", true),
            ("export {};\ndeclare global {\n  var flags: string[];\n}\n", true),
            ("import type { A } from \"./a\";\ndeclare module \"vue\" {\n  interface Slots {\n    a: A;\n  }\n}\n", true),
            ("export declare const a: number;\n", false),
            ("import type { A } from \"./a\";\nexport type B = A;\n", false),
            ("declare const a: number;\nexport = a;\n", false),
            ("import a = require(\"a\");\ndeclare const b: typeof a;\n", false),
            ("export declare namespace A {\n  const global: number;\n}\n", false),
            ("declare const a: {\n", false),
        ] {
            assert_eq!(declares_for_all("a.d.ts", text), expected, "{text}");
        }
    }

    #[test]
    fn tells_which_file_an_import_names() {
        for (code, file, expected) in [
            ("import { a } from \"./b.ts\";", "src/b.ts", true),
            ("import type { A } from \"../src/b\";", "src/b.ts", true),
            ("export * from \"./b/index.js\";", "src/b/index.ts", true),
            ("import a from \"@/b\";", "src/b.ts", true),
            ("import a from \"b\";", "src/b.ts", false),
            ("const a = import(\"./b.ts\");", "src/b.ts", false),
        ] {
            assert_eq!(imports("src/a.ts", code, file), expected, "{code}");
        }
        assert!(!imports("src/a.py", "import \"./b.ts\";", "src/b.ts"));
    }
}
