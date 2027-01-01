//! Where a run without a change can tell that it would do the same with the change: at an expression that
//! gives the same value.

use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span};
use oxc_syntax::scope::ScopeFlags;

use crate::edit::Edit;
use crate::syntax::parse;

/// An expression of which what is around it only takes the value.
#[derive(Clone, Copy)]
pub struct Watch {
    pub span: Span,
    /// Whether the value only counts as true or false.
    pub is_condition: bool,
}

pub fn watches(program: &Program) -> Vec<Watch> {
    let mut finder = Finder::default();
    finder.visit_program(program);
    finder.0
}

/// The smallest expression inside of `place` that holds the edit, with its code after the edit. None when
/// it does more than give a value, before or after.
pub fn watch_of(file: &str, text: &str, watches: &[Watch], place: Span, edit: &Edit) -> Option<(Watch, String)> {
    let holds = |Watch { span, .. }: &&Watch| {
        place.start <= span.start && span.end <= place.end && span.start as usize <= edit.start && edit.end <= span.end as usize
    };
    let watch = *watches.iter().filter(holds).min_by_key(|watch| (watch.span.end - watch.span.start, !watch.is_condition))?;
    let (start, end) = (watch.span.start as usize, watch.span.end as usize);
    let code = [&text[start..edit.start], &edit.to, &text[edit.end..end]].concat();
    (only_gives_value(file, &text[start..end]) && only_gives_value(file, &code)).then_some((watch, code))
}

fn only_gives_value(file: &str, code: &str) -> bool {
    let allocator = Allocator::default();
    let text = format!("({code}\n)");
    let Some(program) = parse(&allocator, file, &text) else { return false };
    let mut effects = Effects(program.body.len() != 1);
    effects.visit_program(&program);
    !effects.0
}

/// Whether running an expression once more could do something. A getter could too, which seldom matters.
struct Effects(bool);

impl<'a> Visit<'a> for Effects {
    fn visit_call_expression(&mut self, _: &CallExpression<'a>) {
        self.0 = true;
    }

    fn visit_new_expression(&mut self, _: &NewExpression<'a>) {
        self.0 = true;
    }

    fn visit_tagged_template_expression(&mut self, _: &TaggedTemplateExpression<'a>) {
        self.0 = true;
    }

    fn visit_import_expression(&mut self, _: &ImportExpression<'a>) {
        self.0 = true;
    }

    fn visit_assignment_expression(&mut self, _: &AssignmentExpression<'a>) {
        self.0 = true;
    }

    fn visit_update_expression(&mut self, _: &UpdateExpression<'a>) {
        self.0 = true;
    }

    fn visit_await_expression(&mut self, _: &AwaitExpression<'a>) {
        self.0 = true;
    }

    fn visit_yield_expression(&mut self, _: &YieldExpression<'a>) {
        self.0 = true;
    }

    fn visit_function(&mut self, _: &Function<'a>, _: ScopeFlags) {
        self.0 = true;
    }

    fn visit_arrow_function_expression(&mut self, _: &ArrowFunctionExpression<'a>) {
        self.0 = true;
    }

    fn visit_class(&mut self, _: &Class<'a>) {
        self.0 = true;
    }

    fn visit_jsx_element(&mut self, _: &JSXElement<'a>) {
        self.0 = true;
    }

    fn visit_jsx_fragment(&mut self, _: &JSXFragment<'a>) {
        self.0 = true;
    }

    fn visit_unary_expression(&mut self, node: &UnaryExpression<'a>) {
        self.0 |= node.operator == UnaryOperator::Delete;
        walk::walk_unary_expression(self, node);
    }
}

#[derive(Default)]
struct Finder(Vec<Watch>);

impl Finder {
    fn value(&mut self, value: &Expression) {
        self.0.push(Watch { span: value.span(), is_condition: false });
    }

    fn condition(&mut self, value: &Expression) {
        self.0.push(Watch { span: value.span(), is_condition: true });
        match value.without_parentheses() {
            Expression::LogicalExpression(logical) if logical.operator != LogicalOperator::Coalesce => {
                self.condition(&logical.left);
                self.condition(&logical.right);
            }
            Expression::UnaryExpression(unary) if unary.operator == UnaryOperator::LogicalNot => self.condition(&unary.argument),
            _ => {}
        }
    }
}

impl<'a> Visit<'a> for Finder {
    fn visit_if_statement(&mut self, node: &IfStatement<'a>) {
        self.condition(&node.test);
        walk::walk_if_statement(self, node);
    }

    fn visit_while_statement(&mut self, node: &WhileStatement<'a>) {
        self.condition(&node.test);
        walk::walk_while_statement(self, node);
    }

    fn visit_conditional_expression(&mut self, node: &ConditionalExpression<'a>) {
        self.condition(&node.test);
        self.value(&node.consequent);
        self.value(&node.alternate);
        walk::walk_conditional_expression(self, node);
    }

    fn visit_unary_expression(&mut self, node: &UnaryExpression<'a>) {
        if node.operator == UnaryOperator::LogicalNot {
            self.condition(&node.argument);
        }
        walk::walk_unary_expression(self, node);
    }

    fn visit_logical_expression(&mut self, node: &LogicalExpression<'a>) {
        self.value(&node.left);
        self.value(&node.right);
        walk::walk_logical_expression(self, node);
    }

    fn visit_return_statement(&mut self, node: &ReturnStatement<'a>) {
        node.argument.iter().for_each(|value| self.value(value));
        walk::walk_return_statement(self, node);
    }

    fn visit_variable_declarator(&mut self, node: &VariableDeclarator<'a>) {
        node.init.iter().for_each(|value| self.value(value));
        walk::walk_variable_declarator(self, node);
    }

    fn visit_assignment_expression(&mut self, node: &AssignmentExpression<'a>) {
        self.value(&node.right);
        walk::walk_assignment_expression(self, node);
    }

    fn visit_arrow_function_expression(&mut self, node: &ArrowFunctionExpression<'a>) {
        node.body.as_expression().into_iter().for_each(|value| self.value(value));
        walk::walk_arrow_function_expression(self, node);
    }
}
