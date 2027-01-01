use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;

use indexmap::IndexSet;
use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_span::GetSpan;
use oxc_syntax::scope::ScopeFlags;

use crate::paths::{normalize, text as path_text};
use crate::syntax::parse;
use crate::task::{cores, spread};
use crate::text::{distinct, pattern};

pattern! {
    LOADED = r#"\b(?:from|import|require|glob|src\s*=)\s*\(?\s*["'`]([^"'`\n]+)["'`]"#;
}

/// What a module takes from another one.
#[derive(Clone, Debug, PartialEq)]
enum Taken {
    Name(String),
    All,
}

/// A statement of the top level.
#[derive(Debug, Default)]
struct Part {
    start: usize,
    end: usize,
    declares: Vec<String>,
    /// The names it gives to other modules by itself, as `export { a } from "./a.ts"` does.
    gives: Vec<String>,
    /// The names it uses, whether or not they are of the top level.
    uses: HashSet<String>,
    /// The modules it loads when it runs.
    loads: Vec<String>,
    /// The patterns of more that it loads, as `import.meta.glob` takes them.
    patterns: Vec<String>,
    /// The names that the module declares itself and that a call can change while this loads: it is made on
    /// them, as `a.b()` is on `a`, or they are given to it.
    touches: Vec<String>,
}

/// What a module declares, and what that uses.
#[derive(Debug, Default)]
struct Module {
    parts: Vec<Part>,
    /// What each name is in which module.
    imports: HashMap<String, (String, Taken)>,
    /// The name in this module for each that it exports.
    exports: HashMap<String, String>,
    /// What it exports of others: the name here, or None for all of them.
    passes_on: Vec<(Option<String>, String, Taken)>,
    /// Every module that it loads.
    loads: IndexSet<String>,
    /// The modules that a test file puts something else in place of.
    mocks: Vec<(String, Mocked)>,
    /// The modules that it loads as they are, whatever is in place of them.
    actual: Vec<String>,
    /// The names of its top level that are functions or classes.
    functions: HashSet<String>,
    /// Whether it is taken to use all that it loads, and to give that to every module that loads it: one in
    /// another language, such as a `.vue` file, or one that does not parse.
    uses_all: bool,
}

/// Tells which files use a piece of code, going by the names in the modules of a repository. It takes
/// what a declaration makes at load for what only those use who name it, or a name of the module that a
/// call there can change.
pub struct Uses {
    modules: HashMap<String, Module>,
    /// The file that each link leads to.
    links: HashMap<String, String>,
}

/// A name that a module gives to others, or None for what it does when it loads.
type Given = (String, Option<String>);

/// Where a part of a text starts and ends.
pub type Range = (usize, usize);

/// What a mock puts something else in place of.
#[derive(Debug)]
enum Mocked {
    /// All that the module gives, which does not load.
    All,
    /// These names, beside what the module gives by itself.
    Names(HashSet<String>),
    /// The functions and classes, as a mock without a factory does. The module loads, and its other values stay.
    Functions,
}

impl Uses {
    /// Read the modules, given by their names in `root`.
    pub fn read(root: &Path, files: &[String]) -> Self {
        let mut own = Self { modules: HashMap::new(), links: HashMap::new() };
        own.add(root, files);
        own
    }

    pub fn has(&self, file: &str) -> bool {
        self.modules.contains_key(file) || self.links.contains_key(file)
    }

    /// Read more modules, and the files that those load by a path although they were not given: files in other
    /// languages, such as `.vue` files, and files that Git ignores. A link is the file that it leads to.
    pub fn add(&mut self, root: &Path, files: &[String]) {
        let whole = fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
        // A file with the one in the root that it leads to, when it is a link, or in a directory that is one.
        let with_real = |file: String| {
            let real = fs::canonicalize(root.join(&file)).ok().and_then(|real| Some(path_text(real.strip_prefix(&whole).ok()?)));
            let real = real.filter(|real| *real != file);
            (file, real)
        };
        let read = |file: &String| {
            let (file, real) = if root.join(file).is_symlink() { with_real(file.clone()) } else { (file.clone(), None) };
            let text = real.is_none().then(|| fs::read_to_string(root.join(&file)).ok()).flatten();
            // One that cannot be read uses nothing.
            let module = text.map(|text| module_of(&file, &text).unwrap_or_else(|| unparsed(&text))).unwrap_or_default();
            (file, real, module)
        };
        let is_there = |name: &str| !name.starts_with("..") && !name.contains("node_modules/") && root.join(name).is_file();
        let mut files = files.to_vec();
        while !files.is_empty() {
            // More files to read, each with what it leads to.
            let mut more: Vec<(String, Option<String>)> = Vec::new();
            for (file, real, module) in spread(&files, cores(), read) {
                match real {
                    Some(_) => more.push((file, real)),
                    None => drop(self.modules.insert(file, module)),
                }
            }
            let loaded = |file: &String| -> Vec<(String, Option<String>)> {
                let loads = self.modules.get(file).into_iter().flat_map(|module| &module.loads);
                let unknown = loads.filter_map(|load| path_of(file, load)).filter(|path| self.named(path).is_none());
                let found = unknown.filter_map(|path| standing_for(&path, |name| is_there(name).then(|| name.to_owned())));
                found.map(with_real).collect()
            };
            more.extend(spread(&files, cores(), loaded).into_iter().flatten());
            files = distinct(more.iter().map(|(file, real)| real.as_ref().unwrap_or(file)).filter(|file| !self.has(file)));
            self.links.extend(more.into_iter().filter_map(|(file, real)| Some((file, real?))));
        }
    }

    /// Whether a test file starts processes itself, for which its tests mostly wait.
    pub fn starts_processes(&self, file: &str) -> bool {
        let is_it = |name: &str| name.strip_prefix("node:").unwrap_or(name) == "child_process";
        let of = |module: &Module| module.loads.iter().any(|name| is_it(name)) && !module.mocks.iter().any(|(name, _)| is_it(name));
        self.modules.get(file).is_some_and(of)
    }

    /// The modules to resolve, each with one that asks for it: those that a package has a name for look
    /// the same from everywhere in it.
    pub fn to_resolve(&self) -> Vec<(String, String)> {
        let mut found: IndexSet<(String, String)> = IndexSet::new();
        for (file, module) in &self.modules {
            let named = module.loads.iter().filter(|name| !name.starts_with('.') && !name.starts_with("node:"));
            found.extend(named.map(|name| (name.clone(), file.clone())));
        }
        found.into_iter().collect()
    }

    /// The files that use what is in any of the ranges of `file`, each with how many modules it is away,
    /// where `resolved` has the file of each module that is not named by a path. None when it cannot tell.
    pub fn of(&self, file: &str, ranges: &[Range], resolved: &HashMap<(String, String), String>) -> Option<HashMap<String, usize>> {
        self.modules.get(file)?;
        let mut importers: HashMap<&str, Vec<&str>> = HashMap::new();
        for (name, module) in &self.modules {
            let loaded = module.loads.iter().filter_map(|load| self.target(name, load, resolved));
            let patterns = module.parts.iter().flat_map(|part| &part.patterns);
            let matched = patterns.flat_map(|pattern| self.modules.keys().filter(move |file| is_named(name, pattern, file)));
            for target in loaded.chain(matched.map(String::as_str)) {
                importers.entry(target).or_default().push(name);
            }
        }
        let mut found = self.follow(file, ranges, resolved, &importers, &HashMap::new());
        let mocking: Vec<(&String, HashMap<&str, &Mocked>)> = found
            .keys()
            .map(|name| {
                let module = &self.modules[name];
                let actual: Vec<&str> = module.actual.iter().filter_map(|load| self.target(name, load, resolved)).collect();
                let mocks = module.mocks.iter().filter_map(|(load, mocked)| Some((self.target(name, load, resolved)?, mocked)));
                // The real one is there too then.
                (name, mocks.filter(|(target, _)| !actual.contains(target)).collect())
            })
            .filter(|(_, mocks): &(_, HashMap<_, _>)| mocks.keys().any(|mocked| found.contains_key(*mocked)))
            .collect();
        let is_apart = |(name, mocks): &(&String, HashMap<_, _>)| {
            let still = self.follow(file, ranges, resolved, &importers, mocks);
            (!still.contains_key(*name)).then(|| (*name).clone())
        };
        let apart: Vec<String> = spread(&mocking, cores(), is_apart).into_iter().flatten().collect();
        found.retain(|name, _| !apart.contains(name));
        Some(found)
    }

    /// The files that use it, for a test file that has something else in place of the names in `mocks`.
    fn follow(
        &self,
        file: &str,
        ranges: &[Range],
        resolved: &HashMap<(String, String), String>,
        importers: &HashMap<&str, Vec<&str>>,
        mocks: &HashMap<&str, &Mocked>,
    ) -> HashMap<String, usize> {
        let module = &self.modules[file];
        let mut seen: HashSet<Given> = HashSet::new();
        let mut found: HashMap<String, usize> = HashMap::from([(file.to_owned(), 0)]);
        let mut open: VecDeque<Given> = VecDeque::new();
        let first = |part: &Part| ranges.iter().any(|(start, end)| part.start < (*end).max(start + 1) && *start < part.end);
        self.spread_in(file, module, module.parts.iter().map(first).collect(), HashSet::new(), &mut open);
        while let Some(given) = open.pop_front() {
            if !seen.insert(given.clone()) {
                continue;
            }
            let (from, name) = given;
            let is_mocked = |mocked: &Mocked| match (mocked, &name) {
                (Mocked::All, _) => true,
                (Mocked::Names(names), Some(name)) => names.contains(name),
                (Mocked::Functions, Some(name)) => {
                    let giving = &self.modules[&from];
                    giving.exports.get(name).is_some_and(|local| giving.functions.contains(local))
                }
                (_, None) => false,
            };
            if mocks.get(from.as_str()).is_some_and(|mocked| is_mocked(mocked)) {
                continue;
            }
            let away = found[&from] + 1;
            for importer in importers.get(from.as_str()).into_iter().flatten() {
                let module = &self.modules[*importer];
                let is_from = |load: &str| self.target(importer, load, resolved) == Some(from.as_str());
                let Some(name) = &name else {
                    // What the module does when it loads can change anything.
                    found.entry((*importer).to_owned()).or_insert(away);
                    open.push_back(((*importer).to_owned(), None));
                    continue;
                };
                let takes = |taken: &Taken| *taken == Taken::All || *taken == Taken::Name(name.clone());
                let named = module.imports.iter().filter(|(_, (load, taken))| takes(taken) && is_from(load));
                let named: HashSet<String> = named.map(|(local, _)| local.clone()).collect();
                let loads = |part: &Part| {
                    part.loads.iter().any(|load| is_from(load)) || part.patterns.iter().any(|pattern| is_named(importer, pattern, &from))
                };
                let used: Vec<bool> = module.parts.iter().map(loads).collect();
                for (own, load, taken) in &module.passes_on {
                    if takes(taken) && is_from(load) {
                        found.entry((*importer).to_owned()).or_insert(away);
                        open.push_back(((*importer).to_owned(), Some(own.clone().unwrap_or_else(|| name.clone()))));
                    }
                }
                if !named.is_empty() || used.contains(&true) || module.uses_all {
                    found.entry((*importer).to_owned()).or_insert(away);
                    self.spread_in(importer, module, used, named, &mut open);
                }
            }
        }
        found
    }

    /// Find what of a module uses the names or is a part that does, and add what others get of that.
    fn spread_in(&self, file: &str, module: &Module, mut used: Vec<bool>, mut names: HashSet<String>, open: &mut VecDeque<Given>) {
        loop {
            for (part, used) in module.parts.iter().zip(&used) {
                if *used {
                    names.extend(part.declares.iter().chain(&part.touches).cloned());
                }
            }
            let mut has_more = false;
            for (part, used) in module.parts.iter().zip(&mut used) {
                if !*used && !part.uses.is_disjoint(&names) {
                    *used = true;
                    has_more = true;
                }
            }
            if !has_more {
                break;
            }
        }
        let used = || module.parts.iter().zip(&used).filter(|(_, used)| **used).map(|(part, _)| part);
        if module.uses_all || used().any(|part| part.declares.is_empty() && part.gives.is_empty()) {
            open.push_back((file.to_owned(), None));
        }
        let given = module.exports.iter().filter(|(_, local)| names.contains(*local)).map(|(name, _)| name);
        open.extend(given.chain(used().flat_map(|part| &part.gives)).map(|name| (file.to_owned(), Some(name.clone()))));
    }

    /// The file that a module loads by a name.
    fn target<'s>(&'s self, file: &str, load: &str, resolved: &'s HashMap<(String, String), String>) -> Option<&'s str> {
        match path_of(file, load) {
            Some(path) => self.named(&path),
            None => resolved.get(&(load.to_owned(), file.to_owned())).map(|name| self.links.get(name).unwrap_or(name).as_str()),
        }
    }

    /// The module that a path in the root stands for.
    fn named(&self, path: &str) -> Option<&str> {
        standing_for(path, |name| {
            let name = self.links.get(name).map_or(name, String::as_str);
            self.modules.get_key_value(name).map(|(name, _)| name.as_str())
        })
    }
}

/// What `known` has for the first of the names that a path can stand for: the file itself, one with an ending
/// in place of none or of that of JavaScript, or the `index` file of a directory.
fn standing_for<T>(path: &str, known: impl Fn(&str) -> Option<T>) -> Option<T> {
    let bare = path.rsplit_once('.').filter(|(_, end)| matches!(*end, "js" | "mjs" | "cjs" | "jsx")).map(|(bare, _)| bare);
    let endings = ["ts", "tsx", "mts", "cts", "js", "mjs", "cjs", "jsx"];
    // The root is a directory without a name.
    let directory = || if path.is_empty() { String::new() } else { format!("{path}/") };
    known(path)
        .or_else(|| endings.iter().find_map(|end| known(&format!("{path}.{end}"))))
        .or_else(|| bare.and_then(|bare| endings.iter().find_map(|end| known(&format!("{bare}.{end}")))))
        .or_else(|| endings.iter().find_map(|end| known(&format!("{}index.{end}", directory()))))
}

/// The path in the root that a module names another file by, unless it names it another way.
fn path_of(file: &str, load: &str) -> Option<String> {
    let load = load.split(['?', '#']).next().filter(|load| load.starts_with('.'))?;
    Some(path_text(&normalize(&Path::new(file).parent()?.join(load))))
}

fn text_of(literal: &StringLiteral) -> String {
    literal.value.display().to_string()
}

/// A module of which only what looks like the names of the modules it loads can be read.
fn unparsed(text: &str) -> Module {
    let (patterns, loads): (Vec<String>, Vec<String>) =
        LOADED.captures_iter(text).map(|found| found[1].to_owned()).partition(|name| name.contains('*'));
    Module { parts: vec![Part { patterns, ..Part::default() }], loads: loads.into_iter().collect(), uses_all: true, ..Module::default() }
}

const WILDCARDS: [char; 8] = ['*', '?', '[', ']', '{', '}', '(', ')'];

/// Whether a pattern in a module can name a file, as far as the directories before its first wildcard and
/// the text after its last one tell. What stands for a directory there, such as `@`, can be any.
fn is_named(file: &str, pattern: &str, target: &str) -> bool {
    let start = pattern.split(WILDCARDS).next().and_then(|start| start.rsplit_once('/')).map_or("", |(start, _)| start);
    let end = pattern.rsplit(WILDCARDS).next().unwrap_or_default();
    let is_inside = match path_of(file, start) {
        Some(directory) => directory.is_empty() || target.starts_with(&format!("{directory}/")),
        None => {
            let directory = start.split_once('/').map_or("", |(_, rest)| rest);
            directory.is_empty() || format!("/{target}").contains(&format!("/{directory}/"))
        }
    };
    is_inside && target.ends_with(end)
}

fn module_of(file: &str, text: &str) -> Option<Module> {
    let allocator = Allocator::default();
    let program = parse(&allocator, file, text)?;
    let mut module = Module::default();
    for statement in &program.body {
        read(statement, &mut module);
    }
    for part in &module.parts {
        module.loads.extend(part.loads.iter().cloned());
    }
    // A call on what another module gives changes it for more than those that use it here.
    let own: HashSet<&String> =
        module.parts.iter().flat_map(|part| &part.declares).filter(|name| !module.imports.contains_key(*name)).collect();
    let touched = |part: &Part| part.touches.iter().filter(|name| own.contains(name)).cloned().collect();
    let touched: Vec<Vec<String>> = module.parts.iter().map(touched).collect();
    module.parts.iter_mut().zip(touched).for_each(|(part, touched)| part.touches = touched);
    let imported = module.imports.values().map(|(load, _)| load).chain(module.passes_on.iter().map(|(_, load, _)| load));
    module.loads.extend(imported.cloned().collect::<Vec<_>>());
    Some(module)
}

/// Where a statement starts, which is before `export` for a class with decorators there.
fn start_of(statement: &Statement) -> u32 {
    let class = match statement {
        Statement::ExportDeclaration(export) => match &export.declaration {
            Declaration::ClassDeclaration(class) => Some(class),
            _ => None,
        },
        Statement::ExportDefaultDeclaration(export) => match &export.declaration {
            ExportDefaultDeclarationKind::ClassDeclaration(class) => Some(class),
            _ => None,
        },
        _ => None,
    };
    let decorators = class.into_iter().flat_map(|class| &class.decorators).map(|decorator| decorator.span.start);
    decorators.fold(statement.span().start, u32::min)
}

fn read(statement: &Statement, module: &mut Module) {
    let mut part = Part { start: start_of(statement) as usize, end: statement.span().end as usize, ..Part::default() };
    match statement {
        Statement::ImportDeclaration(import) => {
            let load = text_of(&import.source);
            if import.import_kind.is_type() {
                return;
            }
            module.loads.insert(load.clone());
            for one in import.specifiers.iter().flatten() {
                let (local, taken) = match one {
                    ImportDeclarationSpecifier::ImportSpecifier(one) if one.import_kind.is_type() => continue,
                    ImportDeclarationSpecifier::ImportSpecifier(one) => (&one.local, Taken::Name(one.imported.name().to_string())),
                    ImportDeclarationSpecifier::ImportDefaultSpecifier(one) => (&one.local, Taken::Name("default".to_owned())),
                    ImportDeclarationSpecifier::ImportNamespaceSpecifier(one) => (&one.local, Taken::All),
                };
                module.imports.insert(local.name.to_string(), (load.clone(), taken));
                part.declares.push(local.name.to_string());
            }
        }
        Statement::ExportAllDeclaration(export) if !export.export_kind.is_type() => {
            let load = text_of(&export.source);
            let own = export.exported.as_ref().map(|name| name.name().to_string());
            part.gives.extend(own.clone());
            module.passes_on.push((own, load, Taken::All));
        }
        Statement::ExportFromDeclaration(export) if !export.export_kind.is_type() => {
            for one in export.specifiers.iter().filter(|one| !one.export_kind.is_type()) {
                let taken = Taken::Name(one.local.name().to_string());
                part.gives.push(one.exported.name().to_string());
                module.passes_on.push((Some(one.exported.name().to_string()), text_of(&export.source), taken));
            }
        }
        Statement::ExportNamedDeclaration(export) if !export.export_kind.is_type() => {
            for one in &export.specifiers {
                part.gives.push(one.exported.name().to_string());
                module.exports.insert(one.exported.name().to_string(), one.local.name().to_string());
            }
        }
        statement => {
            let mut names = Names::default();
            if let Some((load, mocked, factory)) = mock_of(statement) {
                module.loads.insert(load.clone());
                module.mocks.push((load, mocked));
                factory.into_iter().for_each(|factory| names.visit_expression(factory));
            } else {
                names.visit_statement(statement);
                module.actual.append(&mut names.actual);
            }
            let declares = declared(statement, module);
            part = Part { declares, uses: names.uses, loads: names.loads, patterns: names.patterns, touches: names.touches, ..part };
        }
    }
    module.parts.push(part);
}

/// What a call of `vi.mock` puts something else in place of, unless that cannot be told.
fn mock_of<'s, 'a>(statement: &'s Statement<'a>) -> Option<(String, Mocked, Option<&'s Expression<'a>>)> {
    let Statement::ExpressionStatement(statement) = statement else { return None };
    let Expression::CallExpression(call) = &statement.expression else { return None };
    let Expression::StaticMemberExpression(callee) = &call.callee else { return None };
    if !matches!(&callee.object, Expression::Identifier(object) if matches!(object.name.as_str(), "vi" | "vitest"))
        || callee.property.name != "mock"
    {
        return None;
    }
    let load = match call.arguments.first()?.as_expression()? {
        Expression::ImportExpression(import) => &import.source,
        other => other,
    };
    let Expression::StringLiteral(load) = load else { return None };
    let load = text_of(load);
    let Some(factory) = call.arguments.get(1) else { return Some((load, Mocked::Functions, None)) };
    let factory = factory.as_expression()?;
    let Expression::ArrowFunctionExpression(function) = factory else { return None };
    let Expression::ObjectExpression(object) = function.body.as_expression()?.without_parentheses() else { return None };
    let mut names = HashSet::new();
    let mut has_others = false;
    for property in &object.properties {
        match property {
            ObjectPropertyKind::SpreadProperty(_) => has_others = true,
            ObjectPropertyKind::ObjectProperty(property) => drop(names.insert(property.key.static_name()?.as_str()?.to_owned())),
            _ => return None,
        }
    }
    Some((load, if has_others { Mocked::Names(names) } else { Mocked::All }, Some(factory)))
}

/// Whether a value is a function or a class.
fn is_function(value: &Expression) -> bool {
    let value = value.get_inner_expression();
    matches!(value, Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) | Expression::ClassExpression(_))
}

/// The names that a statement declares, of which it notes the exported ones, and the functions and classes.
fn declared(statement: &Statement, module: &mut Module) -> Vec<String> {
    let of = |declaration: &Declaration, module: &mut Module| -> Vec<String> {
        let (names, are_functions): (Vec<String>, bool) = match declaration {
            Declaration::VariableDeclaration(variables) => {
                let mut bound = Bound::default();
                variables.declarations.iter().for_each(|one| bound.visit_binding_pattern(&one.id));
                (bound.0, variables.declarations.iter().all(|one| one.init.as_ref().is_some_and(is_function)))
            }
            other => {
                let are_functions = matches!(other, Declaration::FunctionDeclaration(_) | Declaration::ClassDeclaration(_));
                (other.id().map(|id| id.name.to_string()).into_iter().collect(), are_functions)
            }
        };
        module.functions.extend(names.iter().filter(|_| are_functions).cloned());
        names
    };
    match statement {
        Statement::ExportDeclaration(export) => {
            let names = of(&export.declaration, module);
            module.exports.extend(names.iter().map(|name| (name.clone(), name.clone())));
            names
        }
        Statement::ExportDefaultDeclaration(export) => {
            let own = match &export.declaration {
                ExportDefaultDeclarationKind::FunctionDeclaration(function) => function.id.as_ref(),
                ExportDefaultDeclarationKind::ClassDeclaration(class) => class.id.as_ref(),
                _ => None,
            };
            let own = own.map(|id| id.name.to_string());
            let is_declared = matches!(
                &export.declaration,
                ExportDefaultDeclarationKind::FunctionDeclaration(_) | ExportDefaultDeclarationKind::ClassDeclaration(_)
            );
            if is_declared || export.declaration.as_expression().is_some_and(is_function) {
                module.functions.insert("default".to_owned());
            }
            module.exports.insert("default".to_owned(), "default".to_owned());
            ["default".to_owned()].into_iter().chain(own).collect()
        }
        statement => statement.as_declaration().map(|declaration| of(declaration, module)).unwrap_or_default(),
    }
}

#[derive(Default)]
struct Bound(Vec<String>);

impl<'a> Visit<'a> for Bound {
    fn visit_binding_identifier(&mut self, node: &BindingIdentifier<'a>) {
        self.0.push(node.name.to_string());
    }

    fn visit_expression(&mut self, _: &Expression<'a>) {}
}

/// The names that code uses, and the modules it loads.
#[derive(Default)]
struct Names {
    uses: HashSet<String>,
    loads: Vec<String>,
    patterns: Vec<String>,
    /// The modules it loads with `vi.importActual`.
    actual: Vec<String>,
    /// The names that a call is made on or given outside of a function, which runs when the module loads.
    touches: Vec<String>,
    /// How many functions are around the code.
    depth: usize,
}

/// The name that a call is made on, as `a` in `a.b.c()` and in `a.b().c()`.
fn receiver<'s>(callee: &'s Expression) -> Option<&'s str> {
    match callee.as_member_expression()?.object().get_inner_expression() {
        Expression::Identifier(name) => Some(name.name.as_str()),
        Expression::CallExpression(call) => receiver(&call.callee),
        other => receiver(other),
    }
}

impl<'a> Visit<'a> for Names {
    fn visit_identifier_reference(&mut self, node: &IdentifierReference<'a>) {
        if !self.uses.contains(node.name.as_str()) {
            self.uses.insert(node.name.to_string());
        }
    }

    fn visit_ts_type(&mut self, _: &TSType<'a>) {}

    fn visit_ts_interface_declaration(&mut self, _: &TSInterfaceDeclaration<'a>) {}

    fn visit_function(&mut self, node: &Function<'a>, flags: ScopeFlags) {
        self.depth += 1;
        walk::walk_function(self, node, flags);
        self.depth -= 1;
    }

    fn visit_arrow_function_expression(&mut self, node: &ArrowFunctionExpression<'a>) {
        self.depth += 1;
        walk::walk_arrow_function_expression(self, node);
        self.depth -= 1;
    }

    fn visit_import_expression(&mut self, node: &ImportExpression<'a>) {
        self.load(&node.source, true);
        walk::walk_import_expression(self, node);
    }

    /// Such as `vi.importActual("./a.ts")` and `new URL("./a.ts", import.meta.url)`.
    fn visit_call_expression(&mut self, node: &CallExpression<'a>) {
        let first = node.arguments.first().and_then(Argument::as_expression);
        let is_meta = |callee: &StaticMemberExpression| matches!(callee.object, Expression::ImportMeta(_));
        if matches!(&node.callee, Expression::StaticMemberExpression(callee) if callee.property.name == "glob" && is_meta(callee)) {
            let patterns: Vec<&Expression> = match first {
                Some(Expression::ArrayExpression(all)) => all.elements.iter().filter_map(ArrayExpressionElement::as_expression).collect(),
                first => first.into_iter().collect(),
            };
            patterns.into_iter().for_each(|pattern| self.pattern(pattern));
        } else if let Some(first) = first {
            let name = node.callee_name();
            self.load(first, matches!(name, Some("require" | "importActual" | "importMock" | "doMock")));
            if let (Some("importActual"), Expression::StringLiteral(first)) = (name, first) {
                self.actual.push(text_of(first));
            }
        }
        self.touch(receiver(&node.callee), &node.arguments);
        walk::walk_call_expression(self, node);
    }

    fn visit_new_expression(&mut self, node: &NewExpression<'a>) {
        node.arguments.first().and_then(Argument::as_expression).into_iter().for_each(|first| self.load(first, false));
        self.touch(None, &node.arguments);
        walk::walk_new_expression(self, node);
    }
}

impl Names {
    /// Note what a call is made on and the names it is given, unless it is in a function, which runs later.
    fn touch(&mut self, receiver: Option<&str>, arguments: &[Argument]) {
        let given = arguments.iter().filter_map(|argument| match argument.as_expression()? {
            Expression::Identifier(name) => Some(name.name.as_str()),
            _ => None,
        });
        self.touches.extend(receiver.into_iter().chain(given).filter(|_| self.depth == 0).map(str::to_owned));
    }

    /// Take what names a module that the code loads. Unless that is sure, as it is in `import()`, it has to
    /// look like a path, or like a name that a package has for a file of its own.
    fn load(&mut self, name: &Expression, is_sure: bool) {
        match name {
            Expression::StringLiteral(name) => {
                self.loads.extend(Some(text_of(name)).filter(|name| is_sure || name.starts_with(['.', '#', '@', '~'])));
            }
            // What is put into one can be anything, so only one that starts with a text tells something.
            Expression::TemplateLiteral(name) if is_sure && !name.quasis[0].value.raw.is_empty() => {
                let text = name.quasis.iter().map(|part| part.value.raw.as_str()).collect::<Vec<_>>().join("*");
                let text = text.split('?').next().unwrap_or_default().to_owned();
                if name.quasis.len() > 1 { self.patterns.push(text) } else { self.loads.push(text) }
            }
            // As in `vi.mock(import("./a.ts"))`.
            Expression::ImportExpression(import) => self.load(&import.source, true),
            _ => {}
        }
    }

    /// Take a pattern of `import.meta.glob`, apart from one that only leaves files out.
    fn pattern(&mut self, pattern: &Expression) {
        let Expression::StringLiteral(pattern) = pattern else { return };
        let pattern = text_of(pattern);
        if !pattern.contains(WILDCARDS) {
            self.loads.push(pattern);
        } else if !pattern.starts_with('!') {
            self.patterns.push(pattern);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::is_parsed;

    /// The files that use the code from `|` to the end of the line in `a.ts`. A text after `->` is what a link leads
    /// to. It is given the files in JavaScript and TypeScript that are not in `made`, as if Git ignored that.
    fn using(files: &[(&str, &str)]) -> Vec<(String, usize)> {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let file = dir.path().join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            match text.strip_prefix("->") {
                Some(target) => std::os::unix::fs::symlink(target, file).unwrap(),
                None => fs::write(file, text.replace('|', "")).unwrap(),
            }
        }
        let is_given = |name: &String| is_parsed(name) && !name.starts_with("made/");
        let names: Vec<String> = files.iter().map(|(name, _)| (*name).to_owned()).filter(is_given).collect();
        let uses = Uses::read(dir.path(), &names);
        let resolve = |(name, by): (String, String)| {
            let file = format!("{}.ts", name.strip_prefix("#/").or_else(|| name.strip_prefix("$lib/"))?);
            Some(((name, by), file))
        };
        let resolved = uses.to_resolve().into_iter().filter_map(resolve).collect();
        let (before, after) = files[0].1.split_once('|').unwrap();
        let line = (before.len(), before.len() + after.find('\n').unwrap_or(after.len()));
        let mut found: Vec<(String, usize)> = uses.of("a.ts", &[line], &resolved).unwrap().into_iter().collect();
        found.sort();
        found
    }

    fn away(files: &[(&str, usize)]) -> Vec<(String, usize)> {
        files.iter().map(|(name, away)| ((*name).to_owned(), *away)).collect()
    }

    const A: &str = "export function f() { return |1; }\nexport const g = () => f() + 1;\nexport const other = 2;\ninterface I { f: 1 }\n";

    #[test]
    fn tells_which_files_start_processes_themselves() {
        let dir = tempfile::tempdir().unwrap();
        let files = [
            ("starts.ts", "import { spawn } from \"node:child_process\";\n"),
            ("mocks.ts", "import { spawn } from \"node:child_process\";\nvi.mock(\"node:child_process\");\n"),
            ("other.ts", "import \"./starts.ts\";\n"),
        ];
        files.iter().for_each(|(name, text)| fs::write(dir.path().join(name), text).unwrap());
        let uses = Uses::read(dir.path(), &files.map(|(name, _)| name.to_owned()));
        assert_eq!(files.map(|(name, _)| uses.starts_processes(name)), [true, false, false]);
    }

    #[test]
    fn follows_the_names_through_the_modules() {
        let found = using(&[
            ("a.ts", A),
            ("b.ts", "import { g as h } from \"./a.js\";\nconst own = () => h();\nexport { own as shared };\nexport const free = 1;\n"),
            ("c.ts", "export * from \"./b\";\nexport { other } from \"./a.ts\";\n"),
            ("d.ts", "import * as all from \"#/c\";\ntest(() => all.shared());\n"),
            ("e.ts", "import { free, other } from \"./c.ts\";\ntest(() => free + other);\n"),
            ("f.ts", "import type { g } from \"./a.ts\";\nimport { type f } from \"./a.ts\";\nlet x: typeof g;\ntest(() => x);\n"),
            ("g.ts", "import \"./b.ts\";\ntest(() => 1);\n"),
            ("h.ts", "test(async () => (await import(\"./b.ts\")).shared());\n"),
            ("i.ts", "vi.mock(\"node:fs\");\nconst b = await vi.importActual(\"./b\");\n"),
        ]);
        assert_eq!(found, away(&[("a.ts", 0), ("b.ts", 1), ("c.ts", 2), ("d.ts", 3), ("h.ts", 2), ("i.ts", 2)]));
    }

    #[test]
    fn takes_what_a_module_does_when_it_loads_for_what_each_that_loads_it_uses() {
        let found = using(&[
            ("a.ts", A),
            ("b.ts", "import { f } from \"./a.ts\";\nregister(() => f());\nexport const free = 1;\n"),
            ("c.ts", "import { free } from \"./b.ts\";\nexport const more = free;\n"),
            ("d.ts", "import \"./c.ts\";\ntest(() => 1);\n"),
            ("e.ts", "import { other } from \"./a.ts\";\ntest(() => other);\n"),
        ]);
        assert_eq!(found, away(&[("a.ts", 0), ("b.ts", 1), ("c.ts", 2), ("d.ts", 3)]));
    }

    #[test]
    fn reads_what_code_loads_while_it_runs() {
        let found = using(&[
            ("a.ts", A),
            ("b.ts", "test(async () => (await import(\"$lib/a\")).f());\n"),
            ("c.ts", "test(async () => (await import(`./a.ts`)).f());\n"),
            ("d.ts", "const all = import.meta.glob<{ f: () => number }>(\"./*.ts\", { eager: true });\ntest(() => all);\n"),
            ("e.ts", "const all = import.meta.glob([\"./x/*.ts\", \"/{a,b}.ts\", \"!./b.ts\"]);\ntest(() => all);\n"),
            ("f.ts", "const load = (name: string) => import(`./${name}.ts?url`);\ntest(() => load(\"a\"));\n"),
            ("g.ts", "const a = require(\"$lib/a\");\ntest(() => a.f());\n"),
            ("h.ts", "beforeEach(() => vi.doMock(\"$lib/a\", () => ({})));\n"),
            ("i.ts", "const all = import.meta.glob([\"./x/*.ts\", \"./*.js\", \"$lib/x/*.ts\"]);\ntest(() => all);\n"),
            ("j.vue", "<script setup>\nconst all = import.meta.glob('./*.ts');\n</script>\n"),
            ("k.ts", "import J from \"./j.vue\";\ntest(() => J);\n"),
            ("l.ts", "const named = t(\"$lib/a\");\nconst made = make(`./${named}.ts`);\nconst any = import(`${named}.ts`);\n"),
        ]);
        let users: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(users, ["a.ts", "b.ts", "c.ts", "d.ts", "e.ts", "f.ts", "g.ts", "h.ts", "j.vue", "k.ts"]);
    }

    #[test]
    fn finds_the_file_that_a_path_stands_for_where_git_does_not_list_it() {
        let found = using(&[
            ("a.ts", A),
            ("index.ts", "export { f } from \"./a.ts\";\n"),
            ("test/b.ts", "import { f } from \"..\";\ntest(() => f());\n"),
            ("made/c.ts", "export { f } from \"../a.ts\";\n"),
            ("d.ts", "import { f } from \"./made/c.js\";\ntest(() => f());\n"),
            ("link.ts", "->a.ts"),
            ("e.ts", "import { f } from \"./link.ts\";\ntest(() => f());\n"),
            ("linked", "->made"),
            ("g.ts", "import { f } from \"./linked/c.ts\";\ntest(() => f());\n"),
            ("h.ts", "import { f } from \"./made/node_modules/i.ts\";\ntest(() => f());\n"),
            ("made/node_modules/i.ts", "export { f } from \"../../a.ts\";\n"),
        ]);
        let users = [("a.ts", 0), ("d.ts", 2), ("e.ts", 1), ("g.ts", 2), ("index.ts", 1), ("made/c.ts", 1), ("test/b.ts", 2)];
        assert_eq!(found, away(&users));
    }

    #[test]
    fn takes_a_module_in_another_language_to_use_all_that_it_loads() {
        let found = using(&[
            ("a.ts", A),
            ("b.vue", "<script setup lang=\"ts\">\nimport { other } from './a';\n</script>\n<template>{{ other }}</template>\n"),
            ("c.svelte", "<script>\n  import B from \"./b.vue\";\n</script>\n<B />\n"),
            ("d.ts", "import C from \"./c.svelte\";\ntest(() => C);\n"),
            ("e.ts", "import text from \"./f.txt\";\ntest(() => text);\n"),
            ("f.txt", "see ./a.ts\n"),
        ]);
        assert_eq!(found, away(&[("a.ts", 0), ("b.vue", 1), ("c.svelte", 2), ("d.ts", 3)]));
    }

    #[test]
    fn starts_from_what_a_line_of_an_import_or_an_export_names_and_from_each_statement_on_a_line() {
        let users = |a: &'static str| {
            let found = using(&[
                ("a.ts", a),
                ("b.ts", "export const f = 1;\nexport const g = 2;\n"),
                ("d.ts", "import { f } from \"./a.ts\";\ntest(() => f);\n"),
                ("e.ts", "import { h } from \"./a.ts\";\ntest(() => h);\n"),
                ("g.ts", "import \"./a.ts\";\ntest(() => 1);\n"),
            ]);
            found.into_iter().map(|(name, _)| name).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(users("export { f } from \"./b.ts\";\n|export { g as h } from \"./b.ts\";\n"), "a.ts e.ts");
        assert_eq!(users("|export * as h from \"./b.ts\";\nexport const f = 1;\n"), "a.ts e.ts");
        assert_eq!(users("|export * from \"./b.ts\";\nexport const h = 1;\n"), "a.ts d.ts e.ts g.ts");
        assert_eq!(users("const f = 1;\nconst h = () => f;\nexport {\n|  f,\n};\nexport { h };\n"), "a.ts d.ts");
        assert_eq!(users("|import { f as own } from \"./b.ts\";\nexport const f = () => own;\nexport const h = 1;\n"), "a.ts d.ts");
        assert_eq!(users("|import \"./b.ts\";\nexport const f = 1;\n"), "a.ts d.ts e.ts g.ts");
        assert_eq!(users("|/** The most. */ export const f = 5;\nexport const h = 1;\n"), "a.ts d.ts");
        assert_eq!(users("|  export const f = 5;\nexport const h = 1;\n"), "a.ts d.ts");
        assert_eq!(users("|@sealed\nexport class f {}\nexport const h = 1;\n"), "a.ts d.ts");
        assert_eq!(users("|const f = 5; const h = 1;\nexport { f };\nexport { h };\n"), "a.ts d.ts e.ts");
    }

    #[test]
    fn takes_a_call_at_load_to_change_the_names_of_the_module_that_it_is_made_on_or_given() {
        let users = |rest: &str| {
            let a: &'static str = format!("export const app = make();\nexport const other = 1;\n{rest}\n").leak();
            let found = using(&[
                ("a.ts", a),
                ("d.ts", "import { app } from \"./a.ts\";\ntest(() => app);\n"),
                ("e.ts", "import { other } from \"./a.ts\";\ntest(() => other);\n"),
            ]);
            found.into_iter().map(|(name, _)| name).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(users("const routes = app.get(() => |1);\nexport type Routes = typeof routes;"), "a.ts d.ts");
        assert_eq!(users("const routes = app.use(one).routes.get(() => |1);"), "a.ts d.ts");
        assert_eq!(users("const stop = listen(app, () => |1);"), "a.ts d.ts");
        assert_eq!(users("const run = () => |1;\nconst stop = new Server(app).get(run);"), "a.ts d.ts");
        // It runs later, if at all.
        assert_eq!(users("const later = () => app.get(() => |1);"), "a.ts");
        assert_eq!(users("const made = make(() => |1);"), "a.ts");
    }

    #[test]
    fn leaves_out_a_test_that_mocks_what_leads_to_the_code() {
        let b = ("b.ts", "import { f, other } from \"./a.ts\";\nexport const b = () => f() + other;\nexport const c = () => f();\n");
        let test = |mock: &'static str| {
            let test: &'static str = format!("import {{ b }} from \"./b.ts\";\n{mock}\ntest(() => b());\n").leak();
            using(&[("a.ts", A), b, ("d.ts", test)]).iter().any(|(name, _)| name == "d.ts")
        };
        assert!(test(""));
        assert!(!test("vi.mock(\"./a.ts\");"));
        assert!(!test("vi.mock(import(\"./a\"), () => ({ other: 1 }));"));
        assert!(!test("vi.mock(\"./b.ts\", async (original) => ({ ...(await original()), b: vi.fn() }));"));
        assert!(test("vi.mock(\"./b.ts\", async (original) => ({ ...(await original()), c: vi.fn() }));"));
        assert!(test("vi.mock(\"./a.ts\", { spy: true });"));
        assert!(test("vi.mock(\"./a.ts\", async () => {\n  const own = await make();\n  return own;\n});"));
        assert!(test("vi.mock(\"./b.ts\", () => ({ b: () => all.f() }));\nimport * as all from \"./a.ts\";"));
        assert!(test("vi.mock(\"./a.ts\", () => ({ f: vi.fn() }));\nconst real = await vi.importActual(\"./a\");"));
    }

    #[test]
    fn takes_a_mock_without_a_factory_to_keep_what_is_not_a_function_or_a_class() {
        let a = "export const most = { n: |1 };\nexport const f = () => most.n;\nexport function g() { return most.n; }\n\
                 export class K { n = most.n; }\nexport default () => most.n;\n";
        let test = |a: &'static str, imported: &str, mock: &str| {
            let test: &'static str = format!("import {imported} \"./a.ts\";\n{mock}\ntest(() => 1);\n").leak();
            using(&[("a.ts", a), ("d.ts", test)]).iter().any(|(name, _)| name == "d.ts")
        };
        let (mock, other) = ("vi.mock(\"./a.ts\");", "vi.mock(\"./a.ts\", () => ({}));");
        assert!(test(a, "{ most } from", mock));
        assert!(test(a, "* as all from", mock));
        assert!(!test(a, "{ most } from", other));
        for imported in ["{ f } from", "{ g } from", "{ K } from", "made from"] {
            assert!(!test(a, imported, mock), "{imported}");
        }
        // The module still loads.
        assert!(test("register(() => |1);\n", "", mock));
        assert!(!test("register(() => |1);\n", "", other));
        // What a factory loads as it is, it gives in place of the module.
        let partly = "vi.mock(\"./a.ts\", async () => ({ ...(await vi.importActual(\"./a.ts\")), f: vi.fn() }));";
        assert!(!test("export const f = () => |1;\n", "{ f } from", partly));
    }

    #[test]
    fn knows_default_exports_and_patterns() {
        let found = using(&[
            ("a.ts", "const { x, y: [z = 1] } = |make();\nexport default class K { m() { return z; } }\n"),
            ("b.ts", "import K from \"./a.ts\";\nexport default () => new K();\n"),
            ("c.ts", "export { default as made } from \"./b.ts\";\n"),
            ("d.ts", "import { made } from \"./c.ts\";\ntest(made);\n"),
        ]);
        assert_eq!(found, away(&[("a.ts", 0), ("b.ts", 1), ("c.ts", 2), ("d.ts", 3)]));
    }
}
