#!/usr/bin/env node
/** Runs the program for this system, in place of this process, so that it gets each signal once. */
import { createRequire } from "node:module";

const name = `@dqn/maomao-${process.platform}-${process.arch}`;
let program;
try {
  program = createRequire(import.meta.url).resolve(`${name}/bin/maomao`);
} catch {
  console.error(`maomao: the package ${name} is not installed; maomao runs on macOS and Linux, and needs its optional dependencies`);
  process.exit(2);
}
process.execve(program, ["maomao", ...process.argv.slice(2)], process.env);
