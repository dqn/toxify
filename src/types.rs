use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use indexmap::IndexMap;
use serde_json::{Value, json};

use crate::child::{Answer, Limits, Runner, Started};
use crate::copy::Copy;
use crate::errors::{Error, Result};
use crate::paths::{find_up, node, text as path_text};
use crate::syntax::imports;
use crate::text::{group_by, pattern};
use crate::typecheck::{TypeError, compiler_of, config_for, type_errors};

const PROGRAM: &str = include_str!("type_process.mjs");

pattern! {
    TYPED = r"\.[cm]?tsx?$";
}

type Errors = Vec<TypeError>;

#[derive(Default)]
struct State {
    /// The file whose text the process was last given another one for.
    other: Option<String>,
    has_ended: bool,
    /// The errors of each file as it is.
    known: HashMap<String, Arc<HashSet<TypeError>>>,
    importers: HashMap<String, Vec<String>>,
    own: Option<Arc<Copy>>,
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
    /// Held while something is checked.
    state: Mutex<State>,
}

impl Types {
    pub fn new(runner: Arc<Runner>, copy: Arc<Copy>, changed: &[String]) -> Result<Self> {
        let texts = copy.files_among(changed)?.into_iter().map(|name| Ok((name.clone(), copy.read(&name)?)));
        let texts = texts.collect::<Result<_>>()?;
        Ok(Self { runner, copy, texts, process: OnceLock::new(), is_closing: AtomicBool::new(false), state: Mutex::default() })
    }

    /// Get ready for changes to the files, which can take longer than each of them.
    pub fn prepare(self: &Arc<Self>, files: Vec<String>) {
        let own = Arc::clone(self);
        thread::spawn(move || {
            for file in files.iter().filter(|file| TYPED.is_match(file)) {
                let mut state = own.state.lock().unwrap();
                if !own.is_closing.load(Ordering::SeqCst) && !state.has_ended && own.staying(file).is_some() {
                    let _ = own.as_it_is(&mut state, file);
                }
            }
        });
    }

    /// Whether the file with this text has a type error, itself or in a changed file that imports it,
    /// that it does not have as it is.
    pub fn worsens(&self, file: &str, text: &str) -> Result<bool> {
        if !TYPED.is_match(file) || compiler_of(&self.copy.dir.join(file)).is_none() {
            return Ok(false);
        }
        let mut state = self.state.lock().unwrap();
        let errors = self.errors(&mut state, file, text)?;
        if errors.is_empty() {
            return Ok(false);
        }
        let known = self.as_it_is(&mut state, file)?;
        Ok(errors.iter().any(|error| !known.contains(error)))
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
        let known = Arc::new(self.errors(state, file, &self.texts[file])?.into_iter().collect());
        state.known.insert(file.to_owned(), Arc::clone(&known));
        Ok(known)
    }

    fn errors(&self, state: &mut State, file: &str, text: &str) -> Result<Errors> {
        match self.ask(state, file, text)? {
            Some(errors) => Ok(errors),
            None if self.is_closing.load(Ordering::SeqCst) => Err(Error::exit("the type check is over")),
            None => self.run(state, file, text),
        }
    }

    /// The tsconfig.json of the file, when its TypeScript can stay.
    fn staying(&self, file: &str) -> Option<PathBuf> {
        let base = compiler_of(&self.copy.dir.join(file))?.base;
        let package = fs::read(find_up(base.parent()?, "node_modules/typescript/package.json")?).ok()?;
        let version = serde_json::from_slice::<Value>(&package).ok()?["version"].as_str()?.to_owned();
        let major: u32 = version.split('.').next()?.parse().ok()?;
        (major < 7).then_some(base)
    }

    /// None when it has to run tsc.
    fn ask(&self, state: &mut State, file: &str, text: &str) -> Result<Option<Errors>> {
        if state.has_ended {
            return Ok(None);
        }
        let files = self.with_importers(state, file);
        let Some(bases) = files.iter().map(|name| self.staying(name)).collect::<Option<Vec<PathBuf>>>() else { return Ok(None) };
        let absolute = |name: &str| path_text(&self.copy.dir.join(name));
        let mut texts: IndexMap<String, &str> = IndexMap::new();
        let process = match self.process.get() {
            Some(process) => process,
            None => {
                texts.extend(self.texts.iter().map(|(name, text)| (absolute(name), text.as_str())));
                let started = self.start()?;
                self.process.get_or_init(|| started)
            }
        };
        if let Some(other) = state.other.replace(file.to_owned()) {
            texts.insert(absolute(&other), &self.texts[&other]);
        }
        texts.insert(absolute(file), text);

        let mut errors = Vec::new();
        for (base, names) in group_by(files.iter().zip(bases), |(_, base)| base.clone()) {
            let names: Vec<String> = names.iter().map(|(name, _)| absolute(name)).collect();
            let (config, contents) = config_for(&base, &names);
            let request = json!({ "base": base, "config": { "file": config, "contents": contents }, "texts": std::mem::take(&mut texts) });
            match process.ask::<Errors>(&request, Limits::default())? {
                Answer::Reply(found) => errors.extend(found),
                _ => {
                    state.has_ended = true;
                    return Ok(None);
                }
            }
        }
        Ok(Some(errors))
    }

    fn start(&self) -> Result<Started> {
        let root: &Path = &self.copy.dir;
        let program = root.join(".git/karaburi-types.mjs");
        fs::write(&program, PROGRAM)?;
        self.runner.start(node()?.as_os_str(), &[path_text(&program), path_text(root)], root, &Vec::new())
    }

    fn run(&self, state: &mut State, file: &str, text: &str) -> Result<Errors> {
        let copy = match &state.own {
            Some(own) => Arc::clone(own),
            None => Arc::clone(state.own.insert(self.copy.another()?)),
        };
        copy.write(file, text, false)?;
        let errors = type_errors(&self.runner, &copy.dir, &self.with_importers(state, file));
        copy.write(file, &self.texts[file], false)?;
        errors
    }

    fn with_importers(&self, state: &mut State, file: &str) -> Vec<String> {
        let found = state.importers.entry(file.to_owned()).or_insert_with(|| {
            let others = self.texts.iter().filter(|(name, text)| *name != file && TYPED.is_match(name) && imports(name, text, file));
            [file.to_owned()].into_iter().chain(others.map(|(name, _)| name.clone())).collect()
        });
        found.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::git::Git;
    use crate::task::at_once;

    const A: &str = r#"import { size } from "./b.ts";
declare global {
  var karaburi: number;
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
    const B: &str = "import type { Box } from \"./a.ts\";\nexport const size = (box: Box) => (box ? 1 : 0);\n";
    const C: &str = "import { free, shape } from \"./a.ts\";\nexport const area = shape.kind === \"square\" ? shape.side : 0;\nexport const one: number = free;\n";
    const CONFIG: &str = r#"{"compilerOptions":{"strict":true,"module":"nodenext","allowImportingTsExtensions":true,"noEmit":true,"types":["node"],"skipLibCheck":true}}"#;

    /// Each with whether it makes the types wrong.
    const CHANGES: [(&str, &str, bool); 11] = [
        ("export const free = 1;", "export const free = 2;", false),
        ("export const free = 1;", "export const free = \"1\";", true),
        ("  private readonly mark = 1;\n", "\n", true),
        ("new Box()", "1", true),
        ("export const wrong: string = 1;", "export const wrong: string = 2;", false),
        ("export const wrong: string = 1;", "\n", false),
        ("process.pid", "globalThis.karaburi", false),
        ("process.pid", "\"4\"", true),
        ("side: number", "length: number", true),
        ("export const free = 1;", "export const free = (1;", true),
        ("export const free = 1;", "export const free = 3;", false),
    ];

    /// `own` is the directory that has the TypeScript, and `tsc` the script that stands for its tsc.
    fn check(typescript: &str, tsc: impl Fn(&Path, &Path) -> String) -> bool {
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
        ];
        for (name, text) in files {
            fs::write(root.join(name), text).unwrap();
        }
        let git = Git::new(fs::canonicalize(&root).unwrap());
        git.run(&["init", "-q", "-b", "main"]).unwrap();
        git.run(&["add", "-A"]).unwrap();
        git.run(&["-c", "user.name=test", "-c", "user.email=test@example.com", "commit", "-q", "-m", "x"]).unwrap();

        let copy = Copy::create(&git, None).unwrap();
        let types = Types::new(Arc::new(Runner::new().unwrap()), Arc::clone(&copy), &["src/a.ts".into(), "src/c.ts".into()]).unwrap();
        // What the copy has on the disk does not matter, as a test can run there at the same time.
        copy.write("src/a.ts", "export {};\n", false).unwrap();
        let found = at_once(&CHANGES, |(from, to, _)| types.worsens("src/a.ts", &A.replacen(from, to, 1)));
        types.close();
        copy.remove();
        assert_eq!(found.unwrap(), CHANGES.map(|(_, _, is_worse)| is_worse));
        log.exists()
    }

    fn noting(real: &Path, log: &Path) -> String {
        format!("#!/bin/sh\necho run >> '{}'\nexec node '{}/bin/tsc' \"$@\"\n", log.display(), real.display())
    }

    #[test]
    fn finds_what_a_change_makes_wrong_in_a_typescript_that_stays() {
        assert!(!check("typescript6", noting));
    }

    #[test]
    fn finds_what_a_change_makes_wrong_with_a_tsc_for_each() {
        assert!(check("typescript", noting));
    }
}
