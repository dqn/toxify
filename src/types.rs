use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::json;

use crate::child::{Answer, Limits, Runner, Started};
use crate::copy::Copy;
use crate::errors::{Error, Result};
use crate::paths::text as path_text;
use crate::syntax::imports;
use crate::text::group_by;
use crate::typecheck::{
    Compiler, Configs, Stops, TypeError, config_for, errors_of_each, is_typed, nearest_config, start_types, stays, stays_near, type_errors,
};

type Errors = Vec<TypeError>;

/// By how many seconds another one has to have it end sooner.
const WORTH_ANOTHER: f64 = 0.3;

/// What the TypeScript that stays says of a file with a text.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Found {
    is_worse: bool,
    /// The errors that stop tsc before it checks a file, as the files are.
    stopping: Vec<String>,
    /// How many such processes there is memory for.
    fits: usize,
}

/// The same for several texts, or None where it has to check one by itself.
#[derive(Deserialize)]
struct FoundOfEach {
    each: Vec<Option<bool>>,
    fits: usize,
}

#[derive(Default)]
struct State {
    has_ended: bool,
    stops: Stops,
    configs: Configs,
    /// The errors of each file as it is, as tsc finds them.
    known: HashMap<String, Arc<HashSet<TypeError>>>,
    importers: HashMap<String, Vec<String>>,
    own: Option<Arc<Copy>>,
}

/// How long the TypeScript that stays took until now.
#[derive(Clone, Copy, Default)]
struct Pace {
    /// To get ready.
    start: Duration,
    checks: u32,
    checking: Duration,
    /// How many such processes there is memory for, as far as is known.
    fits: usize,
}

/// Tells which changes to a file add a type error, apart from the runs of the tests: one after another
/// in a TypeScript that stays, or, from version 7 on, with tsc in a copy of its own.
pub struct Types {
    runner: Arc<Runner>,
    copy: Arc<Copy>,
    /// The changed files as they are in the copy, whatever a run of the tests writes there.
    texts: IndexMap<String, String>,
    process: OnceLock<Started>,
    is_closing: AtomicBool,
    pace: Mutex<Pace>,
    /// Held while something is checked.
    state: Mutex<State>,
}

impl Types {
    pub fn new(runner: Arc<Runner>, copy: Arc<Copy>, changed: &[String]) -> Result<Self> {
        let texts = copy.files_among(changed)?.into_iter().map(|name| Ok((name.clone(), copy.read(&name)?)));
        let texts = texts.collect::<Result<_>>()?;
        Ok(Self::with(runner, copy, texts))
    }

    fn with(runner: Arc<Runner>, copy: Arc<Copy>, texts: IndexMap<String, String>) -> Self {
        let (process, is_closing) = (OnceLock::new(), AtomicBool::new(false));
        Self { runner, copy, texts, process, is_closing, pace: Mutex::default(), state: Mutex::default() }
    }

    /// The same with a TypeScript of its own.
    pub fn another(&self) -> Self {
        Self::with(Arc::clone(&self.runner), Arc::clone(&self.copy), self.texts.clone())
    }

    /// How many more others to start beside the `known` ones, and `most` in all, for so many checks to end sooner.
    pub fn others_for(&self, checks: usize, known: usize, most: usize) -> usize {
        others_for(checks, *self.pace.lock().unwrap(), known, most)
    }

    /// Get ready for changes to the first of the files, which can take longer than each of them.
    pub fn prepare(self: &Arc<Self>, files: Vec<String>) {
        let own = Arc::clone(self);
        thread::spawn(move || {
            let mut state = own.state.lock().unwrap();
            if !own.is_closing.load(Ordering::SeqCst) {
                let _ = own.get_ready(&mut state, &files);
            }
        });
    }

    /// The first file for a TypeScript that stays, or else the first one that has a tsc.
    fn get_ready(&self, state: &mut State, files: &[String]) -> Result<()> {
        let mut checked = None;
        for file in files.iter().filter(|file| is_typed(file)) {
            let Some(compiler) = self.compiler_of(state, file)? else { continue };
            if stays(&compiler.base) {
                let since = Instant::now();
                self.ask(state, file, None)?;
                self.pace.lock().unwrap().start = since.elapsed();
                return Ok(());
            }
            checked.get_or_insert(file);
        }
        checked.map_or(Ok(()), |file| self.as_it_is(state, file).map(drop))
    }

    /// Whether the file with this text has a type error, itself or in a changed file that imports it,
    /// that it does not have as it is.
    pub fn worsens(&self, file: &str, text: &str) -> Result<bool> {
        // It does not wait for what is checked now.
        if !is_typed(file) || nearest_config(&self.copy.dir.join(file)).is_none() {
            return Ok(false);
        }
        let mut state = self.state.lock().unwrap();
        if self.compiler_of(&mut state, file)?.is_none() {
            return Ok(false);
        }
        let since = Instant::now();
        if let Some(is_worse) = self.ask(&mut state, file, Some(text))? {
            let mut pace = self.pace.lock().unwrap();
            pace.checks += 1;
            pace.checking += since.elapsed();
            return Ok(is_worse);
        }
        if self.is_closing.load(Ordering::SeqCst) {
            return Err(Error::exit("the type check is over"));
        }
        let errors = self.run(&mut state, file, text)?;
        if errors.is_empty() {
            return Ok(false);
        }
        let known = self.as_it_is(&mut state, file)?;
        let before = lines_before(&self.texts[file], text);
        let is_known = |error: &TypeError| {
            let mut lines = if error.file == file { before(error.line) } else { error.line..=error.line };
            lines.any(|line| known.contains(&TypeError { line, ..error.clone() }))
        };
        Ok(errors.iter().any(|error| !is_known(error)))
    }

    /// Whether a TypeScript that stays checks the file, which takes little for each text.
    pub fn stays_for(&self, file: &str) -> bool {
        is_typed(file) && stays_near(&self.copy.dir.join(file))
    }

    /// The same for several texts of the file at once, or None for each that has to be checked by itself.
    pub fn worse_among(&self, file: &str, texts: &[&str]) -> Result<Vec<Option<bool>>> {
        let (unknown, none) = (|| Ok(vec![None; texts.len()]), || Ok(vec![Some(false); texts.len()]));
        if !is_typed(file) {
            return none();
        }
        if texts.len() < 2 {
            return unknown();
        }
        let mut state = self.state.lock().unwrap();
        if self.is_closing.load(Ordering::SeqCst) {
            return unknown();
        }
        let Some(compiler) = self.compiler_of(&mut state, file)? else { return none() };
        if stays(&compiler.base) {
            let since = Instant::now();
            let found = self.ask_of_each(&mut state, &compiler, file, texts)?;
            let mut pace = self.pace.lock().unwrap();
            pace.checks += found.iter().flatten().count() as u32;
            pace.checking += since.elapsed();
            return Ok(found);
        }
        let copy = self.own_copy(&mut state)?;
        // The same config in the copy that is checked.
        let Some(compiler) = state.configs.compiler_of(&self.runner, None, &copy.dir, file)? else { return none() };
        errors_of_each(&self.runner, &copy.dir, &compiler, file, &self.texts[file], texts, &mut state.stops)
    }

    fn own_copy(&self, state: &mut State) -> Result<Arc<Copy>> {
        Ok(match &state.own {
            Some(own) => Arc::clone(own),
            None => Arc::clone(state.own.insert(self.copy.another_to_check()?)),
        })
    }

    pub fn close(&self) {
        self.is_closing.store(true, Ordering::SeqCst);
        // What is checked now ends with it.
        self.process.get().inspect(|process| process.stop());
        let state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.process.get().inspect(|process| process.stop());
        state.own.as_ref().inspect(|copy| copy.remove());
    }

    fn as_it_is(&self, state: &mut State, file: &str) -> Result<Arc<HashSet<TypeError>>> {
        if let Some(known) = state.known.get(file) {
            return Ok(Arc::clone(known));
        }
        let known = Arc::new(self.run(state, file, &self.texts[file])?.into_iter().collect());
        state.known.insert(file.to_owned(), Arc::clone(&known));
        Ok(known)
    }

    /// The config that a file goes by, and its tsc. A TypeScript that stays tells what its configs take.
    fn compiler_of(&self, state: &mut State, file: &str) -> Result<Option<Compiler>> {
        let is_asked = !state.has_ended && stays_near(&self.copy.dir.join(file));
        let process = if is_asked { Some(self.process()?) } else { None };
        state.configs.compiler_of(&self.runner, process, &self.copy.dir, file)
    }

    /// The process in which a TypeScript stays. It takes the changed files for what they are in the copy now.
    fn process(&self) -> Result<&Started> {
        if let Some(process) = self.process.get() {
            return Ok(process);
        }
        let started = start_types(&self.runner, &self.copy.dir)?;
        let texts: IndexMap<String, &str> = self.texts.iter().map(|(name, text)| (self.absolute(name), text.as_str())).collect();
        started.send(&json!({ "texts": texts }));
        Ok(self.process.get_or_init(|| started))
    }

    fn absolute(&self, name: &str) -> String {
        path_text(&self.copy.dir.join(name))
    }

    /// The config of the file, when its TypeScript can stay.
    fn staying(&self, state: &mut State, file: &str) -> Result<Option<Compiler>> {
        Ok(self.compiler_of(state, file)?.filter(|compiler| stays(&compiler.base)))
    }

    /// What the TypeScript that stays says of the file with this text, or false after it got ready for
    /// one. None when it has to run tsc.
    fn ask(&self, state: &mut State, file: &str, text: Option<&str>) -> Result<Option<bool>> {
        if state.has_ended {
            return Ok(None);
        }
        let files = self.with_importers(state, file);
        let compilers = files.iter().map(|name| self.staying(state, name)).collect::<Result<Option<Vec<Compiler>>>>()?;
        let Some(compilers) = compilers else { return Ok(None) };
        let process = self.process()?;
        for (compiler, names) in group_by(files.iter().zip(compilers), |(_, compiler)| compiler.clone()) {
            let names: Vec<String> = names.iter().map(|(name, _)| self.absolute(name)).collect();
            let (config, contents) = config_for(&compiler, &names);
            let config = json!({ "file": config, "contents": contents });
            let request = json!({ "base": compiler.base, "config": config, "file": self.absolute(file), "text": text });
            match process.ask::<Found>(&request, Limits::default())? {
                Answer::Reply(found) => {
                    self.pace.lock().unwrap().fits = found.fits;
                    found.stopping.iter().for_each(|message| state.stops.tell(message));
                    if found.is_worse {
                        return Ok(Some(true));
                    }
                }
                _ => {
                    state.has_ended = true;
                    return Ok(None);
                }
            }
        }
        Ok(Some(false))
    }

    /// What the TypeScript that stays says of the file with each of the texts, where it can tell for several at once.
    fn ask_of_each(&self, state: &mut State, compiler: &Compiler, file: &str, texts: &[&str]) -> Result<Vec<Option<bool>>> {
        let files = self.with_importers(state, file);
        let same = files.iter().map(|name| Ok(self.staying(state, name)?.as_ref() == Some(compiler))).collect::<Result<Vec<_>>>()?;
        if state.has_ended || !same.iter().all(|is_same| *is_same) {
            return Ok(vec![None; texts.len()]);
        }
        let names: Vec<String> = files.iter().map(|name| self.absolute(name)).collect();
        let (config, contents) = config_for(compiler, &names);
        let config = json!({ "file": config, "contents": contents });
        let request =
            json!({ "base": compiler.base, "config": config, "file": self.absolute(file), "importers": names[1..], "all": texts });
        if let Answer::Reply(FoundOfEach { each, fits }) = self.process()?.ask(&request, Limits::default())? {
            self.pace.lock().unwrap().fits = fits;
            return Ok(each);
        }
        state.has_ended = true;
        Ok(vec![None; texts.len()])
    }

    fn run(&self, state: &mut State, file: &str, text: &str) -> Result<Errors> {
        let copy = self.own_copy(state)?;
        copy.write(file, text, false)?;
        let files = self.with_importers(state, file);
        let errors = type_errors(&self.runner, &copy.dir, &files, &mut state.configs);
        copy.write(file, &self.texts[file], false)?;
        let errors = errors?;
        state.stops.tell_among(&errors);
        Ok(errors)
    }

    fn with_importers(&self, state: &mut State, file: &str) -> Vec<String> {
        let found = state.importers.entry(file.to_owned()).or_insert_with(|| {
            let others = self.texts.iter().filter(|(name, text)| *name != file && is_typed(name) && imports(name, text, file));
            [file.to_owned()].into_iter().chain(others.map(|(name, _)| name.clone())).collect()
        });
        found.clone()
    }
}

/// How many others to start for so many checks. Each takes as long to get ready as the first did, and as much memory.
fn others_for(checks: usize, pace: Pace, known: usize, most: usize) -> usize {
    let most = most.min(pace.fits.saturating_sub(1));
    let rest = pace.checking.as_secs_f64() / f64::from(pace.checks.max(1)) * checks as f64;
    let start = pace.start.as_secs_f64();
    // Those that are there go on while the new ones get ready.
    let takes = |new: usize| (rest + start * new as f64) / (known + new + 1) as f64;
    let is_worth = |new: usize, best: usize| takes(new) > start && takes(new) + WORTH_ANOTHER < takes(best);
    (1..=most.saturating_sub(known)).fold(0, |best, new| if is_worth(new, best) { new } else { best })
}

/// Tells which lines of a text a line of a changed one can be, since a change that joins or drops lines
/// moves the errors below it: the same line above where the two differ, as far up or down as the rest moved
/// below that, and each of the lines between.
fn lines_before(old: &str, new: &str) -> impl Fn(usize) -> RangeInclusive<usize> {
    let (old, new): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
    let above = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let below = old[above..].iter().rev().zip(new[above..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (old, new) = (old.len(), new.len());
    move |line| {
        if line <= above {
            line..=line
        } else if line > new - below {
            line + old - new..=line + old - new
        } else {
            above + 1..=old - below
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;

    use super::*;
    use crate::copy::Listing;
    use crate::directories::new_directory;
    use crate::git::Git;
    use crate::task::at_once;

    const A: &str = r#"import { size } from "./b.ts";
declare global {
  var maomao: number;
}
export class Box {
  private readonly mark = 1;
  same = (other: Box) => other.mark === this.mark;
}
export const wrong: string = 1;
export const known: number = size(new Box());
export type Shape = { kind: "square"; side: number } | { kind: "circle"; radius: number };
export const shape: Shape = { kind: "square", side: process.pid };
export const free = 1;
"#;
    const B: &str = "import type { Box } from \"./a.ts\";\nexport const size = (box: Box) => (box ? 1 : 0);\nexport const other = (box: Box) => box.same(box);\n";
    const C: &str = "import { free, shape } from \"./a.ts\";\nexport const area = shape.kind === \"square\" ? shape.side : 0;\nexport const one: number = free;\n";
    const D: &str = "import { one } from \"./c.ts\";\nexport const two: number = one + 1;\n";
    const CONFIG: &str = r#"{"compilerOptions":{"strict":true,"module":"nodenext","allowImportingTsExtensions":true,"noEmit":true,"types":["node"],"skipLibCheck":true}}"#;

    /// Each with whether it makes the types wrong.
    const CHANGES: [(&str, &str, bool); 16] = [
        ("export const free = 1;", "export const free = 2;", false),
        ("export const free = 1;", "export const free = \"1\";", true),
        ("  private readonly mark = 1;\n", "\n", true),
        ("new Box()", "1", true),
        // Only the file that did not change is wrong then.
        ("  same = (other: Box) => other.mark === this.mark;\n", "  as = (other: Box) => other.mark === this.mark;\n", true),
        ("other.mark === this.mark", "other.mark !== this.mark", false),
        ("export const wrong: string = 1;", "export const wrong: string = 2;", false),
        ("export const wrong: string = 1;", "\n", false),
        ("process.pid", "globalThis.maomao", false),
        ("process.pid", "\"4\"", true),
        ("side: number", "length: number", true),
        ("export const free = 1;", "export const free = (1;", true),
        ("export const free = 1;", "export const free = 3;", false),
        // What is wrong from the start moves up by a line, down by one, and up by two below one more error
        // that says the same.
        ("export class Box {\n  private", "export class Box {  private", false),
        ("export class Box {\n", "export class Box {\n\n", false),
        ("declare global {\n  var maomao: number;\n}", "export const more: string = 2;", true),
    ];

    /// Files that import each other, without and with a type that is told by where it is declared.
    const E: &str = "import { twice } from \"./f.ts\";\nexport type Pair = { left: number };\nexport const sum = (pair: Pair): number => twice(pair) + 1;\n";
    const F: &str = "import type { Pair } from \"./e.ts\";\nexport const twice = (pair: Pair): number => pair.left * 2;\n";
    const G: &str = "import { has } from \"./h.ts\";\nexport class Door {\n  private isOpen = false;\n  look(): boolean {\n    return has(this) && this.isOpen;\n  }\n}\n";
    const H: &str = "import type { Door } from \"./g.ts\";\nexport const has = (door: Door): boolean => Boolean(door);\n";

    /// Changes to a file with this text, each with whether it makes the types wrong, and what is known of that after all
    /// were checked at once.
    type Changes<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str, bool, Option<bool>)]);
    const AT_ONCE: [Changes; 3] = [
        (
            "src/c.ts",
            C,
            &[
                ("\"square\"", "\"circle\"", true, Some(true)),
                ("shape.side : 0", "shape.side : 1", false, Some(false)),
                ("number = free", "string = free", true, Some(true)),
                // What others see of the file is for a check of its own.
                ("shape.side : 0", "shape.side : \"\"", false, None),
                ("= free", "= (free", true, Some(true)),
                ("\"./a.ts\";\n", "\"./a.ts\";\n\n", false, Some(false)),
            ],
        ),
        (
            "src/e.ts",
            E,
            &[
                ("+ 1", "+ 2", false, Some(false)),
                ("twice(pair) + 1", "\"\"", true, Some(true)),
                ("left: number", "right: number", true, None),
                ("): number", "): string", true, None),
            ],
        ),
        ("src/g.ts", G, &[("&&", "||", false, None), ("this.isOpen", "1", true, None)]),
    ];

    /// `own` is the directory that has the TypeScript, and `tsc` the script that stands for its tsc. Returns
    /// what that wrote to its log.
    fn check(typescript: &str, tsc: impl Fn(&Path, &Path) -> String) -> String {
        let home = tempfile::tempdir().unwrap();
        let (root, log) = (home.path().join("repo"), home.path().join("tsc-runs"));
        let installed = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("node_modules")).unwrap();
        let real = fs::canonicalize(installed.join(typescript)).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("node_modules/.bin")).unwrap();
        symlink(installed.join("@types"), root.join("node_modules/@types")).unwrap();
        symlink(&real, root.join("node_modules/typescript")).unwrap();
        let bin = root.join("node_modules/.bin/tsc");
        fs::write(&bin, tsc(&real, &log)).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let files = [
            (".gitignore", "node_modules\n"),
            ("package.json", "{\"type\":\"module\"}\n"),
            ("tsconfig.json", CONFIG),
            ("src/a.ts", A),
            ("src/b.ts", B),
            ("src/c.ts", C),
            ("src/d.ts", D),
            ("src/e.ts", E),
            ("src/f.ts", F),
            ("src/g.ts", G),
            ("src/h.ts", H),
        ];
        for (name, text) in files {
            fs::write(root.join(name), text).unwrap();
        }
        let git = Git::new(fs::canonicalize(&root).unwrap());
        git.run(&["init", "-q", "-b", "main"]).unwrap();
        git.run(&["add", "-A"]).unwrap();
        git.run(&["-c", "user.name=test", "-c", "user.email=test@example.com", "commit", "-q", "-m", "x"]).unwrap();

        let copy = Copy::create(new_directory(Path::new(""), None).unwrap(), Listing::start(&git, false), None, Path::new("")).unwrap();
        let types = Types::new(
            Arc::new(Runner::new().unwrap()),
            Arc::clone(&copy),
            &["a", "c", "d", "e", "f", "g", "h"].map(|name| format!("src/{name}.ts")),
        )
        .unwrap();
        // What the copy has on the disk does not matter, as a test can run there at the same time.
        copy.write("src/a.ts", "export {};\n", false).unwrap();
        let found = at_once(&CHANGES, |(from, to, _)| types.worsens("src/a.ts", &A.replacen(from, to, 1)));
        if typescript == "typescript6" {
            let other = types.another();
            let by_other = at_once(&CHANGES, |(from, to, _)| other.worsens("src/a.ts", &A.replacen(from, to, 1)));
            other.close();
            assert_eq!(by_other.unwrap(), CHANGES.map(|(_, _, is_worse)| is_worse));
            for (file, text, changes) in AT_ONCE {
                let texts: Vec<String> = changes.iter().map(|(from, to, ..)| text.replacen(from, to, 1)).collect();
                let found = types.worse_among(file, &texts.iter().map(String::as_str).collect::<Vec<_>>()).unwrap();
                assert_eq!(found, changes.iter().map(|(.., found)| *found).collect::<Vec<_>>(), "{file}");
                let found: Vec<bool> = texts.iter().map(|text| types.worsens(file, text).unwrap()).collect();
                assert_eq!(found, changes.iter().map(|(_, _, is_worse, _)| *is_worse).collect::<Vec<_>>(), "{file}");
            }
        }
        let texts = CHANGES.map(|(from, to, _)| A.replacen(from, to, 1));
        let at_once = types.worse_among("src/a.ts", &texts.iter().map(String::as_str).collect::<Vec<_>>()).unwrap();
        let left = fs::read_dir(copy.dir.join("src")).unwrap().count();
        types.close();
        copy.remove();
        assert_eq!(left, 8);
        for ((from, to, is_worse), found) in CHANGES.iter().zip(&at_once) {
            assert!(found.is_none_or(|found| found == *is_worse), "{from} {to}");
        }
        if typescript == "typescript" {
            // Whether other files get worse is left to a check of its own, where what they see changes, and so
            // is a change that moves what is wrong from the start.
            assert_eq!(at_once.iter().filter(|found| found.is_none()).count(), 6, "{at_once:?}");
        }
        assert_eq!(found.unwrap(), CHANGES.map(|(_, _, is_worse)| is_worse));
        fs::read_to_string(log).unwrap_or_default()
    }

    fn noting(real: &Path, log: &Path) -> String {
        format!("#!/bin/sh\necho \"$@\" >> '{}'\nexec node '{}/bin/tsc' \"$@\"\n", log.display(), real.display())
    }

    #[test]
    fn starts_others_only_for_what_takes_far_longer_than_to_get_ready() {
        let pace = |start: f64, checks: u32, checking: f64| Pace {
            start: Duration::from_secs_f64(start),
            checks,
            checking: Duration::from_secs_f64(checking),
            fits: 8,
        };
        // Nothing is known yet of how long one takes.
        assert_eq!(others_for(1000, pace(1.0, 0, 0.0), 0, 5), 0);
        assert_eq!(others_for(0, pace(1.0, 100, 10.0), 0, 5), 0);
        assert_eq!(others_for(20, pace(2.0, 100, 10.0), 0, 5), 0);
        assert_eq!(others_for(40, pace(1.0, 100, 10.0), 0, 5), 4);
        assert_eq!(others_for(1000, pace(1.0, 100, 10.0), 0, 5), 5);
        assert_eq!(others_for(1000, pace(1.0, 100, 10.0), 2, 5), 3);
        assert_eq!(others_for(1000, pace(1.0, 100, 10.0), 2, 2), 0);
        assert_eq!(others_for(1000, Pace { fits: 3, ..pace(1.0, 100, 10.0) }, 0, 5), 2);
    }

    #[test]
    fn finds_what_a_change_makes_wrong_in_a_typescript_that_stays() {
        assert_eq!(check("typescript6", noting), "");
    }

    #[test]
    fn finds_what_a_change_makes_wrong_with_a_tsc_for_each() {
        let runs = check("typescript", noting);
        let (shown, checked): (Vec<&str>, Vec<&str>) = runs.lines().partition(|args| args.ends_with("--showConfig"));
        // It asks once what the config takes, whichever copy a check is in.
        assert_eq!(shown.len(), 1, "{runs}");
        // Each thread that checks keeps types of its own.
        assert!(!checked.is_empty() && checked.iter().all(|args| args.ends_with("--checkers 1")), "{runs}");
    }
}
