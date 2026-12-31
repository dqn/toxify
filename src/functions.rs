use oxc_allocator::Allocator;
use oxc_ast::ast::{ArrowFunctionExpression, Function, FunctionType};
use oxc_ast_visit::{Visit, walk};
use oxc_span::Span;
use oxc_syntax::scope::ScopeFlags;

use crate::syntax::{Lines, line_at, line_starts, parse};

/// The lines of the innermost function around each of `lines`, unless it has more than 60.
pub fn lines_around(file: &str, text: &str, lines: &Lines) -> Lines {
    let allocator = Allocator::default();
    let Some(program) = parse(&allocator, file, text) else { return Lines::new() };
    let mut finder = Functions { starts: line_starts(text), found: Vec::new() };
    finder.visit_program(&program);
    let mut functions = finder.found;
    functions.sort_by_key(|(first, last)| last - first);
    lines
        .iter()
        .filter_map(|line| functions.iter().find(|(first, last)| (first..=last).contains(&line)))
        .filter(|(first, last)| last - first < 60)
        .flat_map(|(first, last)| *first..=*last)
        .collect()
}

struct Functions {
    starts: Vec<usize>,
    found: Vec<(usize, usize)>,
}

impl Functions {
    fn add(&mut self, span: Span) {
        self.found.push((line_at(&self.starts, span.start as usize), line_at(&self.starts, span.end as usize - 1)));
    }
}

impl<'a> Visit<'a> for Functions {
    fn visit_function(&mut self, node: &Function<'a>, flags: ScopeFlags) {
        if matches!(node.r#type, FunctionType::FunctionDeclaration | FunctionType::FunctionExpression) {
            self.add(node.span);
        }
        walk::walk_function(self, node, flags);
    }

    fn visit_arrow_function_expression(&mut self, node: &ArrowFunctionExpression<'a>) {
        self.add(node.span);
        walk::walk_arrow_function_expression(self, node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn around(text: &str, line: usize, file: &str) -> Vec<usize> {
        lines_around(file, text, &Lines::from([line])).into_iter().collect()
    }

    #[test]
    fn gives_the_lines_of_the_innermost_function() {
        let nested = "const a = () => {\n  b();\n  function c() {\n    d();\n  }\n  e();\n};\nf();\n";
        for (line, lines) in [(4, &[3, 4, 5][..]), (5, &[3, 4, 5]), (6, &[1, 2, 3, 4, 5, 6, 7]), (8, &[])] {
            assert_eq!(around(nested, line, "a.ts"), lines);
        }
        assert_eq!(around("a(function () {\n  b();\n});\n", 2, "a.ts"), [1, 2, 3]);
    }

    #[test]
    fn gives_no_lines_of_a_long_function_or_in_another_language() {
        let long = |lines: usize| format!("() => {{\n{}}}\n", "a();\n".repeat(lines - 2));
        assert_eq!(around(&long(60), 2, "a.ts").len(), 60);
        assert_eq!(around(&long(61), 2, "a.ts").len(), 0);
        assert_eq!(around("func a() {\n  b()\n}\n", 2, "a.go").len(), 0);
    }
}
