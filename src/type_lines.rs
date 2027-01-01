use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span};
use oxc_syntax::scope::ScopeFlags;

use crate::syntax::{Lines, parse, without_comments};
use crate::text::is_space;

/// The numbers of the lines that hold nothing but types, which are gone when the code runs: a part of an
/// interface or an overload, for example. None for a file that does not parse.
pub fn type_lines(file: &str, text: &str) -> Lines {
    let allocator = Allocator::default();
    let Some(program) = parse(&allocator, file, text) else { return Lines::new() };
    let mut types = Types(Vec::new());
    types.visit_program(&program);
    let code = without_comments(&program, text);
    let mut left = code.clone().into_bytes();
    for span in types.0 {
        let within = &mut left[span.start as usize..span.end as usize];
        within.iter_mut().filter(|byte| **byte != b'\n').for_each(|byte| *byte = b' ');
    }
    let left = String::from_utf8(left).expect("a type starts and ends between characters");
    // What separates a type from the next one is not in either.
    let is_nothing = |line: &str| line.chars().all(|c| is_space(c) || matches!(c, ',' | ';'));
    let lines = code.split('\n').zip(left.split('\n')).enumerate();
    lines.filter(|(_, (code, left))| is_nothing(left) && !is_nothing(code)).map(|(index, _)| index + 1).collect()
}

/// Where the outermost types are.
struct Types(Vec<Span>);

impl Types {
    fn add(&mut self, node: &impl GetSpan) {
        self.0.push(node.span());
    }
}

/// Whether the code runs without a declaration as it does with it.
fn is_type(declaration: &Declaration) -> bool {
    match declaration {
        Declaration::FunctionDeclaration(function) => function.body.is_none(),
        Declaration::TSInterfaceDeclaration(_) | Declaration::TSTypeAliasDeclaration(_) => true,
        _ => declaration.declare(),
    }
}

impl<'a> Visit<'a> for Types {
    fn visit_ts_type(&mut self, node: &TSType<'a>) {
        self.add(node);
    }

    fn visit_ts_type_annotation(&mut self, node: &TSTypeAnnotation<'a>) {
        self.add(node);
    }

    fn visit_ts_type_parameter_declaration(&mut self, node: &TSTypeParameterDeclaration<'a>) {
        self.add(node);
    }

    fn visit_ts_type_parameter_instantiation(&mut self, node: &TSTypeParameterInstantiation<'a>) {
        self.add(node);
    }

    fn visit_ts_class_implements(&mut self, node: &TSClassImplements<'a>) {
        self.add(node);
    }

    fn visit_ts_this_parameter(&mut self, node: &TSThisParameter<'a>) {
        self.add(node);
    }

    fn visit_ts_index_signature(&mut self, node: &TSIndexSignature<'a>) {
        self.add(node);
    }

    fn visit_declaration(&mut self, node: &Declaration<'a>) {
        if is_type(node) { self.add(node) } else { walk::walk_declaration(self, node) }
    }

    fn visit_statement(&mut self, node: &Statement<'a>) {
        let is_type = match node {
            Statement::ImportDeclaration(import) => import.import_kind.is_type(),
            Statement::ExportDeclaration(export) => is_type(&export.declaration),
            Statement::ExportNamedDeclaration(export) => export.export_kind.is_type(),
            Statement::ExportFromDeclaration(export) => export.export_kind.is_type(),
            Statement::ExportAllDeclaration(export) => export.export_kind.is_type(),
            Statement::ExportDefaultDeclaration(export) => match &export.declaration {
                ExportDefaultDeclarationKind::FunctionDeclaration(function) => function.body.is_none(),
                ExportDefaultDeclarationKind::TSInterfaceDeclaration(_) => true,
                _ => false,
            },
            _ => node.as_declaration().is_some_and(is_type),
        };
        if is_type { self.add(node) } else { walk::walk_statement(self, node) }
    }

    fn visit_import_specifier(&mut self, node: &ImportSpecifier<'a>) {
        if node.import_kind.is_type() {
            self.add(node);
        }
    }

    fn visit_export_specifier(&mut self, node: &ExportSpecifier<'a>) {
        if node.export_kind.is_type() {
            self.add(node);
        }
    }

    fn visit_method_definition(&mut self, node: &MethodDefinition<'a>) {
        if node.value.body.is_none() { self.add(node) } else { walk::walk_method_definition(self, node) }
    }

    fn visit_property_definition(&mut self, node: &PropertyDefinition<'a>) {
        let is_type = node.declare || node.r#type == PropertyDefinitionType::TSAbstractPropertyDefinition;
        if is_type { self.add(node) } else { walk::walk_property_definition(self, node) }
    }

    fn visit_function(&mut self, node: &Function<'a>, flags: ScopeFlags) {
        if node.body.is_none() { self.add(node) } else { walk::walk_function(self, node, flags) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The numbers of the lines that end with the mark are the ones found.
    fn check(file: &str, marked: &str) {
        let text = marked.replace(" // T", "");
        let expected: Vec<usize> =
            marked.split('\n').enumerate().filter(|(_, line)| line.ends_with(" // T")).map(|(index, _)| index + 1).collect();
        assert_eq!(type_lines(file, &text).into_iter().collect::<Vec<_>>(), expected, "{text}");
    }

    #[test]
    fn finds_the_lines_that_hold_only_types() {
        check(
            "a.ts",
            r#"import type { A } from "./a.ts"; // T
import { b, type B } from "./b.ts";
import {
  type C, // T
  c,
} from "./c.ts";
export type { A }; // T
export type * from "./d.ts"; // T
export type * as e from "./e.ts"; // T
export {
  b,
  type B, // T
};

// A comment is no type.
export interface D extends A { // T
  a: string; // T

  /** The same inside. */
  b(): void; // T
} // T
type E = // T
  | "a" // T
  | "b"; // T
declare const f: string; // T
declare global { // T
  interface Window {} // T
} // T
declare module "x" { // T
  export const y: number; // T
} // T
"#,
        );
    }

    #[test]
    fn finds_types_within_code() {
        check(
            "a.ts",
            r#"export function pick(): undefined; // T
export function pick< // T
  T, // T
>(values: T[]): T; // T
export function pick<
  T, // T
>(values?: { // T?
  a: T; // T
}) {
  const a = values as unknown as Record<
    string, // T
    number // T
  >; // T
  const b: {
    c: string; // T
  } = { c: "a" };
  return a;
}
"#
            .replace(" // T?", "")
            .as_str(),
        );
        check(
            "a.ts",
            r#"abstract class A
  implements
    B // T
{
  declare a: string; // T
  b: string;
  abstract c: string; // T
  abstract d(): void; // T
  e(): void; // T
  e(f?: string) {
    return f;
  }
  [key: string]: unknown; // T
}
enum F {
  G,
}
function h(
  this: A, // T
  i: string,
) {}
"#,
        );
    }

    #[test]
    fn finds_none_where_there_are_no_types_or_the_file_does_not_parse() {
        check("a.js", "const a = 1;\n");
        check("a.ts", "type A = ;\n");
        check("a.go", "type A interface {\n}\n");
    }
}
