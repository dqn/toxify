use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::child::Runner;
use crate::errors::Result;
use crate::paths::{find_up, name_in, text};
use crate::text::{group_by, pattern};

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq)]
pub struct TypeError {
    pub file: String,
    pub line: usize,
    pub message: String,
}

pattern! {
    ERROR = r"(?m)^(.+?)\((\d+),\d+\): (error TS\d+: .*)$";
}

/// The tsconfig.json nearest a file, and the tsc nearest that.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct Compiler {
    pub base: PathBuf,
    pub tsc: PathBuf,
}

pub fn compiler_of(file: &Path) -> Option<Compiler> {
    let base = find_up(file.parent()?, "tsconfig.json")?;
    let tsc = find_up(base.parent()?, "node_modules/.bin/tsc")?;
    Some(Compiler { base, tsc })
}

/// A config that checks only some files with the options of another, and where it belongs: beside the
/// tsconfig.json it extends, so `types` and `rootDir` resolve as they do for the project.
pub fn config_for(base: &Path, files: &[String]) -> (PathBuf, Value) {
    let options = json!({ "noEmit": true, "emitDeclarationOnly": false, "composite": false, "incremental": false });
    let contents = json!({ "extends": text(base), "compilerOptions": options, "include": [], "files": files });
    (base.with_file_name(".karaburi.tsconfig.json"), contents)
}

/// Type-check only `files`, relative to `root`, with the options of the tsconfig.json nearest each.
pub fn type_errors(runner: &Runner, root: &Path, files: &[String]) -> Result<Vec<TypeError>> {
    let mut errors = Vec::new();
    for (compiler, names) in group_by(files.iter().map(|name| root.join(name)), |name| compiler_of(name)) {
        let Some(Compiler { base, tsc }) = compiler else { continue };
        let (config, contents) = config_for(&base, &names.iter().map(|name| text(name)).collect::<Vec<_>>());
        fs::write(&config, contents.to_string())?;
        let args = ["-p".to_owned(), text(&config), "--pretty".to_owned(), "false".to_owned()];
        let run = runner.run(tsc.as_os_str(), &args, root, &Vec::new(), None)?;
        errors.extend(ERROR.captures_iter(&run.output).map(|found| TypeError {
            file: name_in(root, &text(&root.join(&found[1]))),
            line: found[2].parse().unwrap_or(0),
            message: found[3].to_owned(),
        }));
    }
    Ok(errors)
}
