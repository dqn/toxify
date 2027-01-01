use std::collections::{HashMap, HashSet};
use std::mem::{Discriminant, discriminant, replace};

use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span};
use oxc_syntax::number::ToJsString;
use oxc_syntax::operator::{LogicalOperator, UnaryOperator, UpdateOperator};
use oxc_syntax::scope::ScopeFlags;
use regex::Regex;

use crate::edit::Edit;
use crate::regex_cut::{shorter_flags, shorter_patterns, shorter_regexes};
use crate::syntax::{Lines, line_at, line_starts, parse, parses_with};
use crate::text::{group_by, is_space, pattern};

/// A file with one change in it.
#[derive(Debug)]
pub struct Variant {
    /// The line the replaced code starts on.
    pub line: usize,
    pub from: String,
    pub to: String,
    pub edit: Edit,
    /// Another edit after which the code does the same, for the type check, which can tell them apart.
    pub alike: Option<Edit>,
}

fn other_operator(operator: &str) -> Option<&'static str> {
    Some(match operator {
        "===" => "!==",
        "!==" => "===",
        "==" => "!=",
        "!=" => "==",
        "+" => "-",
        "-" => "+",
        "*" => "/",
        "/" | "%" | "**" => "*",
        "&" | "^" => "|",
        "|" => "&",
        "<<" | ">>>" => ">>",
        ">>" => "<<",
        "+=" => "-=",
        "-=" => "+=",
        "*=" => "/=",
        "/=" | "%=" | "**=" => "*=",
        "&=" | "^=" => "|=",
        "|=" => "&=",
        "<<=" | ">>>=" => ">>=",
        ">>=" => "<<=",
        "&&=" | "||=" | "??=" => "=",
        _ => return None,
    })
}

fn counterpart(method: &str) -> Option<&'static str> {
    Some(match method {
        "some" => "every",
        "every" => "some",
        "startsWith" => "endsWith",
        "endsWith" => "startsWith",
        "min" => "max",
        "max" => "min",
        "floor" => "ceil",
        "ceil" => "floor",
        "toUpperCase" => "toLowerCase",
        "toLowerCase" => "toUpperCase",
        "padStart" => "padEnd",
        "padEnd" => "padStart",
        "trimStart" => "trimEnd",
        "trimEnd" => "trimStart",
        _ => return None,
    })
}

const CONDITIONS: [&str; 10] = ["===", "!==", "==", "!=", "<", "<=", ">", ">=", "in", "instanceof"];
const EITHER: [&str; 2] = ["true", "false"];
const PREDICATES: [&str; 7] = ["some", "every", "startsWith", "endsWith", "includes", "has", "test"];

pattern! {
    COMMENT = r"/\*(?s:.)*?\*/|//[^\n\r\u{2028}\u{2029}]*";
    WORDS = r"[A-Za-z']+";
    ENGLISH = r"(?i-u:\b(a|an|and|are|as|be|by|for|from|has|in|is|it|no|not|of|on|or|that|the|this|to|with)\b)";
    CODE = r"=>|[{}<>]| = |;[\s\u{feff}]*$";
    BLOCK = r"^\{";
    STATEMENT = r"^(\{|(async\s+)?function\b|class\b)";
}

/// The file with one thing on `lines` changed at a time. What would keep a loop from ending is left
/// out, as are changes that the removal of a line makes too, and changes to text for people to read.
pub fn variants(file: &str, text: &str, lines: &Lines) -> Vec<Variant> {
    let allocator = Allocator::default();
    let Some(program) = parse(&allocator, file, text) else { return Vec::new() };
    let mut finder = Finder {
        text,
        starts: line_starts(text),
        lines,
        found: Vec::new(),
        seen: HashSet::new(),
        fixed: HashSet::new(),
        tested: HashSet::new(),
        settled: HashSet::new(),
        awaited: HashSet::new(),
        steps: HashSet::new(),
        returned: Returned::Unknown,
        statements: HashSet::new(),
        read_as_statements: HashMap::new(),
        in_options: false,
    };
    finder.visit_program(&program);
    let found = finder.found;
    let parsing = parses_with(file, text, &found.iter().map(|one| &one.edit).collect::<Vec<_>>());
    found.into_iter().zip(parsing).filter_map(|(one, parses)| parses.then_some(one)).collect()
}

struct Finder<'t> {
    text: &'t str,
    starts: Vec<usize>,
    lines: &'t Lines,
    found: Vec<Variant>,
    /// What the changes so far give.
    seen: HashSet<(usize, usize, Vec<u8>)>,
    /// Strings that name something for the language, and parts of messages.
    fixed: HashSet<Span>,
    /// Conditions and their parts, of which it only matters whether they hold.
    tested: HashSet<Span>,
    /// Parts of an expression that a change of the whole makes true and false.
    settled: HashSet<Span>,
    /// What a loop waits for.
    awaited: HashSet<Span>,
    /// What the update of a `for` gives a variable, as in `i = i + 1`.
    steps: HashSet<Span>,
    /// What the function around returns.
    returned: Returned,
    /// Expressions that are statements: their value is not used.
    statements: HashSet<Span>,
    /// The places where code is read as a statement, and how it starts then: with `{` where an arrow
    /// function starts what it gives, and also with `function` or `class` where a statement starts.
    read_as_statements: HashMap<u32, &'static Regex>,
    /// Whether the code is the options of an `import()`, which name something as the attributes of an
    /// `import` do: their strings and the properties of their objects are left alone.
    in_options: bool,
}

impl<'t> Finder<'t> {
    fn code(&self, span: Span) -> &'t str {
        &self.text[span.start as usize..span.end as usize]
    }

    fn replace(&mut self, span: Span, to: &str) {
        self.replace_from(span, to, span.start);
    }

    /// Leave one side of a `?:`, on the lines it is on, as the errors of a file go by their lines.
    fn only(&self, whole: Span, side: Span) -> Edit {
        let breaks = |start: u32, end: u32| "\n".repeat(self.code(Span::new(start, end)).matches('\n').count());
        let to = format!("({}{}{})", breaks(whole.start, side.start), self.code(side), breaks(side.end, whole.end));
        Edit::new(whole.start as usize, whole.end as usize, to)
    }

    /// `start` tells the line, where that is not the one the span starts on.
    fn replace_from(&mut self, span: Span, to: &str, start: u32) {
        let line = line_at(&self.starts, start as usize);
        if !self.lines.contains(&line) {
            return;
        }
        let edit = Edit::new(span.start as usize, span.end as usize, self.apart(span, &self.as_expression(span, to)));
        if edit.result(self.text).is_some_and(|result| self.seen.insert(result)) {
            self.found.push(Variant { line, from: self.code(span).to_owned(), to: to.to_owned(), edit, alike: None });
        }
    }

    /// The code to put in place of a span, with a blank where it would join what is beside it.
    fn apart(&self, span: Span, to: &str) -> String {
        let (before, after) = (self.text[..span.start as usize].chars().next_back(), self.text[span.end as usize..].chars().next());
        let blank = |pair: Option<(char, char)>| if pair.is_some_and(joins) { " " } else { "" };
        [blank(before.zip(to.chars().next())), to, blank(to.chars().next_back().zip(after))].concat()
    }

    /// The code to put in place of a span, in parentheses where it would be read as a statement. The change
    /// is called the same with them.
    fn as_expression(&self, span: Span, to: &str) -> String {
        if !self.read_as_statements.get(&span.start).is_some_and(|start| start.is_match(to)) {
            return to.to_owned();
        }
        // The ID has the place of the first difference: a blank keeps it where the code starts with `(` too.
        let blank = if self.code(span).starts_with('(') { " " } else { "" };
        format!("{blank}({to})")
    }

    /// Put what an array or an object copies in its place, in parentheses unless it reads as one whatever
    /// is beside it. The change is called the same with them.
    fn replace_by_copied(&mut self, span: Span, copied: &Expression) {
        let code = self.code(copied.span());
        if is_whole(copied) {
            return self.replace(span, code);
        }
        let count = self.found.len();
        self.replace(span, &format!("({code})"));
        self.found[count..].iter_mut().for_each(|added| added.to = code.to_owned());
    }

    /// Replace the first `from` between two parts of an expression, other than in a comment.
    fn replace_between(&mut self, start: u32, end: u32, from: &str, to: &str) {
        let between = COMMENT.replace_all(self.code(Span::new(start, end)), |found: &regex::Captures| " ".repeat(found[0].len()));
        if let Some(at) = between.find(from) {
            let at = start + at as u32;
            self.replace(Span::new(at, at + from.len() as u32), to);
        }
    }

    /// Whether nothing else is on the line, other than what ends a statement or an element.
    fn is_line(&self, span: Span) -> bool {
        let (start, end) = (span.start as usize, span.end as usize);
        let line = line_at(&self.starts, start);
        if line != line_at(&self.starts, end - 1) {
            return false;
        }
        let after = &self.text[end..self.starts.get(line).copied().unwrap_or(self.text.len())];
        let around = self.text[self.starts[line - 1]..start].chars().chain(after.chars()).filter(|c| !is_space(*c));
        matches!(around.collect::<String>().as_str(), "" | "," | ";")
    }

    fn swap(&mut self, operator: &str, left: Span, right: Span) {
        if let Some(other) = other_operator(operator) {
            self.replace_between(left.end, right.start, operator, other);
        }
    }

    fn settle(&mut self, value: Span, results: &[&str]) {
        for result in results {
            self.replace(value, result);
        }
    }

    /// Settle an expression, unless a change of what it is a part of does, or a loop waits for it.
    fn settle_alone(&mut self, value: Span, results: &[&str]) {
        if !self.settled.contains(&value) && !self.awaited.contains(&value) {
            self.settle(value, results);
        }
    }

    /// Note a condition, and settle one that is not settled as the expression that it is.
    fn test(&mut self, test: &Expression) {
        let span = bare(test);
        self.tested.insert(span);
        if matches!(results_of(test), Some(results) if results == EITHER) {
            self.settle(span, &EITHER);
        }
    }

    fn await_loop(&mut self, test: &Expression) {
        self.tested.insert(bare(test));
        self.awaited.insert(bare(test));
    }

    /// Leave alone each part of the update of a `for`, which would not end without it.
    fn fix_update(&mut self, update: &Expression) {
        match update.without_parentheses() {
            Expression::SequenceExpression(parts) => parts.expressions.iter().for_each(|part| self.fix_update(part)),
            Expression::AssignmentExpression(part) => {
                self.fixed.insert(part.span);
                self.steps.insert(bare(&part.right));
            }
            part => {
                self.fixed.insert(part.span());
            }
        }
    }

    fn exchange(&mut self, arguments: &[Argument]) {
        for same in group_by(arguments, |argument| kind_of(argument)).into_values() {
            for (index, argument) in same.iter().enumerate() {
                let other = same.get(index + 1).or_else(|| same.get(index.checked_sub(1)?));
                if let Some(other) = other {
                    self.replace(argument.span(), self.code(other.span()));
                }
            }
        }
    }

    fn remove_each(&mut self, list: Span, parts: &[Option<Span>]) {
        for (index, part) in parts.iter().enumerate() {
            let Some(part) = part.filter(|part| !self.is_line(*part)) else { continue };
            let next = parts.get(index + 1).copied().flatten();
            let previous = index.checked_sub(1).and_then(|before| parts[before]);
            if let Some(next) = next {
                self.replace(Span::new(part.start, next.start), "");
            } else if let Some(previous) = previous {
                self.replace_from(Span::new(previous.end, part.end), "", part.start);
            } else if parts.len() == 1 {
                self.replace_from(Span::new(list.start + 1, list.end - 1), "", part.start);
            }
        }
    }

    fn remove_statement(&mut self, statement: Span) {
        if !self.is_line(statement) {
            self.replace(statement, ";");
        }
    }

    /// Change what a function returns to what is the least of its kind.
    fn empty(&mut self, value: &Expression) {
        let value = value.without_parentheses();
        let span = value.span();
        let empty = match value {
            Expression::ArrayExpression(array) if array.elements.is_empty() => return,
            Expression::ArrayExpression(_) => "[]",
            value if is_condition(value) => return self.settle(span, results_of(value).unwrap_or(&EITHER)),
            Expression::ConditionalExpression(_)
            | Expression::StringLiteral(_)
            | Expression::TemplateLiteral(_)
            | Expression::NumericLiteral(_)
            | Expression::BooleanLiteral(_) => return,
            _ => match self.returned {
                Returned::Text => "\"\"",
                Returned::Number => "0",
                Returned::List => "[]",
                Returned::Condition => return self.settle(span, results_of(value).unwrap_or(&EITHER)),
                Returned::Unknown if is_result(value) && self.code(span) != "undefined" => "undefined",
                Returned::Unknown => return,
            },
        };
        self.replace(span, empty);
    }

    /// Visit a function, which has a return type of its own.
    fn within(&mut self, kind: Option<&TSTypeAnnotation>, is_async: bool, visit: impl FnOnce(&mut Self)) {
        let returned = kind.map_or(Returned::Unknown, |kind| returned_by(&kind.type_annotation, is_async));
        let around = replace(&mut self.returned, returned);
        visit(self);
        self.returned = around;
    }

    fn empty_string(&mut self, span: Span, content: &str, quotes: &str) {
        if !content.is_empty() && !self.fixed.contains(&span) && !self.in_options && !is_prose(content) {
            self.replace(span, quotes);
        }
    }

    /// Have a regex match once where it matches each time.
    fn replace_once(&mut self, regex: Span) {
        if let Some((pattern, flags)) = self.code(regex).rsplit_once('/').filter(|(_, flags)| flags.contains('g')) {
            self.replace(regex, &format!("{pattern}/{}", flags.replace('g', "")));
        }
    }

    /// Change the regex that `RegExp` is given as a string or a template, as a literal is changed.
    fn cut_pattern(&mut self, arguments: &[Argument]) {
        let Some(pattern) = arguments.first() else { return };
        let (span, start) = (pattern.span(), pattern.span().start as usize);
        let pieces = match pattern {
            Argument::StringLiteral(_) => Vec::from_iter(Some(1..span.size() as usize - 1)),
            Argument::TemplateLiteral(template) => {
                let bounds = template.expressions.iter().map(|put_in| (put_in.span().start as usize, put_in.span().end as usize));
                let bounds = bounds.map(|(from, to)| (self.text[..from].rfind("${"), self.text[to..].find('}').map(|at| to + at + 1)));
                let mut from = 1;
                let mut pieces = Vec::new();
                for (end, next) in bounds {
                    let (Some(end), Some(next)) = (end, next) else { return };
                    pieces.push(from..end - start);
                    from = next - start;
                }
                pieces.push(from..span.size() as usize - 1);
                // A comment beside what is put in can hold what was looked for.
                let same = pieces.len() == template.quasis.len()
                    && pieces
                        .iter()
                        .zip(&template.quasis)
                        .all(|(piece, quasi)| self.code(span).get(piece.clone()) == Some(quasi.value.raw.as_str()));
                if !same {
                    return;
                }
                pieces
            }
            _ => return,
        };
        let flags = match arguments.get(1) {
            Some(Argument::StringLiteral(flags)) => flags.value.as_str().map(|value| (flags.span, value)),
            _ => None,
        };
        for shorter in shorter_patterns(self.code(span), &pieces, flags.map_or("", |(_, flags)| flags)).unwrap_or_default() {
            self.replace(span, &shorter);
        }
        if let Some((span, flags)) = flags.filter(|(span, flags)| span.size() as usize == flags.len() + 2) {
            let quote = &self.code(span)[..1];
            shorter_flags(flags)
                .iter()
                .filter(|flags| !flags.is_empty())
                .for_each(|flags| self.replace(span, &format!("{quote}{flags}{quote}")));
        }
    }

    fn fix_arguments(&mut self, arguments: &[Argument]) {
        self.fixed.extend(arguments.iter().map(GetSpan::span));
    }
}

impl<'a> Visit<'a> for Finder<'_> {
    fn visit_import_declaration(&mut self, node: &ImportDeclaration<'a>) {
        self.fixed.insert(node.source.span);
        walk::walk_import_declaration(self, node);
    }

    fn visit_export_from_declaration(&mut self, node: &ExportFromDeclaration<'a>) {
        self.fixed.insert(node.source.span);
        walk::walk_export_from_declaration(self, node);
    }

    fn visit_export_all_declaration(&mut self, node: &ExportAllDeclaration<'a>) {
        self.fixed.insert(node.source.span);
        walk::walk_export_all_declaration(self, node);
    }

    fn visit_import_expression(&mut self, node: &ImportExpression<'a>) {
        self.fixed.insert(node.source.span());
        self.visit_expression(&node.source);
        let around = replace(&mut self.in_options, true);
        node.options.iter().for_each(|options| self.visit_expression(options));
        self.in_options = around;
    }

    fn visit_import_attribute(&mut self, node: &ImportAttribute<'a>) {
        self.fixed.extend([node.key.span(), node.value.span]);
        walk::walk_import_attribute(self, node);
    }

    fn visit_ts_external_module_reference(&mut self, node: &TSExternalModuleReference<'a>) {
        self.fixed.insert(node.expression.span);
        walk::walk_ts_external_module_reference(self, node);
    }

    fn visit_ts_external_module_declaration(&mut self, node: &TSExternalModuleDeclaration<'a>) {
        self.fixed.insert(node.id.span);
        walk::walk_ts_external_module_declaration(self, node);
    }

    fn visit_ts_literal_type(&mut self, node: &TSLiteralType<'a>) {
        self.fixed.insert(node.literal.span());
        if let TSLiteral::UnaryExpression(unary) = &node.literal {
            self.fixed.insert(unary.argument.span());
        }
        walk::walk_ts_literal_type(self, node);
    }

    fn visit_ts_import_type(&mut self, node: &TSImportType<'a>) {
        self.fixed.insert(node.source.span);
        walk::walk_ts_import_type(self, node);
    }

    fn visit_ts_enum_member(&mut self, node: &TSEnumMember<'a>) {
        self.fixed.insert(node.id.span());
        walk::walk_ts_enum_member(self, node);
    }

    fn visit_ts_property_signature(&mut self, node: &TSPropertySignature<'a>) {
        self.fixed.insert(node.key.span());
        walk::walk_ts_property_signature(self, node);
    }

    fn visit_property_definition(&mut self, node: &PropertyDefinition<'a>) {
        if node.r#type == PropertyDefinitionType::PropertyDefinition {
            self.fixed.insert(node.key.span());
        }
        walk::walk_property_definition(self, node);
    }

    fn visit_method_definition(&mut self, node: &MethodDefinition<'a>) {
        if node.r#type == MethodDefinitionType::MethodDefinition {
            self.fixed.insert(node.key.span());
        }
        walk::walk_method_definition(self, node);
    }

    fn visit_object_property(&mut self, node: &ObjectProperty<'a>) {
        self.fixed.insert(node.key.span());
        walk::walk_object_property(self, node);
    }

    fn visit_object_method_property(&mut self, node: &ObjectMethodProperty<'a>) {
        self.fixed.insert(node.key.span());
        walk::walk_object_method_property(self, node);
    }

    fn visit_binding_property(&mut self, node: &BindingProperty<'a>) {
        self.fixed.insert(node.key.span());
        walk::walk_binding_property(self, node);
    }

    fn visit_assignment_target_property_property(&mut self, node: &AssignmentTargetPropertyProperty<'a>) {
        self.fixed.insert(node.name.span());
        walk::walk_assignment_target_property_property(self, node);
    }

    fn visit_directive(&mut self, _: &Directive<'a>) {}

    fn visit_expression_statement(&mut self, node: &ExpressionStatement<'a>) {
        let mut expression = &node.expression;
        if let Expression::AwaitExpression(waits) = expression {
            expression = &waits.argument;
        }
        let used = if let Expression::ChainExpression(chain) = expression { chain.expression.span() } else { expression.span() };
        self.statements.insert(used);
        self.read_as_statements.insert(node.span.start, &STATEMENT);
        self.remove_statement(node.span);
        walk::walk_expression_statement(self, node);
    }

    fn visit_throw_statement(&mut self, node: &ThrowStatement<'a>) {
        match &node.argument {
            Expression::CallExpression(call) => self.fix_arguments(&call.arguments),
            Expression::NewExpression(new) => self.fix_arguments(&new.arguments),
            _ => {}
        }
        self.remove_statement(node.span);
        walk::walk_throw_statement(self, node);
    }

    fn visit_return_statement(&mut self, node: &ReturnStatement<'a>) {
        if let Some(argument) = &node.argument {
            self.empty(argument);
        }
        walk::walk_return_statement(self, node);
    }

    fn visit_function(&mut self, node: &Function<'a>, flags: ScopeFlags) {
        self.within(node.return_type.as_deref(), node.r#async, |finder| walk::walk_function(finder, node, flags));
    }

    fn visit_arrow_function_expression(&mut self, node: &ArrowFunctionExpression<'a>) {
        self.within(node.return_type.as_deref(), node.r#async, |finder| {
            if let Some(value) = node.body.as_expression() {
                finder.read_as_statements.insert(value.span().start, &BLOCK);
                finder.empty(value);
            }
            walk::walk_arrow_function_expression(finder, node);
        });
    }

    fn visit_if_statement(&mut self, node: &IfStatement<'a>) {
        self.test(&node.test);
        walk::walk_if_statement(self, node);
    }

    fn visit_conditional_expression(&mut self, node: &ConditionalExpression<'a>) {
        let test = bare(&node.test);
        self.tested.insert(test);
        let results = results_of(&node.test).unwrap_or(&EITHER);
        for (to, side) in [("true", &node.consequent), ("false", &node.alternate)] {
            if !results.contains(&to) {
                continue;
            }
            let count = self.found.len();
            self.replace(test, to);
            let alike = self.only(node.span, side.span());
            self.found[count..].iter_mut().for_each(|added| added.alike = Some(alike.clone()));
        }
        walk::walk_conditional_expression(self, node);
    }

    fn visit_while_statement(&mut self, node: &WhileStatement<'a>) {
        self.await_loop(&node.test);
        walk::walk_while_statement(self, node);
    }

    fn visit_do_while_statement(&mut self, node: &DoWhileStatement<'a>) {
        self.await_loop(&node.test);
        walk::walk_do_while_statement(self, node);
    }

    fn visit_for_statement(&mut self, node: &ForStatement<'a>) {
        node.test.iter().for_each(|test| self.await_loop(test));
        node.update.iter().for_each(|update| self.fix_update(update));
        walk::walk_for_statement(self, node);
    }

    fn visit_array_expression(&mut self, node: &ArrayExpression<'a>) {
        match node.elements.as_slice() {
            [] => self.replace(node.span, "[undefined]"),
            [ArrayExpressionElement::SpreadElement(all)] => self.replace_by_copied(node.span, &all.argument),
            _ => {}
        }
        let parts = node.elements.iter().map(|element| (!element.is_elision()).then(|| element.span()));
        self.remove_each(node.span, &parts.collect::<Vec<_>>());
        walk::walk_array_expression(self, node);
    }

    fn visit_object_expression(&mut self, node: &ObjectExpression<'a>) {
        if !self.in_options {
            if let [ObjectPropertyKind::SpreadProperty(all)] = node.properties.as_slice() {
                self.replace_by_copied(node.span, &all.argument);
            }
            self.remove_each(node.span, &node.properties.iter().map(|property| Some(property.span())).collect::<Vec<_>>());
        }
        walk::walk_object_expression(self, node);
    }

    fn visit_logical_expression(&mut self, node: &LogicalExpression<'a>) {
        let (left, right) = (node.left.span(), node.right.span());
        let is_tested = self.tested.contains(&node.span);
        if is_tested || (is_condition(&node.left) && is_condition(&node.right)) {
            self.settle_alone(node.span, results_of_logical(node.operator));
        }
        self.replace(node.span, self.code(left));
        self.replace(node.span, self.code(right));
        if is_tested {
            self.tested.extend([bare(&node.left), bare(&node.right)]);
        } else if !is_condition(&node.left) && !is_nothing(&node.right) {
            match node.operator {
                LogicalOperator::Coalesce => self.replace_between(left.end, right.start, "??", "||"),
                LogicalOperator::Or => self.replace_between(left.end, right.start, "||", "??"),
                LogicalOperator::And => {}
            }
        }
        if node.operator != LogicalOperator::Coalesce {
            self.settled.extend([bare(&node.left), bare(&node.right)]);
        }
        walk::walk_logical_expression(self, node);
    }

    fn visit_binary_expression(&mut self, node: &BinaryExpression<'a>) {
        let (left, right) = (node.left.span(), node.right.span());
        let operator = node.operator.as_str();
        if let Some((results, operators)) = moves_of(node) {
            self.settle_alone(node.span, results);
            if node.operator.is_equality() {
                // The changes of the result do what another value to compare with does.
                self.fixed.extend([bare(&node.left), bare(&node.right)]);
            }
            if !self.awaited.contains(&node.span) {
                operators.iter().for_each(|other| self.replace_between(left.end, right.start, operator, other));
            } else if node.operator.is_equality() {
                self.swap(operator, left, right);
            } else if let Some(boundary) = operators.first() {
                self.replace_between(left.end, right.start, operator, boundary);
            }
        } else if self.steps.contains(&node.span) {
            // The loop would go the other way, or stay where it is.
        } else if operator != "+" || !(is_text(&node.left) || is_text(&node.right)) {
            self.swap(operator, left, right);
        } else if self.fixed.contains(&node.span) {
            self.fixed.extend([bare(&node.left), bare(&node.right)]);
        } else if !matches!(node.right, Expression::StringLiteral(_) | Expression::TemplateLiteral(_)) && !has_prose(&node.left) {
            self.replace(node.span, self.code(left));
        }
        walk::walk_binary_expression(self, node);
    }

    fn visit_private_in_expression(&mut self, node: &PrivateInExpression<'a>) {
        self.settle_alone(node.span, &EITHER);
        walk::walk_private_in_expression(self, node);
    }

    fn visit_assignment_expression(&mut self, node: &AssignmentExpression<'a>) {
        if !self.fixed.contains(&node.span) {
            self.swap(node.operator.as_str(), node.left.span(), node.right.span());
        }
        walk::walk_assignment_expression(self, node);
    }

    fn visit_update_expression(&mut self, node: &UpdateExpression<'a>) {
        if !self.fixed.contains(&node.span) {
            let other = if node.operator == UpdateOperator::Increment { "--" } else { "++" };
            let argument = node.argument.span();
            if !self.statements.contains(&node.span) {
                let (operator, code) = (node.operator.as_str(), self.code(argument));
                let other = if node.prefix { format!("{code}{operator}") } else { format!("{operator}{code}") };
                self.replace(node.span, &other);
            }
            let (start, end) = if node.prefix { (node.span.start, argument.start) } else { (argument.end, node.span.end) };
            self.replace_between(start, end, node.operator.as_str(), other);
        }
        walk::walk_update_expression(self, node);
    }

    fn visit_unary_expression(&mut self, node: &UnaryExpression<'a>) {
        let argument = node.argument.span();
        match node.operator {
            UnaryOperator::LogicalNot => {
                if self.awaited.contains(&node.span) {
                    self.replace(node.span, self.code(argument));
                }
                self.settle_alone(node.span, &EITHER);
                self.tested.insert(bare(&node.argument));
                self.settled.insert(bare(&node.argument));
            }
            UnaryOperator::UnaryNegation | UnaryOperator::UnaryPlus | UnaryOperator::BitwiseNot if !self.fixed.contains(&argument) => {
                if self.fixed.contains(&node.span) {
                    self.fixed.insert(argument);
                } else {
                    self.replace(node.span, self.code(argument));
                }
            }
            _ => {}
        }
        walk::walk_unary_expression(self, node);
    }

    fn visit_await_expression(&mut self, node: &AwaitExpression<'a>) {
        self.replace(node.span, self.code(node.argument.span()));
        walk::walk_await_expression(self, node);
    }

    fn visit_computed_member_expression(&mut self, node: &ComputedMemberExpression<'a>) {
        if node.optional {
            self.replace_between(node.object.span().end, node.expression.span().start, "?.", "");
        }
        walk::walk_computed_member_expression(self, node);
    }

    fn visit_static_member_expression(&mut self, node: &StaticMemberExpression<'a>) {
        if node.optional {
            self.replace_between(node.object.span().end, node.property.span.start, "?.", ".");
        }
        walk::walk_static_member_expression(self, node);
    }

    fn visit_private_field_expression(&mut self, node: &PrivateFieldExpression<'a>) {
        if node.optional {
            self.replace_between(node.object.span().end, node.field.span.start, "?.", ".");
        }
        walk::walk_private_field_expression(self, node);
    }

    fn visit_call_expression(&mut self, node: &CallExpression<'a>) {
        if node.optional {
            let end = node.type_arguments.as_ref().map_or(node.span.end, |arguments| arguments.span.start);
            self.replace_between(node.callee.span().end, end, "?.", "");
        }
        if let Some((object, property, name)) = method_of(&node.callee) {
            if let Some(other) = counterpart(name) {
                self.replace(property, other);
            } else if PREDICATES.contains(&name) {
                self.settle_alone(node.span, &EITHER);
            } else if !self.statements.contains(&node.span) && !is_namespace(self.code(object)) {
                self.replace(node.span, self.code(object));
            }
            if let ("replace", Some(Argument::RegExpLiteral(regex))) = (name, node.arguments.first()) {
                self.replace_once(regex.span);
            }
        }
        if node.callee.is_specific_id("RegExp") {
            self.cut_pattern(&node.arguments);
        }
        self.exchange(&node.arguments);
        walk::walk_call_expression(self, node);
    }

    fn visit_new_expression(&mut self, node: &NewExpression<'a>) {
        if node.callee.is_specific_id("RegExp") {
            self.cut_pattern(&node.arguments);
        }
        self.exchange(&node.arguments);
        walk::walk_new_expression(self, node);
    }

    fn visit_reg_exp_literal(&mut self, node: &RegExpLiteral<'a>) {
        for shorter in shorter_regexes(self.code(node.span)) {
            self.replace(node.span, &shorter);
        }
    }

    fn visit_string_literal(&mut self, node: &StringLiteral<'a>) {
        if node.value.is_empty() && !self.fixed.contains(&node.span) && !self.in_options {
            self.replace(node.span, "\"karaburi\"");
        }
        self.empty_string(node.span, &node.value.display().to_string(), "\"\"");
    }

    fn visit_big_int_literal(&mut self, node: &BigIntLiteral<'a>) {
        if let Some(next) =
            node.value.parse::<i128>().ok().and_then(|value| value.checked_add(1)).filter(|_| !self.fixed.contains(&node.span))
        {
            self.replace(node.span, &format!("{next}n"));
        }
    }

    fn visit_boolean_literal(&mut self, node: &BooleanLiteral) {
        if !self.fixed.contains(&node.span) {
            self.replace(node.span, if node.value { "false" } else { "true" });
        }
    }

    fn visit_numeric_literal(&mut self, node: &NumericLiteral<'a>) {
        let next = node.value + 1.0;
        if !self.fixed.contains(&node.span) && next != node.value {
            self.replace(node.span, &next.to_js_string());
        }
    }

    fn visit_template_literal(&mut self, node: &TemplateLiteral<'a>) {
        let content = node.quasis.iter().map(|quasi| quasi.value.raw.as_str()).collect::<Vec<_>>().join("x");
        self.empty_string(node.span, &content, "``");
        walk::walk_template_literal(self, node);
    }
}

/// Whether two characters side by side are read as one token: as a name, or as `++` or `--`.
fn joins((one, other): (char, char)) -> bool {
    let is_of_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    if is_of_name(one) { is_of_name(other) } else { one == other && matches!(one, '+' | '-') }
}

/// Whether an expression reads as one whatever is beside it, as a name or a call does.
fn is_whole(value: &Expression) -> bool {
    matches!(
        value,
        Expression::Identifier(_)
            | Expression::ThisExpression(_)
            | Expression::ParenthesizedExpression(_)
            | Expression::ArrayExpression(_)
            | Expression::StringLiteral(_)
            | Expression::TemplateLiteral(_)
            | Expression::CallExpression(_)
            | Expression::ComputedMemberExpression(_)
            | Expression::StaticMemberExpression(_)
            | Expression::PrivateFieldExpression(_)
    )
}

/// Where an expression is, without the parentheses around it.
fn bare(value: &Expression) -> Span {
    value.without_parentheses().span()
}

/// What a method is called on, and the span and the name of the method, without the `#` of a private one.
fn method_of<'e>(callee: &'e Expression) -> Option<(Span, Span, &'e str)> {
    match callee {
        Expression::StaticMemberExpression(member) => Some((member.object.span(), member.property.span, member.property.name.as_str())),
        Expression::PrivateFieldExpression(member) => {
            let name = Span::new(member.field.span.start + 1, member.field.span.end);
            Some((member.object.span(), name, member.field.name.as_str()))
        }
        _ => None,
    }
}

/// Whether a name is one of what only has the methods, such as `Object`.
fn is_namespace(code: &str) -> bool {
    code.starts_with(|first: char| first.is_ascii_uppercase()) && code.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn is_condition(value: &Expression) -> bool {
    match value.without_parentheses() {
        Expression::BinaryExpression(binary) => CONDITIONS.contains(&binary.operator.as_str()),
        Expression::PrivateInExpression(_) => true,
        Expression::UnaryExpression(unary) => unary.operator == UnaryOperator::LogicalNot,
        Expression::LogicalExpression(logical) => is_condition(&logical.left) && is_condition(&logical.right),
        Expression::CallExpression(call) => method_of(&call.callee).is_some_and(|(_, _, name)| PREDICATES.contains(&name)),
        _ => false,
    }
}

/// Whether a value comes from somewhere else, and so can be none.
fn is_result(value: &Expression) -> bool {
    matches!(
        value,
        Expression::AwaitExpression(_)
            | Expression::CallExpression(_)
            | Expression::ChainExpression(_)
            | Expression::NewExpression(_)
            | Expression::Identifier(_)
            | Expression::ComputedMemberExpression(_)
            | Expression::StaticMemberExpression(_)
            | Expression::PrivateFieldExpression(_)
    )
}

/// Whether `||` and `??` most likely do the same with this on the right.
fn is_nothing(value: &Expression) -> bool {
    match value.without_parentheses() {
        Expression::NullLiteral(_) | Expression::ArrayExpression(_) | Expression::ObjectExpression(_) => true,
        Expression::BooleanLiteral(literal) => !literal.value,
        Expression::NumericLiteral(literal) => literal.value == 0.0,
        Expression::StringLiteral(literal) => literal.value.is_empty(),
        Expression::Identifier(name) => name.name == "undefined",
        _ => false,
    }
}

fn results_of_logical(operator: LogicalOperator) -> &'static [&'static str] {
    match operator {
        LogicalOperator::And => &["false"],
        LogicalOperator::Or => &["true"],
        LogicalOperator::Coalesce => &EITHER,
    }
}

/// The results to try of an expression that is changed in other ways too, which tell the rest.
fn results_of(value: &Expression) -> Option<&'static [&'static str]> {
    match value.without_parentheses() {
        Expression::LogicalExpression(logical) => Some(results_of_logical(logical.operator)),
        Expression::BinaryExpression(binary) => Some(moves_of(binary).map_or(&EITHER[..], |(results, _)| results)),
        _ => Some(&EITHER),
    }
}

/// The results and the other operators that find what any change of a comparison does, or None for
/// another operator. Of a relation, the first of them moves the boundary.
fn moves_of(node: &BinaryExpression) -> Option<(&'static [&'static str], &'static [&'static str])> {
    let operator = node.operator.as_str();
    let is_of_nothing = (is_count(&node.left) && is_zero(&node.right) && operator != "<")
        || (is_zero(&node.left) && is_count(&node.right) && operator != ">");
    let is_of_numbers = [&node.left, &node.right].into_iter().any(|side| is_count(side) || is_number(side));
    Some(match operator {
        ">" | "<" | "===" | "==" | "!==" | "!=" if is_of_nothing => (&EITHER, &[]),
        ">" => (&["false"], &[">=", "!="]),
        "<" => (&["false"], &["<=", "!="]),
        ">=" => (&["true"], &[">", "=="]),
        "<=" => (&["true"], &["<", "=="]),
        "===" | "==" if is_of_numbers => (&["false"], &["<=", ">="]),
        "!==" | "!=" if is_of_numbers => (&["true"], &["<", ">"]),
        other if CONDITIONS.contains(&other) => (&EITHER, &[]),
        _ => return None,
    })
}

fn is_number(value: &Expression) -> bool {
    match value.without_parentheses() {
        Expression::NumericLiteral(_) => true,
        Expression::UnaryExpression(unary) => unary.operator == UnaryOperator::UnaryNegation && is_number(&unary.argument),
        _ => false,
    }
}

fn is_zero(value: &Expression) -> bool {
    matches!(value.without_parentheses(), Expression::NumericLiteral(literal) if literal.value == 0.0)
}

/// Whether a value counts something, and so is never below 0.
fn is_count(value: &Expression) -> bool {
    matches!(value.without_parentheses(), Expression::StaticMemberExpression(member) if !member.optional && matches!(member.property.name.as_str(), "length" | "size"))
}

/// What a function returns, going by its type.
#[derive(Clone, Copy)]
enum Returned {
    Text,
    Number,
    List,
    Condition,
    Unknown,
}

fn returned_by(kind: &TSType, is_async: bool) -> Returned {
    match kind {
        TSType::TSStringKeyword(_) => Returned::Text,
        TSType::TSNumberKeyword(_) => Returned::Number,
        TSType::TSBooleanKeyword(_) | TSType::TSTypePredicate(_) => Returned::Condition,
        TSType::TSArrayType(_) => Returned::List,
        TSType::TSTypeOperatorType(of) => returned_by(&of.type_annotation, is_async),
        TSType::TSParenthesizedType(of) => returned_by(&of.type_annotation, is_async),
        TSType::TSTypeReference(named) => match &named.type_name {
            TSTypeName::IdentifierReference(name) if matches!(name.name.as_str(), "Array" | "ReadonlyArray") => Returned::List,
            TSTypeName::IdentifierReference(name) if is_async && name.name == "Promise" => {
                let of = named.type_arguments.as_ref().and_then(|arguments| arguments.params.first());
                of.map_or(Returned::Unknown, |of| returned_by(of, false))
            }
            _ => Returned::Unknown,
        },
        _ => Returned::Unknown,
    }
}

/// Whether an expression joins strings, going by what it is written with.
fn is_text(value: &Expression) -> bool {
    match value {
        Expression::TemplateLiteral(_) | Expression::StringLiteral(_) => true,
        Expression::ParenthesizedExpression(inner) => is_text(&inner.expression),
        Expression::BinaryExpression(binary) => binary.operator.as_str() == "+" && (is_text(&binary.left) || is_text(&binary.right)),
        _ => false,
    }
}

/// Whether joined strings are for people to read.
fn has_prose(value: &Expression) -> bool {
    match value {
        Expression::StringLiteral(text) => is_prose(&text.value.display().to_string()),
        Expression::TemplateLiteral(text) => {
            is_prose(&text.quasis.iter().map(|quasi| quasi.value.raw.as_str()).collect::<Vec<_>>().join("x"))
        }
        Expression::ParenthesizedExpression(inner) => has_prose(&inner.expression),
        Expression::BinaryExpression(binary) => has_prose(&binary.left) || has_prose(&binary.right),
        _ => false,
    }
}

/// Whether a string is an English phrase, as a message or a description is, and not code.
fn is_prose(text: &str) -> bool {
    WORDS.find_iter(text).nth(2).is_some() && ENGLISH.is_match(text) && !CODE.is_match(text)
}

/// The syntax kind of an argument. ESTree has one type for several that the parser tells apart.
#[derive(Eq, Hash, PartialEq)]
enum Kind<'a> {
    Literal,
    Member,
    Binary,
    Meta,
    Other(Discriminant<Argument<'a>>),
}

fn kind_of<'a>(argument: &Argument<'a>) -> Kind<'a> {
    match argument {
        Argument::BooleanLiteral(_)
        | Argument::NullLiteral(_)
        | Argument::NumericLiteral(_)
        | Argument::BigIntLiteral(_)
        | Argument::RegExpLiteral(_)
        | Argument::StringLiteral(_) => Kind::Literal,
        Argument::ComputedMemberExpression(_) | Argument::StaticMemberExpression(_) | Argument::PrivateFieldExpression(_) => Kind::Member,
        Argument::BinaryExpression(_) | Argument::PrivateInExpression(_) => Kind::Binary,
        Argument::ImportMeta(_) | Argument::NewTarget(_) => Kind::Meta,
        other => Kind::Other(discriminant(other)),
    }
}

#[cfg(test)]
#[path = "variants_tests.rs"]
mod tests;
