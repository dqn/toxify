use std::fs;
use std::path::Path;

use indexmap::IndexSet;

use crate::child::Runner;
use crate::copy::Copy;
use crate::errors::Result;
use crate::files::is_e2e;
use crate::paths::{name_in, node, text};

/// Lists the tests that import the files, without running any. It prints what the config prints.
const LIST: &str = r#"
const [out, ...related] = process.argv.slice(1);
const { createVitest } = await import("vitest/node");
const vitest = await createVitest("test", { related, run: true, watch: false, reporters: [] });
const tests = await vitest.getRelevantTestSpecifications();
(await import("node:fs")).writeFileSync(out, JSON.stringify(tests.map((test) => test.moduleId)));
await vitest.close();
process.exit();
"#;

/// The tests that import any of the files, themselves or through others, or None when the Vitest of
/// `cwd` cannot tell.
pub fn related_tests(runner: &Runner, copy: &Copy, cwd: &Path, files: &[String]) -> Result<Option<Vec<String>>> {
    let out = copy.dir.join(".git/karaburi-related.json");
    let mut args = ["--input-type=module", "-e", LIST].map(str::to_owned).to_vec();
    args.push(text(&out));
    args.extend(files.iter().map(|name| text(&copy.dir.join(name))));
    runner.run(node()?.as_os_str(), &args, cwd, &Vec::new(), None)?;
    let Ok(found) = fs::read(&out) else { return Ok(None) };
    fs::remove_file(&out)?;
    let found: Option<Vec<String>> = serde_json::from_slice(&found).ok();
    Ok(found.map(|names| names.iter().map(|name| name_in(&copy.dir, name)).collect()))
}

/// Leaves out e2e tests, which can act on real services.
pub fn without_e2e(tests: Vec<String>) -> Vec<String> {
    let tests: IndexSet<String> = tests.into_iter().filter(|name| !is_e2e(name)).collect();
    tests.into_iter().collect()
}
