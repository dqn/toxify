#!/usr/bin/env node
/** Runs the program for this system, in place of this process, so that it gets each signal once. */
import { createRequire } from "node:module";

const name = `toxify-${process.platform}-${process.arch}`;
let program;
try {
  program = createRequire(import.meta.url).resolve(`${name}/bin/toxify`);
} catch {
  console.error(`toxify: the package ${name} is not installed; toxify runs on macOS and Linux, and needs its optional dependencies`);
  process.exit(2);
}
process.execve(program, ["toxify", ...process.argv.slice(2)], process.env);
