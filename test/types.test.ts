import fs from "node:fs";
import path from "node:path";
import { describe, test } from "vitest";
import { changes, verdicts } from "./lines.ts";
import { Repo } from "./repo.ts";

const modules = path.resolve(import.meta.dirname, "../node_modules");
const OPTIONS = { strict: true, module: "nodenext", allowImportingTsExtensions: true, noEmit: true, types: ["node"], skipLibCheck: true };

const FILES = {
  "tsconfig.json": JSON.stringify({ compilerOptions: OPTIONS }),
  "src/a.ts": `import { size } from "./b.ts";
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
`,
  "src/b.ts": 'import type { Box } from "./a.ts";\nexport const size = (box: Box) => (box ? 1 : 0);\n',
  "src/c.ts": 'import { free, shape } from "./a.ts";\nexport const area = shape.kind === "square" ? shape.side : 0;\nexport const one: number = free;\n',
};

/** A `tsconfig.json` that takes no file and only refers to others, as the one that `npm create vite` writes. The one
 *  that takes `src/app`, through one more, is the only one for which what an index gives can be undefined. */
const REFERRING = {
  "src/tsconfig.json": JSON.stringify({ files: [], references: [{ path: "./tsconfig.lib.json" }, { path: "./configs" }] }),
  "src/tsconfig.lib.json": JSON.stringify({ compilerOptions: OPTIONS, include: ["lib"] }),
  "src/configs/tsconfig.json": JSON.stringify({ files: [], references: [{ path: "../tsconfig.app.json" }] }),
  "src/tsconfig.app.json": JSON.stringify({ compilerOptions: { ...OPTIONS, noUncheckedIndexedAccess: true }, include: ["app"] }),
};

/** Has the repository use a TypeScript, by default 6, whose tsc adds a line to a file each time it runs: `show` when it
 *  is asked what a config takes, and `run` when it checks. Returns how to count the lines that are a word. */
function useTypeScript(repo: Repo, installed = "typescript6", options: object = OPTIONS): (word?: string) => number {
  const log = path.join(repo.tmp, "../tsc-runs");
  const own = path.join(repo.dir, "src/node_modules");
  const real = fs.realpathSync(path.join(modules, installed));
  fs.mkdirSync(path.join(own, ".bin"), { recursive: true });
  fs.symlinkSync(real, path.join(own, "typescript"));
  const noted = `case " $* " in *" --showConfig "*) echo show ;; *) echo run ;; esac >> '${log}'`;
  fs.writeFileSync(path.join(own, ".bin/tsc"), `#!/bin/sh\n${noted}\nexec node '${real}/bin/tsc' "$@"\n`, { mode: 0o755 });
  repo.commit({ "tsconfig.json": null, "src/tsconfig.json": JSON.stringify({ compilerOptions: options }) });
  return (word = "run") => (fs.existsSync(log) ? fs.readFileSync(log, "utf8").split("\n").filter((line) => line === word).length : 0);
}

describe.concurrent("the type check of added tests", () => {
  const added = (body: string) =>
    `import { expect, test } from "vitest";\nimport { size } from "./b.ts";\ntest("measures", () => {\n  ${body}\n  expect(size).toBeDefined();\n});\n`;
  const changed = 'import type { Box } from "./a.ts";\nexport const size = (box: Box) => (box ? 2 : 0);\n';

  // Before version 7, TypeScript stays in a process of its own, which also tells what the config takes.
  test.for([["typescript", 1], ["typescript6", 0]] as const)("runs once when no added test has an error, whatever else has, with %s", async ([installed, runs], { expect }) => {
    using repo = new Repo(FILES);
    const ran = useTypeScript(repo, installed);
    repo.commit({ "src/b.ts": changed, "src/b.test.ts": added("") });
    const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(JSON.parse(stdout).tests).toMatchObject([{ name: "measures", verdict: "unproved" }]);
    expect([ran(), ran("show")]).toEqual([runs, runs]);
  });

  test.for([["typescript", 2], ["typescript6", 0]] as const)("does not count an error that a test has with the change too, with %s", async ([installed, runs], { expect }) => {
    using repo = new Repo(FILES);
    const ran = useTypeScript(repo, installed);
    repo.commit({ "src/b.ts": changed, "src/b.test.ts": added("const text: string = 1;") });
    const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(JSON.parse(stdout).tests).toMatchObject([{ name: "measures", verdict: "unproved" }]);
    expect(ran()).toBe(runs);
  });

  const add = (label: string) => `export const add = (a: number, b: number${label}) => a + b;\n`;
  const imports = 'import { expect, expectTypeOf, test } from "vitest";\nimport { add } from "../lib/add.ts";\n';
  const labelled = {
    "src/lib/add.ts": add(", _label?: string"),
    "src/test/add.test.ts": `${imports}test("takes a label", () => {\n  expectTypeOf(add).parameter(2).toEqualTypeOf<string | undefined>();\n});\n`,
  };
  /** The same change, with a test in JavaScript that has a type error without it where tsc checks JavaScript. */
  const ignores = {
    "src/lib/add.ts": add(", _label?: string"),
    "src/test/sum.test.js": `${imports}test("ignores the label", () => {\n  expect(add(1, 2, "x")).toBe(3);\n});\n`,
  };
  const judged = (stdout: string) =>
    Object.fromEntries((JSON.parse(stdout) as { tests: { name: string; verdict: string }[] }).tests.map((t) => [t.name, t.verdict]));

  test.for(["typescript", "typescript6"])("finds the error of a test outside `rootDir`, with %s", async (installed, { expect }) => {
    using repo = new Repo({ "tsconfig.json": "", "src/lib/add.ts": add("") });
    useTypeScript(repo, installed, { ...OPTIONS, rootDir: "lib" });
    repo.commit(labelled);
    const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(judged(stdout)).toEqual({ "takes a label": "proved" });
  });

  test.for(["typescript", "typescript6"])("finds the error of a test beside a test in JavaScript, with %s", async (installed, { expect }) => {
    using repo = new Repo({ "tsconfig.json": "", "src/lib/add.ts": add("") });
    useTypeScript(repo, installed);
    repo.commit({ ...labelled, "src/test/sum.test.js": `${imports}test("adds", () => {\n  expect(add(1, 2)).toBe(3);\n});\n` });
    const { stdout, stderr } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(judged(stdout)).toEqual({ "takes a label": "proved", adds: "unproved" });
    expect(stderr).not.toContain("the type check stops");
  });

  test.for(["typescript", "typescript6"])("checks a test in JavaScript where the options allow it, with %s", async (installed, { expect }) => {
    using repo = new Repo({ "tsconfig.json": "", "src/lib/add.ts": add("") });
    useTypeScript(repo, installed, { ...OPTIONS, allowJs: true, checkJs: true });
    repo.commit(ignores);
    const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(judged(stdout)).toEqual({ "ignores the label": "type-only" });
  });

  test.for(["typescript", "typescript6"])("leaves a test in JavaScript alone where the options do not allow it, with %s", async (installed, { expect }) => {
    using repo = new Repo({ "tsconfig.json": "", "src/lib/add.ts": add("") });
    useTypeScript(repo, installed);
    repo.commit(ignores);
    const { stdout, stderr } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(judged(stdout)).toEqual({ "ignores the label": "unproved" });
    expect(stderr).not.toContain("the type check stops");
  });

  test.for(["typescript", "typescript6"])("says what stops it before it checks a file, with %s", async (installed, { expect }) => {
    using repo = new Repo({ "tsconfig.json": "", "src/lib/add.ts": add("") });
    useTypeScript(repo, installed, { ...OPTIONS, types: ["node", "none-such"] });
    repo.commit(labelled);
    const { stdout, stderr } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(judged(stdout)).toEqual({ "takes a label": "unproved" });
    expect(stderr.split("\n").filter((line) => line.includes("error TS2688: Cannot find type definition file for 'none-such'."))).toHaveLength(1);
  });

  test.for(["typescript", "typescript6"])("goes by the config that takes the test when `tsconfig.json` only refers to it, with %s", async (installed, { expect }) => {
    using repo = new Repo({ "tsconfig.json": "", "src/app/first.ts": "export const first = (items: string[]) => items[0];\n" });
    useTypeScript(repo, installed);
    repo.commit(REFERRING);
    repo.commit({
      "src/app/first.ts": 'export const first = (items: string[]) => items[0] ?? "";\n',
      "src/app/first.test.ts": `import { expect, expectTypeOf, test } from "vitest";\nimport { first } from "./first.ts";\ntest("gives a text", () => {\n  expectTypeOf(first).returns.toEqualTypeOf<string>();\n  expect(first(["a"])).toBe("a");\n});\n`,
    });
    const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(judged(stdout)).toEqual({ "gives a text": "proved" });
  });

  test.for(["typescript", "typescript6"])("knows what a declaration file of the config declares for every file, with %s", async (installed, { expect }) => {
    using repo = new Repo({
      "tsconfig.json": "",
      "src/globals.d.ts": "export {};\ndeclare global {\n  var __PORT__: string | undefined;\n}\n",
      "src/port.ts": "export const port = (given: string): string => given;\n",
    });
    useTypeScript(repo, installed);
    // Without the change, only the type of `__PORT__` is in the way.
    repo.commit({
      "src/port.ts": 'export const port = (given?: string): string => given ?? "80";\n',
      "src/port.test.ts": `import { expect, test, vi } from "vitest";\nimport { port } from "./port.ts";\nvi.stubGlobal("__PORT__", undefined);\ntest("gives a port", () => {\n  expect(port(__PORT__) ?? "80").toBe("80");\n});\n`,
    });
    const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(judged(stdout)).toEqual({ "gives a port": "type-only" });
  });
});

describe.concurrent("the type check of changes", () => {
  test("runs tsc for each change when the one that stays ends", async ({ expect }) => {
    using repo = new Repo(FILES);
    const ran = useTypeScript(repo);
    const main = path.join(repo.dir, "src/node_modules/typescript");
    fs.rmSync(main);
    fs.mkdirSync(main);
    fs.writeFileSync(path.join(main, "package.json"), '{"name":"typescript","version":"6.0.3","main":"index.js"}');
    fs.writeFileSync(path.join(main, "index.js"), "process.exit(1);\n");
    const { stdout } = await repo.run(["run", "--json", "--whole-lines", "src/a.ts:13-13", "src/c.ts:3-3", "--", "node", "--version"]);
    expect(verdicts(stdout)).toEqual({ "src/a.ts:13": "types", "src/c.ts:3": "survived" });
    expect(ran()).toBeGreaterThan(0);
  });

  test("goes on with other changes while it checks one", async ({ expect }) => {
    using repo = new Repo(FILES);
    const ran = useTypeScript(repo);
    const { stdout, status } = await repo.run(["run", "--json", "--whole-lines", "src/a.ts:5-13", "--", "node", "--version"]);
    expect(verdicts(stdout)).toMatchObject({ "src/a.ts:6": "types", "src/a.ts:9": "survived", "src/a.ts:10": "survived", "src/a.ts:13": "survived" });
    expect(status).toBe(1);
    expect(ran()).toBe(0);
  });

  test.for(["typescript", "typescript6"])("checks a changed file outside `rootDir` that imports the line's file, with %s", async (installed, { expect }) => {
    using repo = new Repo({ "tsconfig.json": "", "src/lib/size.ts": "export const size = {};\n" });
    useTypeScript(repo, installed, { ...OPTIONS, rootDir: "lib" });
    repo.commit({
      "src/lib/size.ts": "export const size = {\n  width: 1,\n};\n",
      "src/test/use.ts": 'import { size } from "../lib/size.ts";\nexport const twice: number = size.width * 2;\n',
    });
    const { stdout } = await repo.run(["run", "--json", "--whole-lines", "--commit", "HEAD", "--", "node", "--version"]);
    expect(verdicts(stdout)).toMatchObject({ "src/lib/size.ts:2": "types" });
  });

  test.for(["typescript", "typescript6"])("goes by the config that takes the file when `tsconfig.json` only refers to it, with %s", async (installed, { expect }) => {
    using repo = new Repo({ "tsconfig.json": "" });
    useTypeScript(repo, installed);
    repo.commit({
      ...REFERRING,
      "src/app/ends.ts": 'export const first = (items: string[]): string => items[0] ?? "";\nexport const last = (items: string[]): string => items[items.length - 1] ?? "";\n',
      "src/app/ends.test.ts": `import { expect, test } from "vitest";\nimport { first, last } from "./ends.ts";\ntest("gives the ends", () => {\n  expect(first(["a", "b"])).toBe("a");\n  expect(last(["a", "b"])).toBe("b");\n});\n`,
    });
    const { stdout } = await repo.run(["run", "--json", "--commit", "HEAD"]);
    expect(changes(stdout)).toMatchObject({ '1: items[0] ?? "" -> items[0]': "types", '2: items[items.length - 1] ?? "" -> items[items.length - 1]': "types" });
  });

  test.for(["typescript", "typescript6"])("knows what a declaration file of the config declares for every file, with %s", async (installed, { expect }) => {
    using repo = new Repo({ "tsconfig.json": "" });
    useTypeScript(repo, installed);
    repo.commit({
      "src/env.d.ts": "declare const __PORT__: string | undefined;\n",
      "src/port.ts": 'export const port = (): string => __PORT__ ?? "80";\nexport const host = (): string => __HOST__ ?? "localhost";\n',
      "src/port.test.ts": `import { expect, test, vi } from "vitest";\nimport { host, port } from "./port.ts";\nvi.stubGlobal("__PORT__", "8080");\nvi.stubGlobal("__HOST__", "example.com");\ntest("gives the address", () => {\n  expect(port()).toBe("8080");\n  expect(host()).toBe("example.com");\n});\n`,
    });
    const { stdout } = await repo.run(["run", "--json", "--commit", "HEAD"]);
    // No file declares `__HOST__`, so the second line is wrong with and without a change.
    expect(changes(stdout)).toMatchObject({ '1: __PORT__ ?? "80" -> __PORT__': "types", '2: __HOST__ ?? "localhost" -> __HOST__': "survived" });
  });

  // From version 7 on, one tsc checks the changes of a file, each as a file of its own.
  test.for(["typescript", "typescript6"])("knows a module that the file imports through the `outDir` of the project, with %s", async (installed, { expect }) => {
    using repo = new Repo({
      "tsconfig.json": "",
      "vitest.config.ts": `import { defineConfig } from "vitest/config";\nexport default defineConfig({ resolve: { alias: { "#unit": new URL("./src/lib/unit.ts", import.meta.url).pathname } } });\n`,
    });
    useTypeScript(repo, installed, { ...OPTIONS, rootDir: "lib", outDir: "dist" });
    repo.commit({
      "src/package.json": '{"name":"sizes","type":"module","imports":{"#unit":"./dist/unit.js"}}\n',
      "src/lib/unit.ts": 'export const unit: string = "px";\n',
      "src/lib/size.ts": 'import { unit } from "#unit";\nexport const size = (n: number): string => {\n  const width = n + unit;\n  const twice = n + n;\n  return String(width) + String(twice * 0);\n};\n',
      "src/lib/size.test.ts": `import { expect, test } from "vitest";\nimport { size } from "./size.ts";\ntest("gives a text", () => {\n  expect(size(1)).toBeTypeOf("string");\n});\n`,
    });
    const { stdout } = await repo.run(["run", "--json", "--commit", "HEAD"]);
    // A number less a text is wrong only where `unit` is known to be one.
    expect(changes(stdout)).toMatchObject({ "3: + -> -": "types", "4: + -> -": "survived" });
  });

  // With a tsc for each line, with one tsc for the two lines of a file, and with the TypeScript that stays.
  test.for([["typescript", "3-3"], ["typescript", "3-4"], ["typescript6", "3-4"]] as const)("says once what stops it before it checks a file, with %s for lines %s", async ([installed, lines], { expect }) => {
    using repo = new Repo({
      ...FILES,
      "src/other/tsconfig.json": JSON.stringify({ compilerOptions: { ...OPTIONS, types: ["none-such"] } }),
      "src/other/sum.ts": "export const sum = (a: number, b: number): number => {\n  let total = a;\n  total += b;\n  total += 0;\n  return total;\n};\n",
      "src/other/sum.test.ts": `import { expect, test } from "vitest";\nimport { sum } from "./sum.ts";\ntest("adds nothing", () => {\n  expect(sum(1, 0)).toBe(1);\n});\n`,
    });
    useTypeScript(repo, installed);
    const { stdout, stderr } = await repo.run(["run", "--json", "--whole-lines", "src/c.ts:3-3", `src/other/sum.ts:${lines}`]);
    expect(verdicts(stdout)).toMatchObject({ "src/c.ts:3": "survived", "src/other/sum.ts:3": "survived" });
    const stops = "maomao: the type check stops before it checks a file, so it finds no type error: error TS2688: Cannot find type definition file for 'none-such'.";
    expect(stderr.split("\n").filter((line) => line.includes("the type check stops"))).toEqual([stops]);
  });
});
