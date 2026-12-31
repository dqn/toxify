use std::collections::HashSet;

use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span};
use oxc_syntax::number::ToJsString;
use oxc_syntax::operator::{UnaryOperator, UpdateOperator};
use oxc_syntax::scope::ScopeFlags;

use crate::edit::Edit;
use crate::regex_cut::shorter_regexes;
use crate::syntax::{Lines, is_parsed, line_at, line_starts, parse, parses_with};
use crate::text::{group_by, is_space, pattern};

/// A file with one change in it.
#[derive(Debug)]
pub struct Variant {
    /// The line the replaced code starts on.
    pub line: usize,
    pub from: String,
    pub to: String,
    pub edit: Edit,
}

fn other_operator(operator: &str) -> Option<&'static str> {
    Some(match operator {
        "===" => "!==",
        "!==" => "===",
        "==" => "!=",
        "!=" => "==",
        "&&" => "||",
        "||" => "&&",
        "<" => "<=",
        "<=" => "<",
        ">" => ">=",
        ">=" => ">",
        "+" => "-",
        "-" => "+",
        "*" => "/",
        "/" | "%" | "**" => "*",
        "+=" => "-=",
        "-=" => "+=",
        "*=" => "/=",
        "/=" => "*=",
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
        _ => return None,
    })
}

const CONDITIONS: [&str; 10] = ["===", "!==", "==", "!=", "<", "<=", ">", ">=", "in", "instanceof"];
const PREDICATES: [&str; 7] = ["some", "every", "startsWith", "endsWith", "includes", "has", "test"];

pattern! {
    COMMENT = r"/\*(?s:.)*?\*/|//[^\n\r\u{2028}\u{2029}]*";
    WORDS = r"[A-Za-z']+";
    ENGLISH = r"(?i-u:\b(a|an|and|are|as|be|by|for|from|has|in|is|it|no|not|of|on|or|that|the|this|to|with)\b)";
    CODE = r"=>|[{}<>]| = |;[\s\u{feff}]*$";
}

/// The file with one thing on `lines` changed at a time. The README lists the changes. What would keep
/// a loop from ending is left out, as are changes that the removal of a line makes too, and changes to
/// text for people to read.
pub fn variants(file: &str, text: &str, lines: &Lines) -> Vec<Variant> {
    let allocator = Allocator::default();
    let Some(program) = is_parsed(file).then(|| parse(&allocator, file, text)).flatten() else { return Vec::new() };
    let mut finder = Finder {
        text,
        starts: line_starts(text),
        lines,
        found: Vec::new(),
        seen: HashSet::new(),
        fixed: HashSet::new(),
        settled: HashSet::new(),
        unsettled: HashSet::new(),
        statements: HashSet::new(),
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
    /// Whole conditions.
    settled: HashSet<Span>,
    /// Comparisons not to settle: parts that a cut settles, and what a loop waits for.
    unsettled: HashSet<Span>,
    /// Expressions that are statements: their value is not used.
    statements: HashSet<Span>,
}

impl<'t> Finder<'t> {
    fn code(&self, span: Span) -> &'t str {
        &self.text[span.start as usize..span.end as usize]
    }

    fn replace(&mut self, span: Span, to: &str) {
        self.replace_from(span, to, span.start);
    }

    /// `start` tells the line, where that is not the one the span starts on.
    fn replace_from(&mut self, span: Span, to: &str, start: u32) {
        let line = line_at(&self.starts, start as usize);
        if !self.lines.contains(&line) {
            return;
        }
        let edit = Edit::new(span.start as usize, span.end as usize, to);
        if edit.result(self.text).is_some_and(|result| self.seen.insert(result)) {
            self.found.push(Variant { line, from: self.code(span).to_owned(), to: to.to_owned(), edit });
        }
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

    fn settle(&mut self, test: Span) {
        self.replace(test, "true");
        self.replace(test, "false");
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

    fn empty(&mut self, value: &Expression) {
        let span = value.span();
        match value {
            Expression::ArrayExpression(array) => {
                if !array.elements.is_empty() {
                    self.replace(span, "[]");
                }
            }
            value if is_condition(value) => self.settle(span),
            Expression::AwaitExpression(_)
            | Expression::CallExpression(_)
            | Expression::ChainExpression(_)
            | Expression::NewExpression(_)
            | Expression::Identifier(_)
            | Expression::ComputedMemberExpression(_)
            | Expression::StaticMemberExpression(_)
            | Expression::PrivateFieldExpression(_)
                if self.code(span) != "undefined" =>
            {
                self.replace(span, "undefined");
            }
            _ => {}
        }
    }

    fn empty_string(&mut self, span: Span, content: &str, quotes: &str) {
        if !content.is_empty() && !self.fixed.contains(&span) && !is_prose(content) {
            self.replace(span, quotes);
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
        walk::walk_import_expression(self, node);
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

    fn visit_arrow_function_expression(&mut self, node: &ArrowFunctionExpression<'a>) {
        if let Some(value) = node.body.as_expression() {
            self.empty(value);
        }
        walk::walk_arrow_function_expression(self, node);
    }

    fn visit_if_statement(&mut self, node: &IfStatement<'a>) {
        self.settled.insert(node.test.span());
        self.settle(node.test.span());
        walk::walk_if_statement(self, node);
    }

    fn visit_conditional_expression(&mut self, node: &ConditionalExpression<'a>) {
        self.settled.insert(node.test.span());
        self.settle(node.test.span());
        walk::walk_conditional_expression(self, node);
    }

    fn visit_while_statement(&mut self, node: &WhileStatement<'a>) {
        self.unsettled.insert(bare(&node.test));
        walk::walk_while_statement(self, node);
    }

    fn visit_do_while_statement(&mut self, node: &DoWhileStatement<'a>) {
        self.unsettled.insert(bare(&node.test));
        walk::walk_do_while_statement(self, node);
    }

    fn visit_for_statement(&mut self, node: &ForStatement<'a>) {
        self.unsettled.extend(node.test.as_ref().map(bare));
        self.fixed.extend(node.update.as_ref().map(GetSpan::span));
        walk::walk_for_statement(self, node);
    }

    fn visit_array_expression(&mut self, node: &ArrayExpression<'a>) {
        let parts = node.elements.iter().map(|element| (!element.is_elision()).then(|| element.span()));
        self.remove_each(node.span, &parts.collect::<Vec<_>>());
        walk::walk_array_expression(self, node);
    }

    fn visit_object_expression(&mut self, node: &ObjectExpression<'a>) {
        self.remove_each(node.span, &node.properties.iter().map(|property| Some(property.span())).collect::<Vec<_>>());
        walk::walk_object_expression(self, node);
    }

    fn visit_logical_expression(&mut self, node: &LogicalExpression<'a>) {
        let (left, right) = (node.left.span(), node.right.span());
        self.unsettled.extend([bare(&node.left), bare(&node.right)]);
        self.replace(node.span, self.code(left));
        self.replace(node.span, self.code(right));
        self.swap(node.operator.as_str(), left, right);
        walk::walk_logical_expression(self, node);
    }

    fn visit_binary_expression(&mut self, node: &BinaryExpression<'a>) {
        let (left, right) = (node.left.span(), node.right.span());
        if is_typeof(&node.left) || is_typeof(&node.right) {
            self.fixed.extend([left, right]);
        }
        if CONDITIONS.contains(&node.operator.as_str()) && !self.unsettled.contains(&node.span) {
            self.settle(node.span);
        }
        if node.operator.as_str() != "+" || !(is_text(&node.left) || is_text(&node.right)) {
            self.swap(node.operator.as_str(), left, right);
        }
        walk::walk_binary_expression(self, node);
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
            let (start, end) = if node.prefix { (node.span.start, argument.start) } else { (argument.end, node.span.end) };
            self.replace_between(start, end, node.operator.as_str(), other);
        }
        walk::walk_update_expression(self, node);
    }

    fn visit_unary_expression(&mut self, node: &UnaryExpression<'a>) {
        let argument = node.argument.span();
        let is_sign = matches!(
            node.operator,
            UnaryOperator::UnaryNegation | UnaryOperator::UnaryPlus | UnaryOperator::BitwiseNot | UnaryOperator::LogicalNot
        );
        if is_sign && !self.settled.contains(&node.span) && !self.fixed.contains(&argument) {
            self.replace(node.span, self.code(argument));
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
            let start = node.type_arguments.as_ref().map_or(node.callee.span(), |arguments| arguments.span).end;
            self.replace_between(start, node.span.end, "?.", "");
        }
        if let Some((object, property, name)) = method_of(&node.callee) {
            if let Some(other) = counterpart(name) {
                self.replace(property, other);
            } else if !self.statements.contains(&node.span) {
                self.replace(node.span, self.code(object));
            }
        }
        self.exchange(&node.arguments);
        walk::walk_call_expression(self, node);
    }

    fn visit_new_expression(&mut self, node: &NewExpression<'a>) {
        self.exchange(&node.arguments);
        walk::walk_new_expression(self, node);
    }

    fn visit_reg_exp_literal(&mut self, node: &RegExpLiteral<'a>) {
        for shorter in shorter_regexes(self.code(node.span)) {
            self.replace(node.span, &shorter);
        }
    }

    fn visit_string_literal(&mut self, node: &StringLiteral<'a>) {
        self.empty_string(node.span, &node.value.display().to_string(), "\"\"");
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

/// Where an expression is, without the parentheses around it.
fn bare(value: &Expression) -> Span {
    value.without_parentheses().span()
}

/// What a method is called on, and the span and the name of the method.
fn method_of<'e>(callee: &'e Expression) -> Option<(Span, Span, &'e str)> {
    match callee {
        Expression::StaticMemberExpression(member) => Some((member.object.span(), member.property.span, member.property.name.as_str())),
        Expression::PrivateFieldExpression(member) => Some((member.object.span(), member.field.span, member.field.name.as_str())),
        _ => None,
    }
}

fn is_condition(value: &Expression) -> bool {
    match value {
        Expression::BinaryExpression(binary) => CONDITIONS.contains(&binary.operator.as_str()),
        Expression::PrivateInExpression(_) => true,
        Expression::UnaryExpression(unary) => unary.operator == UnaryOperator::LogicalNot,
        Expression::CallExpression(call) => method_of(&call.callee).is_some_and(|(_, _, name)| PREDICATES.contains(&name)),
        _ => false,
    }
}

fn is_typeof(value: &Expression) -> bool {
    matches!(value, Expression::UnaryExpression(unary) if unary.operator == UnaryOperator::Typeof)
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

/// Whether a string is an English phrase, as a message or a description is, and not code.
fn is_prose(text: &str) -> bool {
    WORDS.find_iter(text).nth(2).is_some() && ENGLISH.is_match(text) && !CODE.is_match(text)
}

/// The syntax kind of an argument, by its ESTree type.
fn kind_of(argument: &Argument) -> &'static str {
    match argument {
        Argument::SpreadElement(_) => "SpreadElement",
        Argument::BooleanLiteral(_)
        | Argument::NullLiteral(_)
        | Argument::NumericLiteral(_)
        | Argument::BigIntLiteral(_)
        | Argument::RegExpLiteral(_)
        | Argument::StringLiteral(_) => "Literal",
        Argument::ComputedMemberExpression(_) | Argument::StaticMemberExpression(_) | Argument::PrivateFieldExpression(_) => {
            "MemberExpression"
        }
        Argument::BinaryExpression(_) | Argument::PrivateInExpression(_) => "BinaryExpression",
        Argument::ImportMeta(_) | Argument::NewTarget(_) => "MetaProperty",
        Argument::TemplateLiteral(_) => "TemplateLiteral",
        Argument::Identifier(_) => "Identifier",
        Argument::Super(_) => "Super",
        Argument::ArrayExpression(_) => "ArrayExpression",
        Argument::ArrowFunctionExpression(_) => "ArrowFunctionExpression",
        Argument::AssignmentExpression(_) => "AssignmentExpression",
        Argument::AwaitExpression(_) => "AwaitExpression",
        Argument::CallExpression(_) => "CallExpression",
        Argument::ChainExpression(_) => "ChainExpression",
        Argument::ClassExpression(_) => "ClassExpression",
        Argument::ConditionalExpression(_) => "ConditionalExpression",
        Argument::FunctionExpression(_) => "FunctionExpression",
        Argument::ImportExpression(_) => "ImportExpression",
        Argument::LogicalExpression(_) => "LogicalExpression",
        Argument::NewExpression(_) => "NewExpression",
        Argument::ObjectExpression(_) => "ObjectExpression",
        Argument::ParenthesizedExpression(_) => "ParenthesizedExpression",
        Argument::SequenceExpression(_) => "SequenceExpression",
        Argument::TaggedTemplateExpression(_) => "TaggedTemplateExpression",
        Argument::ThisExpression(_) => "ThisExpression",
        Argument::UnaryExpression(_) => "UnaryExpression",
        Argument::UpdateExpression(_) => "UpdateExpression",
        Argument::YieldExpression(_) => "YieldExpression",
        Argument::JSXElement(_) => "JSXElement",
        Argument::JSXFragment(_) => "JSXFragment",
        Argument::TSAsExpression(_) => "TSAsExpression",
        Argument::TSSatisfiesExpression(_) => "TSSatisfiesExpression",
        Argument::TSTypeAssertion(_) => "TSTypeAssertion",
        Argument::TSNonNullExpression(_) => "TSNonNullExpression",
        Argument::TSInstantiationExpression(_) => "TSInstantiationExpression",
        Argument::V8IntrinsicExpression(_) => "V8IntrinsicExpression",
    }
}

/// The lines of the innermost function around each of `lines`, unless it has more than 60.
pub fn lines_around(file: &str, text: &str, lines: &Lines) -> Lines {
    let allocator = Allocator::default();
    let Some(program) = is_parsed(file).then(|| parse(&allocator, file, text)).flatten() else { return Lines::new() };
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
#[path = "variants_tests.rs"]
mod tests;
