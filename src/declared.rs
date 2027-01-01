use std::collections::HashMap;

use oxc_allocator::Allocator;
use oxc_ast::ast::{Argument, CallExpression};
use oxc_ast_visit::{Visit, walk};
use oxc_span::GetSpan;

use crate::syntax::{Lines, line_at, line_starts, parse};

/// A call that is given a function, as the declaration of a test is.
struct Declared {
    /// The line it starts on.
    start: usize,
    /// The line it ends on.
    end: usize,
    /// The lines of the function.
    first: usize,
    last: usize,
    /// What it is given first, when that is text of which no part is computed.
    title: Option<String>,
}

/// The calls in a file that are given a function. There are none when the file does not parse.
pub struct Declarations(Vec<Declared>);

impl Declarations {
    pub fn of(file: &str, text: &str) -> Self {
        let allocator = Allocator::default();
        let Some(program) = parse(&allocator, file, text) else { return Self(Vec::new()) };
        let mut finder = Finder { starts: line_starts(text), found: Vec::new() };
        finder.visit_program(&program);
        Self(finder.found)
    }

    /// The call that declares the test of a line.
    fn at(&self, line: usize) -> Option<&Declared> {
        let around = self.0.iter().filter(|one| (one.start..=one.first).contains(&line));
        // A suite can start on the same line.
        around.min_by_key(|one| one.last - one.first)
    }

    /// The line on which the call ends that declares the test of a line.
    pub fn end_of(&self, line: usize) -> Option<usize> {
        self.at(line).map(|one| one.end)
    }

    /// Which of the lines `tests` are declared on have a test from before that the change edits, where
    /// `added` are the lines that the file gains, and `before` is what it declared without them. That is
    /// a test whose function holds an added line. One that is declared on an added line itself is from
    /// before when the file had as many with its title, at least: the change can have moved it, or put it
    /// into a suite. Otherwise nothing tells which of them is new, as for a title that is computed.
    pub fn edited(&self, before: &Self, tests: &Lines, added: &Lines) -> Lines {
        let (now, before) = (self.titles(), before.titles());
        let is_kept = |title: &String| before.get(title.as_str()).is_some_and(|count| *count >= now[title.as_str()]);
        let is_edited = |line: &&usize| match self.at(**line) {
            Some(one) if added.contains(*line) => one.title.as_ref().is_some_and(is_kept),
            Some(one) => added.range(one.first..=one.last).next().is_some(),
            None => false,
        };
        tests.iter().filter(is_edited).copied().collect()
    }

    /// How many of the calls have each title.
    fn titles(&self) -> HashMap<&str, usize> {
        let mut counts = HashMap::new();
        for title in self.0.iter().filter_map(|one| one.title.as_deref()) {
            *counts.entry(title).or_default() += 1;
        }
        counts
    }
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
            let title = match node.arguments.first() {
                Some(Argument::StringLiteral(text)) => Some(text.value.display().to_string()),
                Some(Argument::TemplateLiteral(text)) => text.single_quasi().map(|text| text.display().to_string()),
                _ => None,
            };
            let (start, end) = (line(node.span.start), line(node.span.end - 1));
            self.found.push(Declared { start, end, first: line(span.start), last: line(span.end - 1), title });
        }
        walk::walk_call_expression(self, node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = "test(\"a\", () => {});\ntest.each([1])(\"b %i\", () => {});\ndescribe(\"c\", () => {\n  test(\"d\", () => {});\n});\ntest(`e`, () => {});\n";

    fn edited(text: &str, tests: &[usize], added: &[usize]) -> Vec<usize> {
        let (before, now) = (Declarations::of("a.test.ts", BEFORE), Declarations::of("a.test.ts", text));
        now.edited(&before, &tests.iter().copied().collect(), &added.iter().copied().collect()).into_iter().collect()
    }

    #[test]
    fn finds_the_tests_that_hold_an_added_line() {
        let text = "describe(\"a\", () => {\n  test(\"b\", () => {\n    c();\n  });\n  test.each([\n    [1],\n  ])(\"d\", () => {\n    e();\n  });\n});\n";
        let edited = |added: usize| edited(text, &[2, 5], &[added]);
        assert_eq!([edited(3), edited(8), edited(6), edited(10)], [vec![2], vec![5], vec![], vec![]]);
    }

    #[test]
    fn finds_the_tests_from_before_on_the_lines_that_a_file_gains() {
        // Other words around a title, a table with more rows, another suite, and other quotes.
        let moved = "describe(\"f\", () => {\n  test(\"d\", async () => {});\n  test.each([1, 2])(\"b %i\", () => {});\n  test.skip(\"a\", () => {});\n  test(\n    \"e\",\n    () => {},\n  );\n});\n";
        assert_eq!(edited(moved, &[2, 3, 4, 5], &[1, 2, 3, 4, 5, 9]), [2, 3, 4, 5]);
        // A new title, a computed one, and one that the file has more often now.
        let new =
            "test(\"g\", () => {});\ntest(`a${1}`, () => {});\ntest(name, () => {});\ntest(\"d\", () => {});\ntest(\"d\", () => {});\n";
        assert_eq!(edited(new, &[1, 2, 3, 4, 5], &[1, 2, 3, 4, 5]), Vec::<usize>::new());
        assert_eq!(edited("test(\"a\", () => {", &[1], &[1]), Vec::<usize>::new());
    }

    #[test]
    fn finds_where_the_call_ends_that_declares_a_test() {
        let text = "test(\"a\", () => {\n  b();\n}, 100);\nconst c = 1;\ndescribe(\"d\", () => { test(`e`, () => {}); });\nfor (const f of g) {\n  test(f, h);\n}\n";
        let declared = Declarations::of("a.test.ts", text);
        assert_eq!([1, 4, 5, 7].map(|line| declared.end_of(line)), [Some(3), None, Some(5), None]);
        assert_eq!(Declarations::of("a.test.ts", "test(\"a\", () => {").end_of(1), None);
    }
}
