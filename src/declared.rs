use oxc_allocator::Allocator;
use oxc_ast::ast::{Argument, CallExpression};
use oxc_ast_visit::{Visit, walk};
use oxc_span::GetSpan;

use crate::syntax::{Lines, is_parsed, line_at, line_starts, parse};

/// A call that is given a function, as the declaration of a test is.
struct Declared {
    /// The line it starts on.
    start: usize,
    /// The lines of the function.
    first: usize,
    last: usize,
}

/// Which of the lines `tests` are declared on have a test whose function holds one of `added`.
pub fn edited_tests(file: &str, text: &str, tests: &Lines, added: &Lines) -> Lines {
    let allocator = Allocator::default();
    let Some(program) = is_parsed(file).then(|| parse(&allocator, file, text)).flatten() else { return Lines::new() };
    let mut finder = Finder { starts: line_starts(text), found: Vec::new() };
    finder.visit_program(&program);
    let is_edited = |line: &&usize| {
        let around = finder.found.iter().filter(|one| (one.start..=one.first).contains(*line));
        // A suite can start on the same line.
        around.min_by_key(|one| one.last - one.first).is_some_and(|one| added.range(one.first..=one.last).next().is_some())
    };
    tests.iter().filter(is_edited).copied().collect()
}

struct Finder {
    starts: Vec<usize>,
    found: Vec<Declared>,
}

impl<'a> Visit<'a> for Finder {
    fn visit_call_expression(&mut self, node: &CallExpression<'a>) {
        let is_function = |argument: &&Argument| matches!(argument, Argument::ArrowFunctionExpression(_) | Argument::FunctionExpression(_));
        if let Some(function) = node.arguments.iter().find(is_function) {
            let line = |offset: u32| line_at(&self.starts, offset as usize);
            let span = function.span();
            self.found.push(Declared { start: line(node.span.start), first: line(span.start), last: line(span.end - 1) });
        }
        walk::walk_call_expression(self, node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_tests_that_hold_an_added_line() {
        let text = "describe(\"a\", () => {\n  test(\"b\", () => {\n    c();\n  });\n  test.each([\n    [1],\n  ])(\"d\", () => {\n    e();\n  });\n});\n";
        let edited =
            |added: usize| edited_tests("a.test.ts", text, &Lines::from([2, 5]), &Lines::from([added])).into_iter().collect::<Vec<_>>();
        assert_eq!([edited(3), edited(8), edited(6), edited(10)], [vec![2], vec![5], vec![], vec![]]);
    }
}
