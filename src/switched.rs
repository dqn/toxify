use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use indexmap::IndexMap;
use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span};
use oxc_syntax::scope::ScopeFlags;

use crate::edit::Edit;
use crate::syntax::{parse, parses_with};
use crate::task::{cores, spread};
use crate::text::pattern;
use crate::watch::{Watch, watch_of, watches};

const NAME: &str = "__maomao";

/// A file that has the code of every change in it, of which a run turns on one or none.
pub struct Switched {
    pub text: String,
    /// The place each edit is in.
    pub places: Vec<usize>,
    /// The place for the file as a whole, which is that of the edits that nothing can turn on in it, such as one to
    /// an import. To load it, the file has to be another one.
    pub whole: Option<usize>,
}

/// What of a file there can be several of, one of which runs.
#[derive(Clone, PartialEq)]
enum Kind {
    /// One or more statements that declare nothing for what is around them.
    Statements,
    Value,
    /// A function or class that takes this name from where it stands.
    Named(String),
    /// What a constant is, which is chosen anew at each of these uses of it.
    Constant(Vec<Span>),
    /// A function of the module with its parameters, chosen where this body starts.
    Function {
        body: Span,
        is_generator: bool,
    },
}

#[derive(Clone)]
struct Place {
    span: Span,
    kind: Kind,
}

pattern! {
    BEFORE = r"^\s*$";
    AFTER = r"^[^\S\n]*(//[^\n]*)?\s*$";
    LOOP = r"\b(while|for|do)\b";
}

/// Put each edit beside the code that it changes. `ids` has the number of each edit and `first` is that
/// of the first place, counted over all files. What runs apart from the tests notes the places it
/// reaches in the file `out`. None when the file does not parse.
pub fn switched(file: &str, text: &str, edits: &[&Edit], ids: &[usize], first: usize, out: &Path) -> Option<Switched> {
    let allocator = Allocator::default();
    let program = parse(&allocator, file, text)?;
    let mut names = Names::default();
    names.visit_program(&program);
    let mut finder = Finder { places: Vec::new(), constants: names.constants(&program), of_module: functions_of(&program) };
    finder.visit_program(&program);
    let watches = watches(&program);
    let guards = guards(&program);
    let mut within: Vec<Option<usize>> = edits.iter().map(|edit| finder.place_of(text, edit)).collect();
    let pairs: Vec<(&Edit, Option<&Place>)> =
        edits.iter().zip(&within).map(|(edit, place)| (*edit, place.map(|place| &finder.places[place]))).collect();
    let codes = spread(&pairs, cores(), |(edit, place)| place.map(|place| guarded(file, text, place, edit)).unwrap_or_default());
    loop {
        let looks = looks(file, text, &finder.places, (edits, ids), &within, &watches);
        let inserts = [guards.clone(), looks].concat();
        let start = program.body.first().map_or(0, |statement| statement.span().start as usize);
        let result = put((text, start), &finder.places, (&codes, ids), &within, inserts, first, out);
        if parse(&Allocator::default(), file, &result.text).is_some() {
            return Some(result);
        }
        // Leave out each that does not stand by itself.
        let alone: Vec<Edit> = edits.iter().zip(&within).map(|(edit, place)| alone(text, &finder.places, edit, *place)).collect();
        let parsing = parses_with(file, text, &alone.iter().collect::<Vec<_>>());
        let before = within.iter().flatten().count();
        within.iter_mut().zip(parsing).for_each(|(place, parses)| *place = place.filter(|_| parses));
        if within.iter().flatten().count() == before {
            return None;
        }
    }
}

/// The code of a place with the edit made.
fn changed(text: &str, place: &Place, edit: &Edit) -> String {
    let (start, end) = (place.span.start as usize, place.span.end as usize);
    [&text[start..edit.start.max(start)], &edit.to, &text[edit.end.min(end)..end]].concat()
}

/// The edit as the only one that its place has.
fn alone(text: &str, places: &[Place], edit: &Edit, place: Option<usize>) -> Edit {
    let Some(place) = place.map(|place| &places[place]) else { return Edit::new(0, 0, "") };
    let code = changed(text, place, edit);
    let (span, to) = match &place.kind {
        Kind::Value | Kind::Named(_) | Kind::Constant(_) => (place.span, format!("(0 ? 0 : ({code}\n))")),
        Kind::Statements => (place.span, format!("if (0) {{}} else {{{code}\n}}")),
        Kind::Function { body, .. } => (*body, format!("return ({code}\n);")),
    };
    Edit::new(span.start as usize, span.end as usize, to)
}

/// What goes before and after each span.
type Inserts = Vec<(Span, String, String)>;

/// Where a loop goes on, which tells when it does so for good.
struct Loops(Inserts);

impl Loops {
    fn add(&mut self, body: &Statement) {
        self.0.push(match body {
            Statement::BlockStatement(block) => {
                (Span::new(block.span.start + 1, block.span.end - 1), format!("{NAME}_go();"), String::new())
            }
            _ => (body.span(), format!("{{{NAME}_go(); "), "}".to_owned()),
        });
    }
}

impl<'a> Visit<'a> for Loops {
    fn visit_while_statement(&mut self, node: &WhileStatement<'a>) {
        self.add(&node.body);
        walk::walk_while_statement(self, node);
    }

    fn visit_do_while_statement(&mut self, node: &DoWhileStatement<'a>) {
        self.add(&node.body);
        walk::walk_do_while_statement(self, node);
    }

    fn visit_for_statement(&mut self, node: &ForStatement<'a>) {
        self.add(&node.body);
        walk::walk_for_statement(self, node);
    }

    fn visit_for_in_statement(&mut self, node: &ForInStatement<'a>) {
        self.add(&node.body);
        walk::walk_for_in_statement(self, node);
    }

    fn visit_for_of_statement(&mut self, node: &ForOfStatement<'a>) {
        self.add(&node.body);
        walk::walk_for_of_statement(self, node);
    }
}

fn guards(program: &Program) -> Inserts {
    let mut loops = Loops(Vec::new());
    loops.visit_program(program);
    loops.0
}

/// The code of a place with the edit made, in which each loop tells that it goes on.
fn guarded(file: &str, text: &str, place: &Place, edit: &Edit) -> String {
    let code = changed(text, place, edit);
    if !LOOP.is_match(&code) {
        return code;
    }
    let whole = edit.apply(text);
    let start = (place.span.start as usize).min(edit.start);
    let allocator = Allocator::default();
    let Some(program) = parse(&allocator, file, &whole).filter(|_| whole[start..].starts_with(&code)) else { return code };
    let is_within = |(span, ..): &(Span, String, String)| span.start as usize >= start && span.end as usize <= start + code.len();
    let inserts = guards(&program).into_iter().filter(is_within).collect();
    with_inserts(&whole[..start + code.len()], start, inserts)
}

/// The text from an offset, with what goes before and after the spans.
fn with_inserts(text: &str, mut from: usize, mut inserts: Inserts) -> String {
    // Outer spans hold the inner ones with all of their changes.
    inserts.sort_by_key(|(span, ..)| (span.start, Reverse(span.end)));
    let starts = inserts.iter().enumerate().map(|(order, (span, before, _))| (span.start, 1, order as isize, before));
    let ends = inserts.iter().enumerate().map(|(order, (span, _, after))| (span.end, 0, -(order as isize), after));
    let mut in_order: Vec<_> = starts.chain(ends).collect();
    in_order.sort_by_key(|(at, side, order, _)| (*at, *side, *order));
    let mut result = String::with_capacity((text.len() - from) * 2);
    for (at, _, _, code) in in_order {
        result.push_str(&text[from..at as usize]);
        result.push_str(code);
        from = at as usize;
    }
    result.push_str(&text[from..]);
    result
}

/// Where the code without a change compares its values with those of the changes.
fn looks(
    file: &str,
    text: &str,
    places: &[Place],
    (edits, ids): (&[&Edit], &[usize]),
    within: &[Option<usize>],
    watches: &[Watch],
) -> Inserts {
    let mut found: IndexMap<(u32, u32), (Watch, usize, String)> = IndexMap::new();
    for ((edit, id), place) in edits.iter().zip(ids).zip(within) {
        // What a constant is gets chosen where it is used.
        let Some(place) = place.map(|place| &places[place]).filter(|place| !matches!(place.kind, Kind::Constant(_))) else { continue };
        if let Some((watch, code)) = watch_of(file, text, watches, place.span, edit) {
            let (.., others) = found.entry((watch.span.start, watch.span.end)).or_insert((watch, *id, String::new()));
            others.push_str(&format!("[{id}, () => ({code}\n)], "));
        }
    }
    let of = |(Watch { span, is_condition }, key, others)| {
        (span, format!("{NAME}_look({key}, () => ("), format!("\n), {is_condition}, () => [{others}])"))
    };
    found.into_values().map(of).collect()
}

/// `start` is where the first statement of the text does.
fn put(
    (text, start): (&str, usize),
    places: &[Place],
    (codes, ids): (&[String], &[usize]),
    within: &[Option<usize>],
    others: Inserts,
    first: usize,
    out: &Path,
) -> Switched {
    let mut held: IndexMap<usize, Vec<usize>> = IndexMap::new();
    for (edit, place) in within.iter().enumerate() {
        if let Some(place) = place {
            held.entry(*place).or_default().push(edit);
        }
    }
    // What is around a place counts for each of its changes.
    let mut inserts = others;
    let mut functions = String::new();
    for (number, (place, edits_there)) in held.iter().enumerate() {
        let (place, number) = (&places[*place], first + number);
        let codes = || edits_there.iter().map(|edit| (ids[*edit], &codes[*edit]));
        let values = |before: &str, after: &str| {
            let others: String = codes().map(|(id, code)| format!(" : {NAME}.on === {id} ? {before}({code}\n){after}")).collect();
            (format!("({NAME}({number}) ? {before}("), format!("\n){after}{others} : 0)"))
        };
        let statements = |of: &dyn Fn(usize, &str) -> String| {
            let others: String = codes().map(|(id, code)| format!(" else if ({NAME}.on === {id}) {{{}\n}}", of(id, code))).collect();
            (format!("if ({NAME}({number})) {{"), format!("\n}}{others}"))
        };
        match &place.kind {
            Kind::Value => {
                let (before, after) = values("", "");
                inserts.push((place.span, before, after));
            }
            Kind::Named(name) => {
                let name = serde_json::to_string(name).expect("a string is JSON");
                let (before, after) = values(&format!("{NAME}_named({name}, "), ")");
                inserts.push((place.span, before, after));
            }
            Kind::Constant(uses) => {
                let others: String =
                    codes().map(|(id, code)| format!(" : {NAME}.on === {id} ? {NAME}_value({id}, () => ({code}\n))")).collect();
                inserts.extend(uses.iter().map(|used| (*used, format!("({NAME}({number}) ? "), format!("{others} : 0)"))));
            }
            Kind::Statements => {
                let (before, after) = statements(&|_, code| code.to_owned());
                inserts.push((place.span, before, after));
            }
            Kind::Function { body, is_generator } => {
                // They stand elsewhere, where the parameters that are here are out of sight.
                let word = if *is_generator { "return yield*" } else { "return" };
                let (before, after) = statements(&|id, _| format!("{word} {NAME}_{id}().apply(this, arguments);"));
                inserts.push((*body, before, after));
                functions.extend(codes().map(|(id, code)| format!("function {NAME}_{id}() {{ return ({code}\n); }}\n")));
            }
        }
    }
    let whole = within.contains(&None).then_some(first + held.len());
    let mut result = with_inserts(text, 0, inserts);
    if let Some(place) = whole {
        result.insert_str(start, &format!("{NAME}({place});"));
    }
    result.push_str(&format!("\n{functions}{}\n", switch(out)));
    let numbers = held.keys().enumerate().map(|(number, place)| (*place, first + number)).collect::<IndexMap<_, _>>();
    let place_of = |place: &Option<usize>| place.map(|place| numbers[&place]).or(whole).expect("the file has a place for the others");
    Switched { text: result, places: within.iter().map(place_of).collect(), whole }
}

/// Declarations, which can be called above where they stand. The first tells whether a place is to run
/// as it is.
fn switch(out: &Path) -> String {
    let out = serde_json::to_string(&out.to_string_lossy()).expect("a string is JSON");
    format!(
        r#"var {NAME}_own;
function {NAME}(place) {{
  const run = {NAME}_own ?? {NAME}_start();
  // Most often, it is known already that this is reached, and no change is on here.
  return run.states[place] === 0 || ({NAME}.on = run.reach(place)) === 0;
}}
function {NAME}_start() {{
  if (globalThis.{NAME}_run) return ({NAME}_own = globalThis.{NAME}_run);
  // In a process that a test started, its environment tells which change is on, where to note this, until when it
  // may go on, which nothing else can end while the test waits for the process, and for which run of a test it is
  // to tell which changes give the same values.
  const node = globalThis.__maomao_process ?? process;
  const {{ appendFileSync }} = node.getBuiltinModule("node:fs");
  const [all, file, , until, looking] = JSON.parse(node.env.MAOMAO_RUN ?? "[[]]");
  const on = new Map(all);
  const note = (place) => (file ? appendFileSync(file, place + "\n") : appendFileSync({out}, JSON.stringify(["outside", place]) + "\n"));
  const noted = new Set();
  const states = [];
  let left = 1e6;
  let [rounds, next, isEndless] = [0, 0, false];
  const since = Date.now();
  const go = () => {{
    if (!until || ++rounds < next) return;
    const now = Date.now();
    next = rounds + Math.min(Math.ceil((rounds / (now - since + 1)) * 10), 1e4);
    if (now < until) return;
    if (!isEndless) appendFileSync(file, "endless\n");
    [isEndless, next] = [true, 0];
    throw new Error("maomao: it does not end");
  }};
  const reach = (place) => {{
    if (!noted.has(place)) note(place);
    noted.add(place);
    if (!on.has(place)) return (states[place] = 0);
    go();
    if (left-- < 0) throw new Error("maomao: reached too often");
    return on.get(place);
  }};
  let seen;
  if (looking) {{
    seen = new Map();
    // One that ends without the second note tells nothing.
    appendFileSync(file, `+${{looking}}\n`);
    node.on("exit", () => {{
      const same = [...seen].filter(([id, isSame]) => id > 0 && isSame).map(([id]) => id);
      appendFileSync(file, `-${{JSON.stringify([looking, [...noted], same])}}\n`);
    }});
  }}
  return ({NAME}_own = globalThis.{NAME}_run = {{ values: new Map(), seen, states, reach, go }});
}}
function {NAME}_value(id, make) {{
  const {{ values }} = {NAME}_own;
  if (!values.has(id)) values.set(id, make());
  return values.get(id);
}}
function {NAME}_look(key, make, isCondition, others) {{
  return ({NAME}_own ?? {NAME}_start()).seen === undefined ? make() : {NAME}_compare(key, make, isCondition, others);
}}
function {NAME}_compare(key, make, isCondition, others) {{
  const {{ seen }} = {NAME}_own;
  // It is no use to go on once none of them is the same, nor worth it in code that runs this often.
  const count = (seen.get(-key) ?? 0) + 1;
  if (count > 1000) return make();
  seen.set(-key, count);
  // Nothing for one that throws, which is never taken for the same.
  const valuesOf = (make) => {{
    try {{ return [make()]; }} catch {{ return []; }}
  }};
  const own = valuesOf(make);
  const isSame = (other) => own.length > 0 && other.length > 0 && (isCondition ? !other[0] === !own[0] : Object.is(other[0], own[0]));
  let isOver = true;
  for (const [id, change] of others()) {{
    const isStill = count < 1000 && seen.get(id) !== false && isSame(valuesOf(change));
    seen.set(id, isStill);
    if (isStill) isOver = false;
  }}
  if (isOver) seen.set(-key, 1000);
  return own.length > 0 ? own[0] : make();
}}
function {NAME}_go() {{
  ({NAME}_own ?? {NAME}_start()).go();
}}
function {NAME}_named(name, value) {{
  return value.name === "" ? Object.defineProperty(value, "name", {{ value: name, configurable: true }}) : value;
}}"#
    )
}

/// Finds the places, outer ones first.
struct Finder {
    places: Vec<Place>,
    /// The uses of each constant, by where its value starts.
    constants: HashMap<u32, Vec<Span>>,
    /// Where the functions start that the module itself declares.
    of_module: HashSet<u32>,
}

/// Where the constructor of a class is, and the statement in it that calls that of the parent, if something is to
/// follow on that. What makes JavaScript of the class puts the properties there, but at the start when the call stands
/// in another statement.
fn call_of_parent(class: &Class) -> Option<(Span, Span)> {
    let constructor = class.body.body.iter().find_map(|element| match element {
        ClassElement::MethodDefinition(method) if method.kind == MethodDefinitionKind::Constructor => Some(&method.value),
        _ => None,
    })?;
    let has_properties = class.body.body.iter().any(|element| match element {
        ClassElement::PropertyDefinition(property) => !property.r#static && !property.declare,
        ClassElement::AccessorProperty(property) => !property.r#static,
        _ => false,
    });
    if !has_properties && !constructor.params.items.iter().any(FormalParameter::has_modifier) {
        return None;
    }
    let calls_parent = |statement: &&Statement| match statement {
        Statement::ExpressionStatement(statement) => {
            matches!(&statement.expression, Expression::CallExpression(call) if matches!(call.callee, Expression::Super(_)))
        }
        _ => false,
    };
    Some((constructor.span, constructor.body.as_ref()?.statements.iter().find(calls_parent)?.span()))
}

fn functions_of(program: &Program) -> HashSet<u32> {
    let functions = program.body.iter().filter_map(|statement| match statement {
        Statement::FunctionDeclaration(function) => Some(function.span.start),
        Statement::ExportDeclaration(export) => match &export.declaration {
            Declaration::FunctionDeclaration(function) => Some(function.span.start),
            _ => None,
        },
        Statement::ExportDefaultDeclaration(export) => match &export.declaration {
            ExportDefaultDeclarationKind::FunctionDeclaration(function) => Some(function.span.start),
            _ => None,
        },
        _ => None,
    });
    functions.collect()
}

impl Finder {
    /// The smallest place that holds all that an edit changes.
    fn place_of(&self, text: &str, edit: &Edit) -> Option<usize> {
        let holds = |place: &Place| {
            let (start, end) = (place.span.start as usize, place.span.end as usize);
            let is_held = |from: usize, to: usize, pattern: &regex::Regex| from >= to || pattern.is_match(&text[from..to]);
            edit.start < end
                && edit.end > start
                && (edit.start >= start || (edit.to.is_empty() && is_held(edit.start, start, &BEFORE)))
                && (edit.end <= end || (edit.to.is_empty() && is_held(end, edit.end, &AFTER)))
                && (place.kind == Kind::Statements || !changed(text, place, edit).trim().is_empty())
        };
        let held = self.places.iter().enumerate().filter(|(_, place)| holds(place));
        held.min_by_key(|(index, place)| (place.span.end - place.span.start, usize::MAX - index)).map(|(index, _)| index)
    }

    fn add(&mut self, span: Span, kind: Kind) {
        if !span.is_empty() {
            self.places.push(Place { span, kind });
        }
    }

    /// `name` is what a function or class without one takes there.
    fn add_value(&mut self, value: &Expression, name: Option<&str>) {
        let takes_name = matches!(
            value.without_parentheses(),
            Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_) | Expression::ClassExpression(_)
        );
        match name {
            Some(name) if takes_name => self.add(value.span(), Kind::Named(name.to_owned())),
            None if takes_name => {}
            _ => self.add(value.span(), Kind::Value),
        }
    }
}

/// What the names of a file are for.
#[derive(Default)]
struct Names {
    declared: HashMap<String, usize>,
    used: HashMap<String, Vec<Span>>,
    /// The names of which not every use can be some other expression.
    fixed: HashSet<String>,
    /// Where a statement starts that is an expression, before which there may be no semicolon.
    starts: HashSet<u32>,
}

impl Names {
    /// The uses of each constant that only this file has, by where its value starts.
    fn constants(mut self, program: &Program) -> HashMap<u32, Vec<Span>> {
        let mut found = HashMap::new();
        for statement in &program.body {
            let Statement::VariableDeclaration(declaration) = statement else { continue };
            for declarator in declaration.declarations.iter().filter(|_| declaration.kind == VariableDeclarationKind::Const) {
                let (Some(init), Some(name)) = (&declarator.init, declarator.id.get_identifier_name()) else { continue };
                let uses = self.used.remove(name.as_str()).unwrap_or_default();
                let is_free = self.declared[name.as_str()] == 1 && !self.fixed.contains(name.as_str());
                if is_free && !uses.is_empty() && is_constant(init) && !uses.iter().any(|used| self.starts.contains(&used.start)) {
                    found.insert(init.span().start, uses);
                }
            }
        }
        found
    }

    /// Note that the names used in what `walk` goes through are fixed.
    fn fix(&mut self, walk: impl FnOnce(&mut Self)) {
        let mut own = Self::default();
        walk(&mut own);
        self.fixed.extend(own.used.into_keys().chain(own.declared.into_keys()).chain(own.fixed));
    }
}

/// Whether an expression gives something that is the same each time and that nothing changes, apart from
/// where a regular expression goes on.
fn is_constant(value: &Expression) -> bool {
    match value.get_inner_expression() {
        Expression::BooleanLiteral(_)
        | Expression::NullLiteral(_)
        | Expression::NumericLiteral(_)
        | Expression::BigIntLiteral(_)
        | Expression::StringLiteral(_)
        | Expression::RegExpLiteral(_) => true,
        Expression::TemplateLiteral(template) => template.expressions.iter().all(is_constant),
        Expression::UnaryExpression(unary) => is_constant(&unary.argument),
        Expression::BinaryExpression(binary) => is_constant(&binary.left) && is_constant(&binary.right),
        _ => false,
    }
}

impl<'a> Visit<'a> for Names {
    fn visit_binding_identifier(&mut self, node: &BindingIdentifier<'a>) {
        *self.declared.entry(node.name.to_string()).or_default() += 1;
    }

    fn visit_identifier_reference(&mut self, node: &IdentifierReference<'a>) {
        self.used.entry(node.name.to_string()).or_default().push(node.span);
    }

    fn visit_expression_statement(&mut self, node: &ExpressionStatement<'a>) {
        self.starts.insert(node.span.start);
        walk::walk_expression_statement(self, node);
    }

    fn visit_object_property(&mut self, node: &ObjectProperty<'a>) {
        if node.shorthand {
            self.fix(|own| walk::walk_object_property(own, node));
        } else {
            walk::walk_object_property(self, node);
        }
    }

    fn visit_export_specifier(&mut self, node: &ExportSpecifier<'a>) {
        self.fix(|own| walk::walk_export_specifier(own, node));
    }

    fn visit_jsx_element_name(&mut self, node: &JSXElementName<'a>) {
        self.fix(|own| walk::walk_jsx_element_name(own, node));
    }

    fn visit_ts_enum_declaration(&mut self, node: &TSEnumDeclaration<'a>) {
        self.fix(|own| walk::walk_ts_enum_declaration(own, node));
    }

    fn visit_ts_module_block(&mut self, node: &TSModuleBlock<'a>) {
        self.fix(|own| walk::walk_ts_module_block(own, node));
    }

    // The names in types are not there when the code runs.
    fn visit_ts_type(&mut self, _: &TSType<'a>) {}
    fn visit_ts_type_name(&mut self, _: &TSTypeName<'a>) {}
    fn visit_ts_type_parameter_declaration(&mut self, _: &TSTypeParameterDeclaration<'a>) {}
    fn visit_ts_interface_declaration(&mut self, _: &TSInterfaceDeclaration<'a>) {}
    fn visit_ts_type_alias_declaration(&mut self, _: &TSTypeAliasDeclaration<'a>) {}
}

fn declares(statement: &Statement) -> bool {
    !matches!(
        statement,
        Statement::BlockStatement(_)
            | Statement::BreakStatement(_)
            | Statement::ContinueStatement(_)
            | Statement::DebuggerStatement(_)
            | Statement::DoWhileStatement(_)
            | Statement::ExpressionStatement(_)
            | Statement::ForInStatement(_)
            | Statement::ForOfStatement(_)
            | Statement::ForStatement(_)
            | Statement::IfStatement(_)
            | Statement::LabeledStatement(_)
            | Statement::ReturnStatement(_)
            | Statement::SwitchStatement(_)
            | Statement::ThrowStatement(_)
            | Statement::TryStatement(_)
            | Statement::WhileStatement(_)
    )
}

impl<'a> Visit<'a> for Finder {
    fn visit_statements(&mut self, statements: &oxc_allocator::Vec<'a, Statement<'a>>) {
        for statement in statements {
            if !declares(statement) {
                self.add(statement.span(), Kind::Statements);
            }
            self.visit_statement(statement);
        }
    }

    fn visit_block_statement(&mut self, node: &BlockStatement<'a>) {
        self.add(Span::new(node.span.start + 1, node.span.end - 1), Kind::Statements);
        walk::walk_block_statement(self, node);
    }

    fn visit_function_body(&mut self, node: &FunctionBody<'a>) {
        let start = node.directives.last().map_or(node.span.start + 1, |last| last.span.end);
        self.add(Span::new(start, node.span.end - 1), Kind::Statements);
        walk::walk_function_body(self, node);
    }

    fn visit_function(&mut self, node: &Function<'a>, flags: ScopeFlags) {
        let is_simple = |parameter: &FormalParameter| parameter.initializer.is_none() && parameter.pattern.is_binding_identifier();
        if self.of_module.contains(&node.span.start)
            && let Some(body) = &node.body
            && node.params.items.iter().all(is_simple)
            && node.params.rest.is_none()
        {
            let start = body.directives.last().map_or(body.span.start + 1, |last| last.span.end);
            let body = Span::new(start, body.span.end - 1);
            if !body.is_empty() {
                self.add(node.span, Kind::Function { body, is_generator: node.generator });
            }
        }
        walk::walk_function(self, node, flags);
    }

    fn visit_class(&mut self, node: &Class<'a>) {
        walk::walk_class(self, node);
        if let Some((constructor, call)) = call_of_parent(node) {
            self.places.retain(|Place { span, .. }| !(constructor.contains_inclusive(*span) && span.contains_inclusive(call)));
        }
    }

    fn visit_arrow_function_expression(&mut self, node: &ArrowFunctionExpression<'a>) {
        if let Some(body) = node.body.as_expression() {
            self.add(body.span(), Kind::Value);
        }
        walk::walk_arrow_function_expression(self, node);
    }

    fn visit_export_default_declaration(&mut self, node: &ExportDefaultDeclaration<'a>) {
        node.declaration.as_expression().into_iter().for_each(|value| self.add_value(value, Some("default")));
        walk::walk_export_default_declaration(self, node);
    }

    fn visit_variable_declarator(&mut self, node: &VariableDeclarator<'a>) {
        if let Some(init) = &node.init {
            match self.constants.remove(&init.span().start) {
                Some(uses) => self.add(init.span(), Kind::Constant(uses)),
                None => self.add_value(init, node.id.get_identifier_name().as_deref()),
            }
        }
        walk::walk_variable_declarator(self, node);
    }

    fn visit_assignment_pattern(&mut self, node: &AssignmentPattern<'a>) {
        self.add_value(&node.right, node.left.get_identifier_name().as_deref());
        walk::walk_assignment_pattern(self, node);
    }

    fn visit_formal_parameter(&mut self, node: &FormalParameter<'a>) {
        node.initializer.iter().for_each(|value| self.add_value(value, node.pattern.get_identifier_name().as_deref()));
        walk::walk_formal_parameter(self, node);
    }

    fn visit_property_definition(&mut self, node: &PropertyDefinition<'a>) {
        if node.r#type == PropertyDefinitionType::PropertyDefinition {
            node.value.iter().for_each(|value| self.add_value(value, node.key.static_name().as_ref().and_then(|name| name.as_str())));
        }
        walk::walk_property_definition(self, node);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use super::*;
    use crate::paths::node;
    use crate::syntax::Lines;
    use crate::trials::{Wanted, each_of, trials_in};

    /// Run modules one after another, each in a module of its own, and give what each prints.
    fn printed(modules: &[(String, usize)]) -> Vec<String> {
        run(
            modules,
            "JSON.stringify(seen, (_, value) => (value === undefined ? \"undefined\" : typeof value === \"function\" ? \"function \" + value.name : value))",
        )
    }

    /// The same with `print` instead, which knows what the module gave as `seen`, and its run.
    fn run(modules: &[(String, usize)], print: &str) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let runs = modules.iter().enumerate().map(|(index, (text, on))| {
            fs::write(dir.path().join(format!("m{index}.ts")), text).unwrap();
            format!("await run(\"./m{index}.ts\", {on});\n")
        });
        let program = format!(
            r#"async function run(name, on) {{
  const reached = new Set();
  const own = globalThis.__maomao_run = {{ values: new Map(), seen: new Map(), states: [], go() {{}}, reach: (place) => (reached.add(place), PLACES[on] === place ? on : 0) }};
  const seen = [];
  try {{
    const module = await import(name);
    for (const args of [[], [0], [1, "a"], [5, "bcd"], [-1, ""]]) {{
      try {{ seen.push(module.f(...args)); }} catch (error) {{ seen.push(String(error)); }}
    }}
    seen.push(module.shared);
  }} catch (error) {{ seen.push(error.name); }}
  console.log({print});
}}
const PLACES = JSON.parse(process.argv[2]);
{}"#,
            runs.collect::<String>()
        );
        fs::write(dir.path().join("run.mjs"), program).unwrap();
        let places = PLACES.with_borrow(|places| serde_json::to_string(places).unwrap());
        let run = Command::new(node().unwrap()).args(["run.mjs", &places]).current_dir(dir.path()).output().unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        String::from_utf8(run.stdout).unwrap().lines().map(str::to_owned).collect()
    }

    thread_local! {
        static PLACES: std::cell::RefCell<Vec<Option<usize>>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    const CODE: &str = r#"
const table = { a: 1, b: 2 };
const STEP = 3;
const LETTERS = /[a-c]+/g;
const PREFIX = "x";
export const SHOWN = 5;
const SHARED = 6;
const EARLY = 4;
const early = EARLY + 1;
let calls = 0;
export function f(n = 2, word = "xy") {
  calls++; // counts
  const { a, b = n + 1 } = { a: word.length } as { a: number; b?: number };
  const double = (m: number) => m * 2;
  const named = () => {};
  let total = 0;
  outer: for (const char of word) {
    for (let i = 0; i < 3; i++) {
      if (char === "c") continue outer;
      if (i > 1 && total > 10) break outer;
      total += double(i) + a;
    }
  }
  switch (n) {
    case 0:
      total -= 1;
      break;
    case 1: {
      const more = b ?? 0;
      total += more;
    }
    default:
      total *= 3;
  }
  if (n < 0) {
    total = -total;
  } else {
    total += g(n);
  }
  function g(m: number) {
    if (m > 2) return m;
    return g(m + 1) || 7;
  }
  class Box {
    size = total + 1;
    static of = table.a;
    get() {
      return this.size;
    }
  }
  let letters = 0;
  while (LETTERS.exec(word)) letters += STEP;
  const later = join(
    word,
    PREFIX,
  );
  return [total, named, new Box().get(), Box.of, b, table.b > 1 ? "big" : "small", calls, letters, later, SHOWN, SHARED, early, pick(1, 2), pick.name]
}
function join(
  one: string,
  other: string,
) {
  "use strict";
  return this === undefined ? one + PREFIX + other : arguments.length;
}
const pick = (
  one: number,
  other: number,
) => one - other;
export { SHARED as shared };
"#;

    fn trials_of_code() -> Vec<std::sync::Arc<crate::trials::Trial>> {
        let lines: Lines = (1..=CODE.lines().count()).collect();
        let trials = each_of(&trials_in("m.ts", CODE, &Wanted { lines, around: Lines::new(), moved: None, with_variants: true }));
        trials.into_iter().filter(|trial| trial.runs() > 0 && !trial.line.text.contains("i++")).collect()
    }

    #[test]
    fn tells_which_changes_give_the_same_values() {
        let trials = trials_of_code();
        let edits: Vec<&Edit> = trials.iter().map(|trial| &trial.edit).collect();
        let found = switched("m.ts", CODE, &edits, &(1..=edits.len()).collect::<Vec<_>>(), 1, Path::new("out")).unwrap();
        PLACES.set(vec![None]);
        let seen: Vec<(usize, bool)> =
            serde_json::from_str(&run(&[(found.text, 0)], "JSON.stringify([...own.seen].filter(([id]) => id > 0))")[0]).unwrap();
        let same: Vec<usize> = seen.iter().filter(|(_, is_same)| *is_same).map(|(id, _)| *id).collect();
        assert!(same.len() > 1 && seen.len() > same.len() + 10, "{} of {}", same.len(), seen.len());
        let without = (CODE.to_owned(), 0);
        let direct = printed(&[without].into_iter().chain(same.iter().map(|id| (trials[id - 1].mutated(), 0))).collect::<Vec<_>>());
        for (id, one) in same.iter().zip(&direct[1..]) {
            assert_eq!(one, &direct[0], "{:?}", trials[id - 1].line);
        }
    }

    #[test]
    fn does_not_take_it_for_the_same_when_one_throws() {
        // Without the word, which the first two calls leave out.
        let text = "export const f = (n, word) => {\n  if (word.length > 0) return 1;\n  return 2;\n};\n";
        let at = text.find("word.length").unwrap();
        let edits = [Edit::new(at, at + 11, "word?.length"), Edit::new(at, at + 11, "word.length + 0")];
        let found = switched("m.ts", text, &[&edits[0], &edits[1]], &[1, 2], 1, Path::new("out")).unwrap();
        PLACES.set(vec![None]);
        assert_eq!(run(&[(found.text, 0)], "JSON.stringify([...own.seen].filter(([id]) => id > 0))"), ["[[1,false],[2,false]]"]);
    }

    #[test]
    fn only_compares_what_does_nothing_but_give_a_value() {
        let compared = |code: &str, from: &str, to: &str| {
            let text = format!("export const f = (a, b) => {{\n  {code}\n}};\n");
            let at = text.find(code).unwrap() + code.find(from).unwrap();
            let edit = Edit::new(at, at + from.len(), to);
            let found = switched("m.ts", &text, &[&edit], &[1], 1, Path::new("out")).unwrap();
            // Besides the function itself.
            found.text.matches("__maomao_look(").count() > 1
        };
        assert!(compared("if (a > b) return 1;", ">", ">="));
        assert!(compared("let c = a.size && b;", "&&", "||"));
        assert!(!compared("if (a.pop() > b) return 1;", ">", ">="));
        assert!(!compared("let c = a() && b;", "a() && b", "b"));
        assert!(!compared("let c = (a += 1) > b;", ">", ">="));
        assert!(!compared("let c = a && b;", "a && b", "a()"));
        assert!(!compared("a(b > 1);", ">", ">="));
    }

    #[test]
    fn does_what_the_file_with_each_change_does() {
        let trials = trials_of_code();
        let edits: Vec<&Edit> = trials.iter().map(|trial| &trial.edit).collect();
        let ids: Vec<usize> = (1..=edits.len()).collect();
        let found = switched("m.ts", CODE, &edits, &ids, 1, Path::new("out")).unwrap();
        PLACES.set([None].into_iter().chain(found.places.iter().map(|place| Some(*place))).collect());

        let is_whole = |id: &usize| Some(found.places[id - 1]) == found.whole;
        let on: Vec<usize> = (1..=edits.len()).filter(|id| !is_whole(id)).collect();
        let switched: Vec<_> = [0].iter().chain(&on).map(|id| (found.text.clone(), *id)).collect();
        let direct: Vec<_> =
            [CODE.to_owned()].into_iter().chain(on.iter().map(|id| trials[id - 1].mutated())).map(|text| (text, 0)).collect();
        let (switched, direct) = (printed(&switched), printed(&direct));
        assert!(direct[0].starts_with("[["), "{}", direct[0]);
        for (at, (one, other)) in switched.iter().zip(&direct).enumerate() {
            let name = at.checked_sub(1).map(|at| &trials[on[at] - 1].line);
            assert_eq!(one, other, "{name:?}");
        }
        // Only the lines without which a name is not there.
        let left_out: Vec<_> = (1..=edits.len()).filter(is_whole).map(|id| &trials[id - 1].line).collect();
        assert!(left_out.iter().all(|line| line.change.is_none()));
        assert_eq!(left_out.iter().map(|line| line.line).collect::<Lines>(), Lines::from([2, 3, 4, 5, 6, 7, 8, 9, 10, 70]));
        assert!(on.len() > 60);
        // That the file loads is known without any of its places.
        let reached = run(&[(found.text.clone(), 0)], "JSON.stringify([...reached])");
        assert!(serde_json::from_str::<Vec<usize>>(&reached[0]).unwrap().contains(&found.whole.unwrap()));
        let changing = direct.iter().filter(|one| **one != direct[0]).count();
        assert!(changing > 40, "{changing} of {}", on.len());
    }

    #[test]
    fn keeps_the_numbers_of_the_lines_before_the_first_place_and_its_size_near_that_of_the_changes() {
        let body = "  a.b(c);\n".repeat(200);
        let text = format!("export const f = (a, c) => {{\n{body}}};\n");
        let at = text.find("b(c)").unwrap();
        let edits: Vec<Edit> = (0..200).map(|index| Edit::new(at + index * 10, at + index * 10 + 1, "d")).collect();
        let found =
            switched("a.js", &text, &edits.iter().collect::<Vec<_>>(), &(1..=200).collect::<Vec<_>>(), 1, Path::new("out")).unwrap();
        assert!(found.text.starts_with("export const f = (a, c) => {\n  if (__maomao(1)) {a.b(c);"));
        // Apart from what every file gets once.
        let each = (found.text.len() - text.len() - switch(Path::new("out")).len()) / 200;
        assert!(each < 70, "{each}");
    }
}
