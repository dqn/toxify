import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterAll, beforeAll, expect, test } from "vitest";

const project = path.resolve(import.meta.dirname, "..");
const host = `${process.platform}-${process.arch}`;
const dir = fs.mkdtempSync(path.join(os.tmpdir(), "toxify-npm-"));
const packages = path.join(dir, "node_modules");
const read = (name: string) => JSON.parse(fs.readFileSync(path.join(packages, name, "package.json"), "utf8"));
const run = (...args: string[]) => spawnSync(process.execPath, [path.join(packages, "toxify/toxify.mjs"), ...args], { cwd: dir, encoding: "utf8" });

beforeAll(() => {
  // As the artifacts of a workflow are: without the permission to run.
  fs.mkdirSync(path.join(dir, "programs", host), { recursive: true });
  fs.copyFileSync(path.join(project, "target/release/toxify"), path.join(dir, "programs", host, "toxify"));
  fs.chmodSync(path.join(dir, "programs", host, "toxify"), 0o644);
  execFileSync(process.execPath, [path.join(project, "npm/pack.mjs"), path.join(dir, "programs"), packages]);
});
afterAll(() => fs.rmSync(dir, { recursive: true }));

test("the npm package runs the program for this system, with its arguments and its exit status", () => {
  expect(run("lines", "--help")).toMatchObject({ status: 0, stdout: expect.stringMatching(/^usage: toxify lines /), stderr: "" });
  expect(run("--nope")).toMatchObject({ status: 2, stderr: expect.stringContaining("toxify: Unknown option '--nope'") });
});

test("the npm package asks for the program of each system at its own version", () => {
  const { version, optionalDependencies, license } = read("toxify");
  expect(version).toBe(/^version = "(.+)"$/m.exec(fs.readFileSync(path.join(project, "Cargo.toml"), "utf8"))![1]);
  expect(optionalDependencies).toEqual({ [`toxify-${host}`]: version });
  expect(read(`toxify-${host}`)).toMatchObject({ version, license, os: [process.platform], cpu: [process.arch] });
});

test("the npm package says which package is missing", () => {
  fs.renameSync(path.join(packages, `toxify-${host}`), path.join(dir, "away"));
  try {
    expect(run("--help")).toMatchObject({ status: 2, stderr: expect.stringContaining(`toxify-${host}`) });
  } finally {
    fs.renameSync(path.join(dir, "away"), path.join(packages, `toxify-${host}`));
  }
});
