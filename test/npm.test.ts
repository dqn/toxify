import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterAll, beforeAll, expect, test } from "vitest";

const project = path.resolve(import.meta.dirname, "..");
const host = `${process.platform}-${process.arch}`;
const dir = fs.mkdtempSync(path.join(os.tmpdir(), "maomao-npm-"));
const packages = path.join(dir, "node_modules");
const read = (name: string) => JSON.parse(fs.readFileSync(path.join(packages, name, "package.json"), "utf8"));
const run = (...args: string[]) => spawnSync(process.execPath, [path.join(packages, "@dqn/maomao/maomao.mjs"), ...args], { cwd: dir, encoding: "utf8" });

beforeAll(() => {
  // As the artifacts of a workflow are: without the permission to run.
  fs.mkdirSync(path.join(dir, "programs", host), { recursive: true });
  fs.copyFileSync(path.join(project, "target/release/maomao"), path.join(dir, "programs", host, "maomao"));
  fs.chmodSync(path.join(dir, "programs", host, "maomao"), 0o644);
  execFileSync(process.execPath, [path.join(project, "npm/pack.mjs"), path.join(dir, "programs"), packages]);
});
afterAll(() => fs.rmSync(dir, { recursive: true }));

test("the npm package runs the program for this system, with its arguments and its exit status", () => {
  expect(run("--help")).toMatchObject({ status: 0, stdout: expect.stringMatching(/^usage: maomao <command> /), stderr: "" });
  expect(run("--nope")).toMatchObject({ status: 2, stderr: expect.stringContaining("maomao: Unknown option '--nope'") });
});

test("the npm package asks for the program of each system at its own version", () => {
  const { version, optionalDependencies, license } = read("@dqn/maomao");
  expect(version).toBe(/^version = "(.+)"$/m.exec(fs.readFileSync(path.join(project, "Cargo.toml"), "utf8"))![1]);
  expect(optionalDependencies).toEqual({ [`@dqn/maomao-${host}`]: version });
  expect(read(`@dqn/maomao-${host}`)).toMatchObject({ version, license, os: [process.platform], cpu: [process.arch] });
});

test("the npm package says which package is missing", () => {
  fs.renameSync(path.join(packages, `@dqn/maomao-${host}`), path.join(dir, "away"));
  try {
    expect(run("--help")).toMatchObject({ status: 2, stderr: expect.stringContaining(`@dqn/maomao-${host}`) });
  } finally {
    fs.renameSync(path.join(dir, "away"), path.join(packages, `@dqn/maomao-${host}`));
  }
});
