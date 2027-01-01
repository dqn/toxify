import { describe, test } from "vitest";
import { changes, verdicts } from "./lines.ts";
import { Repo } from "./repo.ts";

const ADD = "export const add = (a: number, b: number) => a + b;\n";
const TESTED = 'import { expect, test } from "vitest";\nimport { add } from "./add.ts";\ntest("adds", () => {\n  expect(add(1, 2)).toBe(3);\n});\n';
const SHAPES = `import type { Other } from "./other.ts";
export interface Shape {
  kind: "square" | "circle";
  other?: Other;
}
export type Size =
  | "small"
  | "large";
`;
/** Overloads, and a call with the arguments of a type on lines of their own. */
const PICK = `import {
  type Shape,
  SIZES,
} from "./shapes.ts";
export function pick(): undefined;
export function pick<
  T extends string,
  U = Shape,
>(values: T[], other?: U): T;
export function pick<
  T extends string,
  U = Shape,
>(values?: T[], other?: U) {
  const found = (values ?? SIZES)[0];
  return found as Extract<
    T | undefined,
    T
  >;
}
`;

describe.concurrent("maomao run", () => {
  const files = {
    "src/add.ts": ADD,
    "src/add.test.ts": TESTED,
    "src/unused.ts": "export const one = 1;\nexport const two = () => {\n  return 2;\n};\n",
    "src/shapes.ts": `${SHAPES}export const SIZES = ["small"];\n`,
    "src/types.ts": SHAPES,
    "src/env.d.ts": "declare const PORT: string;\n",
    "src/testUtils.ts": "export const help = 1;\n",
    "scripts/build.mjs": "export const built = 1;\n",
    "vitest.config.ts": "export default {};\n",
    "data.json": "{}\n",
  };

  test("tries each source file in the current directory that a parser reads, apart from types", async ({ expect }) => {
    using repo = new Repo(files);
    const { stdout, stderr, status } = await repo.run(["run", "--json"]);
    expect(verdicts(stdout)).toEqual({
      "scripts/build.mjs:1": "survived",
      "src/add.ts:1": "killed",
      "src/shapes.ts:9": "survived",
      "src/unused.ts:1": "survived",
      "src/unused.ts:2": "skipped",
      "src/unused.ts:3": "survived",
      "src/unused.ts:4": "skipped",
    });
    expect(changes(stdout)).toMatchObject({ "1: + -> -": "killed" });
    expect(stderr).toContain("maomao: not tried, as they hold only types: 16 line(s) of 2 file(s); --since tries those of a change\n");
    expect(stderr).not.toContain("running the");
    expect(status).toBe(1);

    const inside = await repo.run(["run", "--json"], "scripts");
    expect(verdicts(inside.stdout)).toEqual({ "scripts/build.mjs:1": "survived" });
  });

  test("sums up what no test runs by file", async ({ expect }) => {
    using repo = new Repo(files);
    const { stdout } = await repo.run(["run", "src"]);
    expect(stdout).toContain(" ✗ src/unused.ts:1,3 (no test runs these 2 line(s))\n");
    expect(stdout).not.toContain("return 2;");
    expect(stdout).toMatch(/\n\d+ line\(s\) tried: /);
    // Each by itself for lines that are asked for.
    const { stdout: lines } = await repo.run(["run", "src/unused.ts:3"]);
    expect(lines).toMatch(/^ ✗ src\/unused\.ts:3 return 2; \[\w+\] \(no test runs it\)\n/);
  });

  test("tries the directories, the files, and the lines that it is given", async ({ expect }) => {
    using repo = new Repo(files);
    const tried = async (...args: string[]) => Object.keys(verdicts((await repo.run(["list", "--json", ...args])).stdout));
    expect(await tried("scripts", "src/add.ts")).toEqual(["scripts/build.mjs:1", "src/add.ts:1"]);
    expect(await tried("src/unused.ts:3", "scripts/")).toEqual(["src/unused.ts:3", "scripts/build.mjs:1"]);
    // A file that is named is one to try, whatever it is.
    expect(await tried("src/testUtils.ts")).toEqual(["src/testUtils.ts:1"]);
    expect(await tried("src/types.ts:3")).toEqual(["src/types.ts:3"]);
    expect(await tried("src", "--source", "src/testUtils.ts", "--exclude", "src/unused.ts", "--exclude", "src/shapes.ts:9")).toEqual(["src/add.ts:1", "src/testUtils.ts:1"]);
    expect(await tried("data.json", "--", "node", "--version")).toEqual(["data.json:1"]);

    const types = await repo.run(["run", "src/types.ts"]);
    expect(types.stderr).toContain("no line to try in src/types.ts: each is blank, a comment, only a type, or one the code does not parse or build without");
    expect(types.status).toBe(2);
  });

  test("tries the files of a directory in any language with a command", async ({ expect }) => {
    using repo = new Repo({ "pkg/a.go": "package a\n\nvar x = 1\n", "pkg/a_test.go": "package a\n", "pkg/run.sh": "#!/bin/sh\n", "other.go": "package b\n" });
    const { stdout } = await repo.run(["run", "--json", "pkg", "--", "node", "--version"]);
    expect(verdicts(stdout)).toEqual({ "pkg/a.go:1": "survived", "pkg/a.go:3": "survived", "pkg/run.sh:1": "survived" });
  });

  test("counts the paths of its options from the current directory, or else from the root", async ({ expect }) => {
    using repo = new Repo({ "pkg/src/a.js": "a();\n", "pkg/src/b.js": "b();\n", "src/a.js": "c();\n" });
    for (const name of ["src/b.js", "pkg/src/b.js", ":(top)pkg/src/b.js", "src/b*"]) {
      const { stdout } = await repo.run(["list", "--json", "--exclude", name], "pkg");
      expect(Object.keys(verdicts(stdout)), name).toEqual(["pkg/src/a.js:1"]);
    }
  });

  test("tries what a change adds only in the paths that it is given", async ({ expect }) => {
    using repo = new Repo({ "src/a.js": "a();\n", "lib/b.js": "b();\n" });
    repo.commit({ "src/a.js": "a();\nmore();\nstill();\n", "lib/b.js": "b();\nmore();\n" });
    repo.write({ "src/c.js": "c();\n" });
    const tried = async (...args: string[]) => Object.keys(verdicts((await repo.run(["list", "--json", ...args])).stdout));
    expect(await tried("--since", "HEAD~1")).toEqual(["lib/b.js:2", "src/a.js:2", "src/a.js:3", "src/c.js:1"]);
    expect(await tried("--since", "HEAD~1", "src")).toEqual(["src/a.js:2", "src/a.js:3", "src/c.js:1"]);
    expect(await tried("--commit", "HEAD", "src/a.js:1-2", "lib/b.js")).toEqual(["lib/b.js:2", "src/a.js:2"]);
    const nothing = await repo.run(["run", "--since", "HEAD~1", "lib/b.js:1", "--", "true"]);
    expect(nothing).toMatchObject({ status: 0, stdout: "the checkout since HEAD~1 adds no line to try here\n" });
  });

  test("goes on at once where Vite does not read a line that the parser does without", async ({ expect }) => {
    // The tests of another file run without that one.
    using repo = new Repo({ "src/add.ts": ADD, "src/add.test.ts": TESTED, "src/pick.ts": PICK, "src/shapes.ts": `${SHAPES}export const SIZES = ["small"];\n`, "src/pick.test.ts": 'import { expect, test } from "vitest";\nimport { pick } from "./pick.ts";\ntest("picks", () => {\n  expect(pick(["a"])).toBe("a");\n  expect(pick()).toBe("small");\n});\n' });
    const { stdout, stderr } = await repo.run(["run", "--json", "--whole-lines", "src/pick.ts:1-19", "src/add.ts"]);
    expect(stderr).not.toMatch(/running the|failing without/);
    expect(verdicts(stdout)).toMatchObject({ "src/add.ts:1": "killed", "src/pick.ts:3": "killed", "src/pick.ts:14": "killed" });
    // Apart from types, only this is left.
    const whole = await repo.run(["run", "--json", "--whole-lines", "src/pick.ts"]);
    const tried = Object.entries(verdicts(whole.stdout)).filter(([, verdict]) => verdict !== "skipped");
    expect(Object.fromEntries(tried)).toEqual({ "src/pick.ts:3": "killed", "src/pick.ts:14": "killed" });
  });
});
