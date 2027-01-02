use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::child::{Answer, Limits, Runner, Started};
use crate::errors::{Result, log};
use crate::paths::{find_up, name_in, node, relative, text};
use crate::syntax::declares_for_all;
use crate::text::{group_by, pattern};

const PROGRAM: &str = include_str!("type_process.mjs");

/// An error of a file. One of the config that a check writes stops tsc before it checks any file.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq)]
pub struct TypeError {
    pub file: String,
    pub line: usize,
    pub message: String,
}

pattern! {
    UNDECLARED = r"^error TS(4\d\d\d|9\d\d\d|2742|2527|2883|7056):";
    ERROR = r"(?m)^(.+?)\((\d+),\d+\): (error TS\d+: .*)$";
    STOPPING = r"(?m)^error TS\d+: .*$";
    OUTSIDE = r"(?m)^error TS6059: ";
    REFUSED = r"(?m)^error TS6504: ";
    TYPED = r"\.[cm]?tsx?$";
    DECLARATIONS = r"\.d\.[cm]?ts$";
}

/// Whether tsc takes a file with this name whatever the options are, which it does not for JavaScript.
pub fn is_typed(name: &str) -> bool {
    TYPED.is_match(name)
}

/// The config that a check writes beside the one of the project.
const CONFIG: &str = ".maomao.tsconfig.json";

/// Whether a check wrote the file with this name, and no test.
pub fn is_config(name: &str) -> bool {
    name.rsplit('/').next() == Some(CONFIG)
}

/// The config that a file goes by, and the tsc nearest that.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct Compiler {
    pub base: PathBuf,
    pub tsc: PathBuf,
    /// The declaration files of the config that count in a file without an import.
    pub ambient: Vec<String>,
    /// The `rootDir` of the config, which is its directory when it sets none.
    pub root: PathBuf,
}

/// What a config takes, by names in a copy: its files, and the configs it refers to.
struct Taken {
    files: HashSet<String>,
    references: Vec<String>,
    /// Those of the files that declare something for all of them.
    ambient: Vec<String>,
    /// Its `rootDir`, or its directory when it sets none.
    root: String,
}

/// The same as `tsc --showConfig` prints it, with paths that start at the config.
#[derive(Default, Deserialize)]
struct Shown {
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    references: Vec<Reference>,
    #[serde(default, rename = "compilerOptions")]
    options: Options,
}

#[derive(Deserialize)]
struct Reference {
    path: String,
}

#[derive(Default, Deserialize)]
struct Options {
    #[serde(rename = "rootDir")]
    root: Option<String>,
}

/// Tells which config each file of a copy goes by. It asks only once what a config takes, so it is for
/// copies with the same files.
#[derive(Default)]
pub struct Configs(HashMap<String, Taken>);

impl Configs {
    /// The config that the file with this name in `root` goes by, as in an editor: the tsconfig.json nearest
    /// it when that takes the file, or else the first config which that one refers to, itself or through
    /// others, that does. The nearest one when none does. `process` is a TypeScript that stays, to ask in
    /// place of tsc.
    pub fn compiler_of(&mut self, runner: &Runner, process: Option<&Started>, root: &Path, name: &str) -> Result<Option<Compiler>> {
        let Some(nearest) = nearest_config(&root.join(name)) else { return Ok(None) };
        let nearest = name_in(root, &text(&nearest));
        let mut open = vec![nearest.clone()];
        let mut seen = HashSet::new();
        let mut found = None;
        while let Some(config) = open.pop() {
            if !seen.insert(config.clone()) {
                continue;
            }
            let taken = self.taken(runner, process, root, &config)?;
            if taken.files.contains(name) {
                found = Some(config);
                break;
            }
            open.extend(taken.references.iter().rev().cloned());
        }
        let config = found.unwrap_or(nearest);
        let base = root.join(&config);
        let Some(tsc) = base.parent().and_then(|directory| find_up(directory, "node_modules/.bin/tsc")) else { return Ok(None) };
        let taken = self.taken(runner, process, root, &config)?;
        let ambient = taken.ambient.iter().map(|name| text(&root.join(name))).collect();
        Ok(Some(Compiler { base, tsc, ambient, root: root.join(&taken.root) }))
    }

    fn taken(&mut self, runner: &Runner, process: Option<&Started>, root: &Path, config: &str) -> Result<&Taken> {
        if !self.0.contains_key(config) {
            let path = root.join(config);
            let asked = match process.filter(|_| stays(&path)) {
                Some(process) => process.ask::<Shown>(&json!({ "taken": path }), Limits::default())?,
                None => Answer::Ended,
            };
            let shown = if let Answer::Reply(shown) = asked { shown } else { shown_by_tsc(runner, root, &path)? };
            let directory = path.parent().unwrap_or(root);
            let name = |file: &Path| name_in(root, &text(&directory.join(file)));
            // A reference that is no file is the directory of a tsconfig.json.
            let referred = |Reference { path }: &Reference| {
                let is_file = path.ends_with(".json");
                if is_file { name(Path::new(path)) } else { name(&Path::new(path).join("tsconfig.json")) }
            };
            let files: Vec<String> = shown.files.iter().map(|file| name(Path::new(file))).collect();
            let references = shown.references.iter().map(referred).collect();
            let declares = |name: &&String| fs::read_to_string(root.join(name)).is_ok_and(|text| declares_for_all(name, &text));
            let ambient = files.iter().filter(|name| DECLARATIONS.is_match(name)).filter(declares).cloned().collect();
            let own = name(Path::new(shown.options.root.as_deref().unwrap_or("")));
            self.0.insert(config.to_owned(), Taken { files: files.into_iter().collect(), references, ambient, root: own });
        }
        Ok(&self.0[config])
    }
}

/// What tsc shows of a config. Nothing when it shows none, as for a config that takes no file.
fn shown_by_tsc(runner: &Runner, root: &Path, config: &Path) -> Result<Shown> {
    let Some(tsc) = config.parent().and_then(|directory| find_up(directory, "node_modules/.bin/tsc")) else {
        return Ok(Shown::default());
    };
    let arguments = ["-p", &text(config), "--showConfig"].map(str::to_owned);
    let ran = runner.run(tsc.as_os_str(), &arguments, root, &[], Limits::default())?;
    Ok(serde_json::from_str(&ran.output).unwrap_or_default())
}

/// The tsconfig.json nearest a file.
pub fn nearest_config(file: &Path) -> Option<PathBuf> {
    find_up(file.parent()?, "tsconfig.json")
}

/// Whether the TypeScript of the tsconfig.json nearest a file can stay in a process.
pub fn stays_near(file: &Path) -> bool {
    nearest_config(file).is_some_and(|config| stays(&config))
}

/// A config that checks only some files with the options of the config they go by, and where it
/// belongs: beside that one, which it extends, so `types` and `rootDir` resolve as they do for the
/// project. Of the other files of the project, it takes the declaration files that count without an
/// import, since tsc knows what they declare when it checks the project.
pub fn config_for(compiler: &Compiler, files: &[String]) -> (PathBuf, Value) {
    let options = json!({ "noEmit": true, "emitDeclarationOnly": false, "composite": false, "incremental": false });
    let ambient = compiler.ambient.iter().filter(|name| !files.contains(name));
    let files: Vec<&String> = files.iter().chain(ambient).collect();
    let contents = json!({ "extends": text(&compiler.base), "compilerOptions": options, "include": [], "files": files });
    (compiler.base.with_file_name(CONFIG), contents)
}

/// The major version of the TypeScript of a tsconfig.json.
fn version_of(base: &Path) -> Option<u32> {
    let package = fs::read(find_up(base.parent()?, "node_modules/typescript/package.json")?).ok()?;
    serde_json::from_slice::<Value>(&package).ok()?["version"].as_str()?.split('.').next()?.parse().ok()
}

/// Whether the TypeScript of a tsconfig.json can stay in a process, which it can before version 7.
pub fn stays(base: &Path) -> bool {
    version_of(base).is_some_and(|major| major < 7)
}

/// The arguments for the tsc of `base` to check what `config` names. From version 7 on, it checks with
/// four threads that each keep types of their own. For a few files, one takes two thirds of the memory and
/// little longer.
fn arguments(base: &Path, config: &Path) -> Vec<String> {
    let own: &[&str] = if version_of(base).is_some_and(|major| major >= 7) { &["--checkers", "1"] } else { &[] };
    ["-p", &text(config), "--pretty", "false"].iter().chain(own).map(|word| (*word).to_owned()).collect()
}

/// Start the process in which such a TypeScript stays.
pub fn start_types(runner: &Runner, root: &Path) -> Result<Started> {
    let program = root.join(".git/maomao-types.mjs");
    // Another one can be about to read it.
    if fs::read(&program).is_ok_and(|text| text == PROGRAM.as_bytes()) {
        return runner.start(node()?.as_os_str(), &[text(&program), text(root)], root, &[]);
    }
    fs::write(&program, PROGRAM)?;
    runner.start(node()?.as_os_str(), &[text(&program), text(root)], root, &[])
}

/// The errors that stop tsc before it checks a file. It tells of each once.
#[derive(Default)]
pub struct Stops(HashSet<String>);

impl Stops {
    pub fn tell(&mut self, message: &str) {
        if self.0.insert(message.to_owned()) {
            log(format!("the type check stops before it checks a file, so it finds no type error: {message}"));
        }
    }

    /// Tell of those among the errors that tsc printed.
    pub fn tell_among(&mut self, errors: &[TypeError]) {
        errors.iter().filter(|error| is_config(&error.file)).for_each(|error| self.tell(&error.message));
    }
}

/// Finds the type errors in some files again and again, as `type_errors` does, but in a TypeScript that
/// stays where it can. That checks nothing else, and reads only once what does not change.
pub struct Checker<'a> {
    runner: &'a Runner,
    root: &'a Path,
    process: Option<Started>,
    stops: Stops,
    configs: Configs,
}

impl<'a> Checker<'a> {
    pub fn new(runner: &'a Runner, root: &'a Path) -> Self {
        Self { runner, root, process: None, stops: Stops::default(), configs: Configs::default() }
    }

    /// `changed` are the files that changed since the last time.
    pub fn errors(&mut self, files: &[String], changed: &[String]) -> Result<Vec<TypeError>> {
        // A config can take other files with them.
        if !changed.is_empty() {
            self.configs = Configs::default();
        }
        let mut errors = self.find(files, changed)?;
        self.stops.tell_among(&errors);
        errors.retain(|error| !is_config(&error.file));
        Ok(errors)
    }

    fn find(&mut self, files: &[String], changed: &[String]) -> Result<Vec<TypeError>> {
        let compilers = self.compilers(files)?;
        if compilers.iter().flatten().all(|compiler| stays(&compiler.base))
            && let Some(errors) = self.ask(files, &compilers, changed)?
        {
            return Ok(errors);
        }
        type_errors(self.runner, self.root, files, &mut self.configs)
    }

    /// The config and the tsc of each file. A TypeScript that stays tells what its configs take.
    fn compilers(&mut self, files: &[String]) -> Result<Vec<Option<Compiler>>> {
        let mut found = Vec::new();
        for name in files {
            if self.process.is_none() && stays_near(&self.root.join(name)) {
                self.process = Some(start_types(self.runner, self.root)?);
            }
            found.push(self.configs.compiler_of(self.runner, self.process.as_ref(), self.root, name)?);
        }
        Ok(found)
    }

    fn ask(&mut self, files: &[String], compilers: &[Option<Compiler>], changed: &[String]) -> Result<Option<Vec<TypeError>>> {
        let absolute = |name: &String| text(&self.root.join(name));
        let changed: Vec<String> = changed.iter().map(absolute).collect();
        let mut errors = Vec::new();
        for (compiler, names) in group_by(files.iter().zip(compilers), |(_, compiler)| (*compiler).clone()) {
            let Some(compiler) = compiler else { continue };
            let names: Vec<String> = names.iter().map(|(name, _)| absolute(name)).collect();
            let process = match &mut self.process {
                Some(process) => process,
                none => none.insert(start_types(self.runner, self.root)?),
            };
            let (config, contents) = config_for(&compiler, &names);
            let config = json!({ "file": config, "contents": contents });
            let request = json!({ "base": compiler.base, "config": config, "changed": changed, "errors": names });
            let Answer::Reply(found) = process.ask::<Vec<TypeError>>(&request, Limits::default())? else { return Ok(None) };
            errors.extend(found.into_iter().map(|error| TypeError { file: name_in(self.root, &error.file), ..error }));
        }
        Ok(Some(errors))
    }
}

/// Type-check only `files`, relative to `root`, with the options of the config that each goes by. An
/// error that names no file is one of the config that the check writes.
pub fn type_errors(runner: &Runner, root: &Path, files: &[String], configs: &mut Configs) -> Result<Vec<TypeError>> {
    let compilers = files.iter().map(|name| configs.compiler_of(runner, None, root, name)).collect::<Result<Vec<_>>>()?;
    let mut errors = Vec::new();
    for (compiler, names) in group_by(files.iter().zip(compilers), |(_, compiler)| compiler.clone()) {
        let Some(compiler) = compiler else { continue };
        let names: Vec<String> = names.iter().map(|(name, _)| text(&root.join(name))).collect();
        let (config, mut contents) = config_for(&compiler, &names);
        let run = |contents: &Value| {
            fs::write(&config, contents.to_string())?;
            runner.run(compiler.tsc.as_os_str(), &arguments(&compiler.base, &config), root, &[], Limits::default())
        };
        let mut ran = run(&contents)?;
        // tsc checks nothing when one of the files is JavaScript that the options do not allow, or is outside
        // the `rootDir` of the project, as a test can be.
        let (is_refused, is_outside) = (REFUSED.is_match(&ran.output), OUTSIDE.is_match(&ran.output));
        if is_refused {
            let files = contents["files"].as_array().into_iter().flatten();
            contents["files"] = files.filter(|name| name.as_str().is_some_and(is_typed)).cloned().collect();
        }
        if is_outside {
            contents["compilerOptions"]["rootDir"] = json!(root);
        }
        if is_refused || is_outside {
            ran = run(&contents)?;
        }
        errors.extend(printed(&ran.output, root, &config));
    }
    Ok(errors)
}

/// The errors that tsc printed. One that names no file is one of the config that the check wrote.
fn printed(output: &str, root: &Path, config: &Path) -> Vec<TypeError> {
    let of_files = ERROR.captures_iter(output).map(|found| TypeError {
        file: name_in(root, &text(&root.join(&found[1]))),
        line: found[2].parse().unwrap_or(0),
        message: found[3].to_owned(),
    });
    let stopping = STOPPING.find_iter(output).map(|found| found.as_str().to_owned());
    of_files.chain(stopping.map(|message| TypeError { file: name_in(root, &text(config)), line: 0, message })).collect()
}

/// Whether each text of a file has an error that the file does not have as it is: true, false, or None
/// where other files can get one. Each is a file of its own beside the one it stands for, so that one
/// run of tsc checks them all.
pub fn errors_of_each(
    runner: &Runner,
    root: &Path,
    compiler: &Compiler,
    file: &str,
    original: &str,
    texts: &[&str],
    stops: &mut Stops,
) -> Result<Vec<Option<bool>>> {
    let path = Path::new(file);
    let (Some(stem), Some(end), Some(directory)) = (path.file_stem(), path.extension(), path.parent()) else {
        return Ok(vec![None; texts.len()]);
    };
    let (stem, end) = (stem.to_string_lossy(), end.to_string_lossy());
    let name = |index: usize| format!("{stem}.maomao-{index}");
    let named = |index: usize| root.join(directory).join(format!("{}.{end}", name(index)));
    // The first one shows what is wrong without a change.
    let all: Vec<&str> = [original].into_iter().chain(texts.iter().copied()).collect();
    let out = root.join(".git/maomao-declarations");
    let _ = fs::remove_dir_all(&out);
    let files: Vec<PathBuf> = (0..all.len()).map(named).collect();
    // They stand for the file, also where it is one that counts without an import.
    let ambient = compiler.ambient.iter().filter(|name| Path::new(name) != root.join(file)).cloned().collect();
    let compiler = &Compiler { ambient, ..compiler.clone() };
    let (config, mut contents) = config_for(compiler, &files.iter().map(|file| text(file)).collect::<Vec<_>>());
    let options = contents["compilerOptions"].as_object_mut().expect("the options are an object");
    let more =
        json!({ "noEmit": false, "declaration": true, "emitDeclarationOnly": true, "declarationMap": false, "noEmitOnError": false });
    options.extend(more.as_object().expect("it is an object").clone());
    // The `outDir` and the `rootDir` stay those of the project, since an import can name a file by where the
    // project writes it. tsc writes nothing without a `rootDir`, and checks nothing for a file outside it.
    let source = if root.join(file).starts_with(&compiler.root) { compiler.root.as_path() } else { root };
    options.insert("declarationDir".to_owned(), json!(out));
    options.insert("rootDir".to_owned(), json!(source));
    let run = || {
        for (file, text) in files.iter().zip(&all) {
            fs::write(file, text)?;
        }
        fs::write(&config, contents.to_string())?;
        runner.run(compiler.tsc.as_os_str(), &arguments(&compiler.base, &config), root, &[], Limits::default())
    };
    let ran = run();
    files.iter().for_each(|file| drop(fs::remove_file(file)));
    let ran = ran?;
    stops.tell_among(&printed(&ran.output, root, &config));

    let own = |text: &str, index: usize| text.replace(&name(index), &stem);
    let indices: HashMap<PathBuf, usize> = files.iter().cloned().enumerate().map(|(index, file)| (file, index)).collect();
    let mut errors: Vec<HashSet<(String, String)>> = vec![HashSet::new(); all.len()];
    for found in ERROR.captures_iter(&ran.output) {
        if let Some(index) = indices.get(&root.join(&found[1])) {
            errors[*index].insert((found[2].to_owned(), own(&found[3], *index)));
        }
    }
    let ending = match &*end {
        "mts" => "d.mts",
        "cts" => "d.cts",
        _ => "d.ts",
    };
    let emitted = out.join(relative(source, &root.join(directory)));
    let declared = |index: usize| fs::read_to_string(emitted.join(format!("{}.{ending}", name(index)))).ok().map(|text| own(&text, index));
    // tsc checks nothing else once a file does not parse.
    let is_syntax = |errors: &HashSet<(String, String)>| errors.iter().any(|(_, message)| message.starts_with("error TS1"));
    if errors[1..].iter().any(is_syntax) && !is_syntax(&errors[0]) {
        let rest: Vec<&str> = texts.iter().zip(&errors[1..]).filter(|(_, errors)| !is_syntax(errors)).map(|(text, _)| *text).collect();
        let mut others = errors_of_each(runner, root, compiler, file, original, &rest, stops)?.into_iter();
        return Ok(errors[1..].iter().map(|errors| if is_syntax(errors) { Some(true) } else { others.next().flatten() }).collect());
    }
    let before = declared(0);
    let result = (1..all.len()).map(|index| {
        let mut new = errors[index].difference(&errors[0]).peekable();
        if new.peek().is_none() {
            // Nobody else can tell it from the original.
            return (before.is_some() && declared(index) == before).then_some(false);
        }
        // What cannot be declared is an error only here, and a change can move the lines after it.
        let count = |errors: &HashSet<(String, String)>, message: &str| errors.iter().filter(|(_, other)| other == message).count();
        let is_more = |message: &str| count(&errors[index], message) > count(&errors[0], message);
        new.any(|(_, message)| !UNDECLARED.is_match(message) && is_more(message)).then_some(true)
    });
    let result = result.collect();
    let _ = fs::remove_dir_all(&out);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    const CONFIG: &str = r#"{"compilerOptions":{"strict":true,"module":"nodenext","allowImportingTsExtensions":true,"noEmit":true,"types":[],"lib":["es2022"],"skipLibCheck":true,"declaration":true}}"#;

    /// A test file that uses what the others declare.
    const TEST: &str = r#"import { made } from "./made.ts";
import { area, type Shape } from "./shape.ts";
const shape: Shape = { side: 1 };
export const sum: number = area(shape) + made;
const wrong: { inner: { deep: string } } = { inner: { deep: 1 } };
export const last: string = wrong.inner.deep.length;
"#;
    const SHAPE: &str = "export type Shape = { side: number };\nexport const area = (shape: Shape): number => shape.side;\n";

    #[test]
    fn finds_the_errors_that_tsc_prints() {
        let home = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(home.path()).unwrap();
        let installed = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("node_modules/typescript6")).unwrap();
        for directory in [".git", "node_modules/.bin", "src", "other"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        symlink(&installed, root.join("node_modules/typescript")).unwrap();
        symlink(installed.join("bin/tsc"), root.join("node_modules/.bin/tsc")).unwrap();
        // Each is a change to the files before it, None for one that is gone.
        let states: [&[(&str, Option<&str>)]; 10] = [
            &[
                ("package.json", Some("{\"type\":\"module\"}")),
                ("tsconfig.json", Some(CONFIG)),
                // A `rootDir` that no file is in.
                ("other/tsconfig.json", Some(&*CONFIG.replacen("{\"strict\"", "{\"rootDir\":\"lib\",\"strict\"", 1).leak())),
                ("src/a.test.ts", Some(TEST)),
                ("src/shape.ts", Some(SHAPE)),
                ("other/b.test.ts", Some("import { area } from \"../src/shape.ts\";\nexport const text: string = area({ side: 1 });\n")),
                // JavaScript, which the options do not allow.
                ("other/c.test.js", Some("export const one = 1;\n")),
            ],
            &[("src/made.ts", Some("export const made = 1;\n"))],
            &[("src/shape.ts", Some(&*SHAPE.replace("side", "length").leak()))],
            // An error in a file that only another one imports, and then one that hides all others.
            &[("src/made.ts", Some("export const made: number = \"1\";\n"))],
            &[("src/made.ts", Some("export const made = (1;\n"))],
            &[("src/made.ts", None), ("src/shape.ts", None)],
            &[
                ("src/shape.ts", Some(SHAPE)),
                ("src/a.test.ts", Some("import { area } from \"./shape.ts\";\nexport const one = area({ side: 1 });\n")),
            ],
            // Only what it declares is wrong.
            &[(
                "src/a.test.ts",
                Some("class Own { private one = 1; }\nexport const made = () => class extends Own { private two = 2; };\n"),
            )],
            &[("src/a.test.ts", Some("// @ts-expect-error\nexport const fine = 1;\n"))],
            // A name that a declaration file of the config declares for every file, and one of a module, which
            // is the only one that is wrong in the first file.
            &[
                ("src/env.d.ts", Some("declare const made: number;\n")),
                ("src/other.d.ts", Some("export declare const other: number;\n")),
                ("src/a.test.ts", Some("export const twice: number = made * 2;\nexport const more: number = other;\n")),
            ],
        ];
        let runner = Runner::new().unwrap();
        let mut checker = Checker::new(&runner, &root);
        let files = ["src/a.test.ts", "other/b.test.ts", "other/c.test.js"].map(str::to_owned);
        let mut counts = Vec::new();
        for (index, state) in states.iter().enumerate() {
            for (name, contents) in *state {
                contents.map_or_else(|| fs::remove_file(root.join(name)), |contents| fs::write(root.join(name), contents)).unwrap();
            }
            let changed: Vec<String> = state.iter().map(|(name, _)| (*name).to_owned()).collect();
            let found = checker.errors(&files, &changed).unwrap();
            let mut printed = type_errors(&runner, &root, &files, &mut Configs::default()).unwrap();
            printed.retain(|error| files.contains(&error.file));
            assert_eq!(found, printed, "state {index}");
            counts.push(found.len());
        }
        assert!(checker.process.is_some());
        assert_eq!(counts, [4, 3, 5, 5, 2, 5, 1, 3, 2, 2]);
    }

    #[test]
    fn finds_what_each_text_makes_wrong_outside_the_root_of_the_project() {
        let home = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(home.path()).unwrap();
        let installed = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("node_modules/typescript")).unwrap();
        for directory in [".git", "node_modules/.bin", "tools"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        symlink(&installed, root.join("node_modules/typescript")).unwrap();
        symlink(installed.join("bin/tsc"), root.join("node_modules/.bin/tsc")).unwrap();
        let original = "export const twice = (n: number): number => n + n;\n";
        let files = [
            ("package.json", "{\"type\":\"module\"}"),
            ("tsconfig.json", &*CONFIG.replacen("{\"strict\"", "{\"rootDir\":\"lib\",\"strict\"", 1)),
            ("tools/twice.ts", original),
        ];
        for (name, contents) in files {
            fs::write(root.join(name), contents).unwrap();
        }
        let runner = Runner::new().unwrap();
        let compiler = Configs::default().compiler_of(&runner, None, &root, "tools/twice.ts").unwrap().unwrap();
        let texts = [original.replace("n + n", "n + \"\""), original.replace("n + n", "n * 2")];
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let found = errors_of_each(&runner, &root, &compiler, "tools/twice.ts", original, &texts, &mut Stops::default()).unwrap();
        assert_eq!(found, [Some(true), Some(false)]);
    }
}
