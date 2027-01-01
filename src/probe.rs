use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span};
use oxc_syntax::scope::ScopeFlags;

use crate::syntax::parse;
use crate::text::is_space;

/// Where a call notes which test files reach a place.
pub struct Probe {
    /// The file with the calls in it. Its lines keep their numbers.
    pub text: String,
    /// The place of each offset.
    wanted: Vec<Wanted>,
    out: PathBuf,
}

#[derive(Clone, Copy)]
struct Wanted {
    id: usize,
    on_load: bool,
}

#[derive(Clone, Copy)]
struct Place {
    start: u32,
    /// The end of the body of an arrow function that is an expression.
    end: Option<u32>,
    /// Whether loading the module reaches it.
    on_load: bool,
}

/// The ID of the place every load of the module reaches.
const LOADED: usize = 0;

const NAME: &str = "__karaburi";

/// Have a file note, in the file `out`, which test file reaches the statement or the arrow function's
/// body around the code at each offset, which can come after blanks there, as in a line that is to go. None
/// when the file does not parse.
pub fn probed(file: &str, text: &str, offsets: &[usize], out: &Path) -> Option<Probe> {
    let allocator = Allocator::default();
    let program = parse(&allocator, file, text)?;
    let mut finder = Finder { places: Vec::new(), on_load: true };
    finder.visit_program(&program);

    let mut ids: IndexMap<(u32, Option<u32>), usize> = IndexMap::new();
    let wanted: Vec<Wanted> = offsets
        .iter()
        .map(|offset| text.len() - text[*offset..].trim_start_matches(is_space).len())
        .map(|offset| match finder.place_of(offset as u32) {
            None => Wanted { id: LOADED, on_load: true },
            Some(place) => {
                let next = ids.len() + 1;
                Wanted { id: *ids.entry((place.start, place.end)).or_insert(next), on_load: place.on_load }
            }
        })
        .collect();

    let mut inserts: Vec<(u32, isize, String)> = Vec::new();
    for ((start, end), id) in &ids {
        let order = *id as isize;
        match end {
            None => inserts.push((*start, order, format!("{NAME}({id});"))),
            Some(end) => inserts.extend([(*start, order, format!("({NAME}({id}), ")), (*end, -order, ")".to_owned())]),
        }
    }
    if let Some(first) = program.body.first() {
        inserts.push((first.span().start, LOADED as isize, format!("{NAME}({LOADED});")));
    }
    inserts.sort_by_key(|(at, order, _)| (*at, *order));
    let mut result = String::with_capacity(text.len() + 1000);
    let mut from = 0;
    for (at, _, code) in &inserts {
        result.push_str(&text[from..*at as usize]);
        result.push_str(code);
        from = *at as usize;
    }
    result.push_str(&text[from..]);
    result.push_str(&format!("\n{}\n", recorder(out)));
    parse(&Allocator::default(), file, &result)?;
    Some(Probe { text: result, wanted, out: out.to_owned() })
}

/// A declaration, which can be called above where it stands.
fn recorder(out: &Path) -> String {
    let out = serde_json::to_string(&out.to_string_lossy()).expect("a string is JSON");
    format!(
        r#"function {NAME}(id) {{
  const worker = globalThis.__vitest_worker__;
  const key = JSON.stringify([id, worker?.filepath ?? null, worker?.config?.isolate === false]);
  {NAME}.append ??= process.getBuiltinModule("node:fs").appendFileSync;
  {NAME}.seen ??= new Set();
  if (!{NAME}.seen.has(key)) {NAME}.append({out}, key + "\n");
  {NAME}.seen.add(key);
}}"#
    )
}

/// What the calls noted. Test files that share a module load it once, for the first of them.
#[derive(Default)]
struct Notes {
    files: HashMap<usize, HashSet<String>>,
    unknown: HashSet<usize>,
    shared: bool,
}

impl Probe {
    fn notes(&self) -> Notes {
        let mut notes = Notes::default();
        for line in fs::read_to_string(&self.out).unwrap_or_default().lines() {
            let Ok((id, file, is_shared)) = serde_json::from_str::<(usize, Option<String>, bool)>(line) else { continue };
            notes.shared |= is_shared;
            match file {
                Some(file) => drop(notes.files.entry(id).or_default().insert(file)),
                None => drop(notes.unknown.insert(id)),
            }
        }
        notes
    }

    /// Whether a test file loaded the module in that run.
    pub fn loaded(&self) -> bool {
        self.notes().files.contains_key(&LOADED)
    }

    /// The test files that reached each offset, after the run, or None where that cannot be told.
    pub fn reached(&self) -> Vec<Option<HashSet<String>>> {
        let Notes { files, unknown, shared } = self.notes();
        let reached = |Wanted { id, on_load }: &Wanted| {
            (!unknown.contains(id) && !(*on_load && shared)).then(|| files.get(id).cloned().unwrap_or_default())
        };
        self.wanted.iter().map(reached).collect()
    }
}

/// Finds the statements of each list, and the bodies of arrow functions, outer ones first.
struct Finder {
    /// Each with the part of the text it is the place of, apart from the part that has no place.
    places: Vec<Found>,
    on_load: bool,
}

struct Found {
    span: Span,
    place: Place,
    /// The body of a function declaration. A call above the declaration reaches its parameters, and
    /// not what is before the declaration.
    hoisted: Option<Option<Span>>,
}

impl Finder {
    /// The innermost statement of a list, or body of an arrow function, that holds the offset.
    fn place_of(&self, offset: u32) -> Option<Place> {
        let holds = |span: Span| span.start <= offset && offset < span.end;
        let found = self.places.iter().rfind(|found| holds(found.span))?;
        found.hoisted.is_none_or(|body| body.is_some_and(holds)).then_some(found.place)
    }

    fn later(&mut self, walk: impl FnOnce(&mut Self)) {
        let before = std::mem::replace(&mut self.on_load, false);
        walk(self);
        self.on_load = before;
    }
}

fn declared_function<'s>(statement: &'s Statement) -> Option<&'s Function<'s>> {
    let function = match statement {
        Statement::FunctionDeclaration(function) => function,
        Statement::ExportDeclaration(export) => match &export.declaration {
            Declaration::FunctionDeclaration(function) => function,
            _ => return None,
        },
        Statement::ExportDefaultDeclaration(export) => match &export.declaration {
            ExportDefaultDeclarationKind::FunctionDeclaration(function) => function,
            _ => return None,
        },
        _ => return None,
    };
    (function.r#type == FunctionType::FunctionDeclaration).then_some(function)
}

impl<'a> Visit<'a> for Finder {
    fn visit_statements(&mut self, statements: &oxc_allocator::Vec<'a, Statement<'a>>) {
        for statement in statements {
            let span = statement.span();
            let hoisted = declared_function(statement).map(|function| function.body.as_ref().map(|body| body.span));
            self.places.push(Found { span, place: Place { start: span.start, end: None, on_load: self.on_load }, hoisted });
            self.visit_statement(statement);
        }
    }

    fn visit_function(&mut self, node: &Function<'a>, flags: ScopeFlags) {
        self.later(|own| walk::walk_function(own, node, flags));
    }

    fn visit_arrow_function_expression(&mut self, node: &ArrowFunctionExpression<'a>) {
        self.later(|own| {
            if let Some(body) = node.body.as_expression() {
                let span = body.span();
                own.places.push(Found { span, place: Place { start: span.start, end: Some(span.end), on_load: false }, hoisted: None });
            }
            walk::walk_arrow_function_expression(own, node);
        });
    }

    fn visit_property_definition(&mut self, node: &PropertyDefinition<'a>) {
        if node.r#type == PropertyDefinitionType::PropertyDefinition {
            self.later(|own| walk::walk_property_definition(own, node));
        } else {
            walk::walk_property_definition(self, node);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;
    use crate::paths::node;

    const WORKER: &str = r#"{ filepath: "t.test.ts" }"#;

    /// Which of the offsets marked with `|` a run of the module reaches, by number.
    fn reached(marked: &str, used: &str) -> Vec<usize> {
        let found = run(marked, used, WORKER).into_iter().enumerate();
        found.filter(|(_, files)| files.as_ref().is_some_and(|files| files.contains("t.test.ts"))).map(|(index, _)| index).collect()
    }

    fn run(marked: &str, used: &str, worker: &str) -> Vec<Option<HashSet<String>>> {
        let offsets: Vec<usize> = marked.match_indices('|').enumerate().map(|(index, (at, _))| at - index).collect();
        let text = marked.replace('|', "");
        let dir = tempfile::tempdir().unwrap();
        let probe = probed("a.ts", &text, &offsets, &dir.path().join("hits")).unwrap();
        assert!(probe.text.lines().count() > text.lines().count());
        fs::write(dir.path().join("a.ts"), &probe.text).unwrap();
        let program = format!("globalThis.__vitest_worker__ = {worker};\nconst m = await import(\"./a.ts\");\n{used}");
        fs::write(dir.path().join("b.mjs"), program).unwrap();
        assert!(Command::new(node().unwrap()).arg("b.mjs").current_dir(dir.path()).output().unwrap().status.success());
        probe.reached()
    }

    #[test]
    fn tells_which_statements_run() {
        let code = r#"#!/usr/bin/env node
"use strict";
import fs from "node:fs";
const |top = 1;
export function f(a: number, b = |2) {
  |if (a) {
    return |b;
  }
  switch (a) {
    case 0:
      |return top;
  }
}
function s() { "use strict"; return 1; }
export const g = (a: number) => |({ a });
export const h = (a: number) => a.|x;
export class C { m() { |return fs; } static { |0; } }
"#;
        assert_eq!(reached(code, ""), [0, 1, 8]);
        assert_eq!(reached(code, "m.f(1);"), [0, 1, 2, 3, 8]);
        assert_eq!(reached(code, "m.f(0); m.g(1);"), [0, 1, 2, 4, 5, 8]);
        assert_eq!(reached(code, "new m.C().m();"), [0, 1, 7, 8]);
    }

    #[test]
    fn takes_the_blanks_before_a_statement_for_the_statement() {
        let code = "export const f = (a: number) => {\n  if (a > 1) {\n|    return 0;\n  }\n|  return a;\n};\n\
                    export function g() {\n|  return 1;\n}\n";
        assert_eq!(reached(code, "m.f(1);"), [1]);
        assert_eq!(reached(code, "m.f(2); m.g();"), [0, 2]);
    }

    #[test]
    fn counts_a_function_that_is_called_before_its_declaration() {
        assert_eq!(reached("export const g = () => { return f(); function f(a = |1) { |return a; } };\n", "m.g();"), [0, 1]);
    }

    #[test]
    fn cannot_tell_for_a_process_that_is_not_a_test_or_for_a_module_that_test_files_share() {
        let code = "const a = |1;\nexport const f = () => |a;\n";
        let file = Some(HashSet::from(["t.test.ts".to_owned()]));
        assert_eq!(run(code, "m.f();", WORKER), [file.clone(), file.clone()]);
        assert_eq!(run(code, "", "undefined"), [None, Some(HashSet::new())]);
        assert_eq!(run(code, "m.f();", r#"{ filepath: "t.test.ts", config: { isolate: false } }"#), [None, file]);
    }

    #[test]
    fn gives_nothing_for_a_file_it_cannot_parse() {
        assert!(probed("a.ts", "const = ;", &[0], Path::new("out")).is_none());
        assert!(probed("a.py", "a = 1", &[0], Path::new("out")).is_none());
    }
}
