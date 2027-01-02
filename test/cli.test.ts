import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { describe, test } from "vitest";
import { WORKERS } from "./lines.ts";
import { Repo } from "./repo.ts";

const IMPORTS = `import { expect, expectTypeOf, test } from "vitest";\nimport { add } from "./add.ts";\n`;
const OLD_TEST = `test("adds", () => {\n  expect(add(1, 2)).toBe(3);\n});\n`;
const base = {
  "src/add.ts": "export const add = (a: number, b: number) => a + b;\n",
  "src/add.test.ts": IMPORTS + OLD_TEST,
};
const CLAMPED = "export const add = (a: number, b: number) => Math.max(0, a + b);\n";
const PROVES = `test("clamps", () => {\n  expect(add(-1, 0)).toBe(0);\n});\n`;
const VACUOUS = `test("adds zero", () => {\n  expect(add(0, 0)).toBe(0);\n});\n`;

/** A test for each row of a table that no test declares. */
const looped = (rows: string) =>
  `const rows = [\n  [1, 2, 3],\n${rows}];\nfor (const [a, b, sum] of rows) {\n  test(\`\${a} and \${b}\`, () => {\n    expect(add(a, b)).toBe(sum);\n  });\n}\n`;
const each = (rows: string) =>
  `test.each([\n  [1, 2, 3],\n${rows}])("%i and %i", (a, b, sum) => {\n  expect(add(a, b)).toBe(sum);\n});\n`;

type Json = { tests: { file: string; line: number; name: string; added: boolean; verdict: string; reason: string }[] };
const verdicts = (stdout: string) =>
  Object.fromEntries((JSON.parse(stdout) as Json).tests.map((t) => [t.name, t.verdict]));

describe.concurrent("maomao tests", () => {
  test("passes when each added test fails without the change, and never touches the checkout", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES });
    const file = path.join(repo.dir, "src/add.ts");
    const before = fs.statSync(file).mtimeMs;

    const { child, result } = repo.start(["tests", "--commit", "HEAD"]);
    const seen = new Set<string>();
    while (child.exitCode === null) {
      seen.add(repo.read("src/add.ts"));
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    const { status, stdout, stderr } = await result;
    expect([...seen]).toEqual([CLAMPED]);
    expect(await repo.left()).toEqual([]);

    expect(stderr).toContain("src/add.ts");
    expect(stdout).toContain("src/add.test.ts:6 clamps");
    expect(stdout).toContain("expected -1 to be");
    expect(stdout).not.toContain(" adds");
    expect(status).toBe(0);
    expect(repo.git("status", "--porcelain")).toBe("");
    expect(fs.statSync(file).mtimeMs).toBe(before);
  });

  test("fails and names an added test that passes without the change", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES + VACUOUS });

    const text = await repo.run(["tests", "--commit", "HEAD"]);
    expect(text.stdout).toContain("src/add.test.ts:9 adds zero");
    expect(text.status).toBe(1);

    const json = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(json.stdout)).toEqual({ clamps: "proved", "adds zero": "unproved" });
    expect(json.status).toBe(1);
  });

  test("judges each row that the change adds to a table", async ({ expect }) => {
    for (const table of [looped, each]) {
      using repo = new Repo({ ...base, "src/add.test.ts": IMPORTS + table("") });
      repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + table("  [-1, 0, 0],\n  [0, 0, 0],\n") });
      const json = await repo.run(["tests", "--json", "--commit", "HEAD"]);
      expect(verdicts(json.stdout)).toEqual({ "-1 and 0": "proved", "0 and 0": "unproved" });
      expect(json.status).toBe(1);
      const text = await repo.run(["tests", "--commit", "HEAD"]);
      expect(text.stdout).toContain("2 added: 1 fail without the change, 1 pass\n");
    }
  });

  test("judges a test that the change edits, and passes when it proves nothing", async ({ expect }) => {
    using repo = new Repo(base);
    const edited = (more: string) => IMPORTS + OLD_TEST.replace("});", `  ${more}\n});`) + VACUOUS.replace("adds zero", "is old");
    repo.commit({ "src/add.test.ts": IMPORTS + OLD_TEST + VACUOUS.replace("adds zero", "is old") });
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": edited("expect(add(-1, 0)).toBe(0);") });
    const proved = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect((JSON.parse(proved.stdout) as Json).tests).toMatchObject([{ name: "adds", added: false, verdict: "proved" }]);
    expect(proved.status).toBe(0);

    repo.commit({ "src/add.ts": base["src/add.ts"], "src/add.test.ts": edited("expect(add(0, 0)).toBe(0);") });
    const unproved = await repo.run(["tests", "--commit", "HEAD"]);
    expect(unproved.stdout).toBe(" ✗ src/add.test.ts:3 adds (edited)\n     passes without the change\n\n1 edited: 0 fail without the change, 1 pass\n");
    expect(unproved.status).toBe(0);
  });

  test("takes a test from before for edited when the change adds the line it is declared on", async ({ expect }) => {
    const inline = (rows: string) => `test.each([${rows}])("inline %i", (n) => {\n  expect(add(n, 0)).toBe(Math.max(0, n));\n});\n`;
    using repo = new Repo({ ...base, "src/add.test.ts": IMPORTS + OLD_TEST + inline("1, 2") });
    const tests = OLD_TEST.replace("() =>", "async () =>") + inline("1, 2, -1") + PROVES;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + tests });
    const touched = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect((JSON.parse(touched.stdout) as Json).tests).toMatchObject([
      { name: "adds", added: false, verdict: "unproved" },
      { name: "inline -1", added: true, verdict: "proved" },
      { name: "clamps", added: true, verdict: "proved" },
    ]);
    expect(touched.status).toBe(0);

    const inSuite = `import { describe } from "vitest";\ndescribe("add", () => {\n${tests.replace(/^(?=.)/gm, "  ")}});\n`;
    repo.commit({ "src/add.ts": CLAMPED.replace("a + b", "b + a"), "src/add.test.ts": IMPORTS + inSuite });
    const moved = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect((JSON.parse(moved.stdout) as Json).tests.map(({ name, added, verdict }) => [name, added, verdict])).toEqual(
      ["adds", "inline 1", "inline 2", "inline -1", "clamps"].map((name) => [`add ${name}`, false, "unproved"]),
    );
    expect(moved.status).toBe(0);
  });

  test("counts a test that fails without the change for what it reads from its file", async ({ expect }) => {
    const reads = (rows: string) => `${IMPORTS}const rows = [[1, 2, 3]${rows}];\ntest("adds each", () => {\n  for (const [a, b, sum] of rows) expect(add(a, b)).toBe(sum);\n});\n`;
    using repo = new Repo({ ...base, "src/add.test.ts": reads("") });
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": reads(", [-1, 0, 0]") });
    const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect((JSON.parse(stdout) as Json).tests).toMatchObject([{ name: "adds each", added: false, verdict: "proved" }]);

    repo.commit({ "src/add.ts": base["src/add.ts"], "src/add.test.ts": reads(", [0, 0, 0]") });
    const none = await repo.run(["tests", "--commit", "HEAD"]);
    expect(none.stdout).toBe("HEAD has no added test here, and no test of src/add.test.ts fails without the change\n");
    expect(none.status).toBe(0);
  });

  test("is inconclusive when a test fails only sometimes without the change", async ({ expect }) => {
    using repo = new Repo(base);
    const runs = JSON.stringify(path.join(repo.dir, ".git/runs"));
    const odd = `import fs from "node:fs";\ntest("fails in every other run", () => {\n  if (add(-1, 0) === 0) return;\n  fs.appendFileSync(${runs}, "x");\n  expect(fs.statSync(${runs}).size % 2).toBe(0);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES + odd });
    const { stdout, status } = await repo.run(["tests", "--commit", "HEAD"]);
    expect(stdout).toContain(" ✓ src/add.test.ts:6 clamps\n");
    expect(stdout).toContain(" ? src/add.test.ts:10 fails in every other run\n     fails only sometimes without the change\n");
    expect(stdout).toContain("2 added: 1 fail without the change, 0 pass, 1 not judged\n");
    expect(status).toBe(0);
  });

  test("runs the tests with the change and without it at the same time", async ({ expect }) => {
    using repo = new Repo(base);
    const directory = JSON.stringify(path.join(repo.dir, ".git"));
    const meets = `import fs from "node:fs";\ntest("meets the other run", async () => {\n  const [own, other] = add(-1, 0) === 0 ? ["with", "without"] : ["without", "with"];\n  fs.writeFileSync(${directory} + "/" + own, "");\n  for (let left = 200; left > 0 && !fs.existsSync(${directory} + "/" + other); left--) await new Promise((resolve) => setTimeout(resolve, 20));\n  expect(fs.existsSync(${directory} + "/" + other)).toBe(true);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES + meets });
    const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved", "meets the other run": WORKERS > 1 ? "unproved" : "broken" });
  });

  test("judges tests that fail while the other run needs the same", async ({ expect }) => {
    using repo = new Repo(base);
    const lock = JSON.stringify(path.join(repo.dir, ".git/lock"));
    const hold = `import fs from "node:fs";\nconst hold = async () => {\n  fs.mkdirSync(${lock});\n  await new Promise((resolve) => setTimeout(resolve, 700));\n  fs.rmdirSync(${lock});\n};\n`;
    const held = (name: string, a: number) => `test("${name}", async () => {\n  await hold();\n  expect(add(${a}, 0)).toBe(0);\n});\n`;
    const inSuite = `import { beforeAll, describe } from "vitest";\ndescribe("locked", () => {\n  beforeAll(hold);\n  ${PROVES.replaceAll("\n", "\n  ").trim()}\n});\n`;
    repo.commit({
      "src/add.ts": CLAMPED,
      "src/add.test.ts": hold + IMPORTS + OLD_TEST + held("clamps", -1) + held("adds zero", 0) + inSuite,
    });
    const { stdout, status } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved", "adds zero": "unproved", "locked clamps": "proved" });
    expect(status).toBe(1);
  });

  test("is inconclusive when the test file does not load without the change", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({
      "src/sub.ts": "export const sub = (a: number, b: number) => a - b;\n",
      "src/sub.test.ts": `import { expect, test } from "vitest";\nimport { sub } from "./sub.ts";\ntest("subtracts", () => {\n  expect(sub(2, 1)).toBe(1);\n});\n`,
    });
    const log = path.join(repo.dir, ".git/log.jsonl");
    const { status, stdout } = await repo.run(["tests", "--json", "--log", log, "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ subtracts: "inconclusive" });
    expect(stdout).toContain("./sub.ts");
    expect(JSON.parse(fs.readFileSync(log, "utf8")).tests).toMatchObject([{ reason: expect.stringContaining("./sub.ts") }]);
    expect(status).toBe(0);
    expect(repo.git("status", "--porcelain")).toBe("");
  });

  test("judges a test file from before with the files the change adds in place when it does not load without them", async ({ expect }) => {
    using repo = new Repo(base);
    const runs = JSON.stringify(path.join(repo.dir, ".git/runs"));
    const imports = `import fs from "node:fs";\nimport { LIMIT } from "./limit.ts";\n`;
    const limit = `test("has a limit", () => {\n  expect(LIMIT).toBe(5);\n});\n`;
    const second = `test("fails in the second run", () => {\n  fs.appendFileSync(${runs}, "x");\n  expect(fs.statSync(${runs}).size).not.toBe(2);\n});\n`;
    repo.commit({
      "src/limit.ts": "export const LIMIT = 5;\n",
      "src/add.ts": CLAMPED,
      "src/add.test.ts": imports + IMPORTS + OLD_TEST + PROVES + limit + second,
      "src/limit.test.ts": imports + IMPORTS + limit.replace("has", "is"),
    });
    const { status, stdout, stderr } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved", "has a limit": "inconclusive", "fails in the second run": "inconclusive", "is a limit": "inconclusive" });
    const { tests } = JSON.parse(stdout) as Json;
    expect(tests.find(({ name }) => name === "clamps")!.reason).toContain("expected -1 to be");
    expect(tests.find(({ name }) => name === "has a limit")!.reason).toContain("./limit.ts");
    expect(tests.find(({ name }) => name === "fails in the second run")!.reason).toContain("only sometimes");
    expect(stderr).toContain("running src/add.test.ts again with src/limit.ts, which it does not load without");
    expect(status).toBe(0);
  });

  test("judges the other tests when one does not end with the files the change adds in place", async ({ expect }) => {
    using repo = new Repo({ ...base, "src/count.ts": "export const count = (n: number) => {\n  while (n < 0) {}\n  return n;\n};\n" });
    repo.commit({ "src/count.test.ts": `import { count } from "./count.ts";\n${IMPORTS}` });
    repo.commit({
      "src/limit.ts": "export const LIMIT = 0;\n",
      "src/count.ts": `import { LIMIT } from "./limit.ts";\nexport const count = (n: number) => Math.max(LIMIT, n);\n`,
      "src/count.test.ts": `import { count } from "./count.ts";\nimport { LIMIT } from "./limit.ts";\n${IMPORTS}test("ends", () => {\n  expect(count(-1)).toBe(LIMIT);\n});\n`,
      "src/add.ts": CLAMPED,
      "src/add.test.ts": IMPORTS + OLD_TEST + PROVES,
    });
    const { status, stdout, stderr } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved", ends: "inconclusive" });
    expect(stderr).toContain("src/count.test.ts did not end in time that way, which says nothing about its tests");
    expect(status).toBe(0);
    expect(repo.processes()).toEqual([]);
  });

  // The loop has to compute for a while twice, which takes far longer while other tests run. It computes in 8
  // threads, so that it is over what it may compute in an eighth of the time.
  test("judges the other test files when one does not end without the change", { timeout: 180_000 }, async ({ expect }) => {
    const endless = `import { Worker } from "node:worker_threads";\nexport const count = (n: number) => {\n  for (let more = 0; n < 0 && more < 7; more++) new Worker("for (;;) {}", { eval: true });\n  while (n < 0) {}\n  return n;\n};\n`;
    using repo = new Repo({ ...base, "src/count.ts": endless });
    repo.commit({
      "src/count.ts": "export const count = (n: number) => Math.max(0, n);\n",
      "src/count.test.ts": `import { count } from "./count.ts";\n${IMPORTS}test("ends", () => {\n  expect(count(-1)).toBe(0);\n});\n`,
      "src/add.ts": CLAMPED,
      "src/add.test.ts": IMPORTS + OLD_TEST + PROVES,
    });
    const { status, stdout, stderr } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved", ends: "inconclusive" });
    const { tests } = JSON.parse(stdout) as Json;
    expect(tests.find(({ name }) => name === "ends")!.reason).toBe("src/count.test.ts did not end in time without the change");
    expect(stderr).toContain("they do not end that way, so one file after another");
    expect(status).toBe(0);
    expect(repo.processes()).toEqual([]);
  });

  test("says once for a file how many of its tests it could not judge", async ({ expect }) => {
    using repo = new Repo(base);
    const sub = `import { expect, test } from "vitest";\nimport { sub } from "./sub.ts";\ntest.each([1, 2, 3])("subtracts %i", (n) => {\n  expect(sub(n, n)).toBe(0);\n});\n`;
    repo.commit({
      "src/add.ts": CLAMPED,
      "src/add.test.ts": IMPORTS + OLD_TEST + PROVES,
      "src/sub.ts": "export const sub = (a: number, b: number) => a - b;\n",
      "src/sub.test.ts": sub,
    });
    const { stdout, status } = await repo.run(["tests", "--commit", "HEAD"]);
    expect(stdout.match(/src\/sub\.test\.ts.*/)?.[0]).toBe("src/sub.test.ts 3 test(s)");
    expect(stdout.match(/Cannot find module/g)).toHaveLength(1);
    expect(stdout).toContain("4 added: 1 fail without the change, 0 pass, 3 not judged");
    expect(stdout).toContain("`maomao run` tells what it notices");
    expect(status).toBe(0);
  });

  test("judges each test when the config stops at the first failure", async ({ expect }) => {
    using repo = new Repo({ ...base, "vitest.config.ts": "export default { test: { bail: 1 } };\n" });
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES + VACUOUS });
    const { stdout, status } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved", "adds zero": "unproved" });
    expect(status).toBe(1);

    const chosen = await repo.run(["tests", "--json", "--commit", "HEAD", "--", "--bail=1"]);
    expect(verdicts(chosen.stdout)).toEqual({ clamps: "proved", "adds zero": "inconclusive" });
  });

  test("does not take a type check of a test file by Vitest for its tests", async ({ expect }) => {
    const typecheck = `typecheck: { enabled: true, include: ["src/**/*.test.ts"] }`;
    const project = `projects: [{ test: { name: "unit", include: ["src/**/*.test.ts"] } }]`;
    using repo = new Repo({
      ...base,
      "tsconfig.json": `{"compilerOptions":{"strict":true,"module":"nodenext","allowImportingTsExtensions":true,"noEmit":true,"skipLibCheck":true}}\n`,
      "vitest.config.ts": `export default { test: { ${project}, ${typecheck} } };\n`,
    });
    const named = `import { describe } from "vitest";\ndescribe("src/add.test.ts", () => {\n${PROVES}});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES + named });
    const { stdout, status } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved", "src/add.test.ts clamps": "proved" });
    expect(status).toBe(0);
  });

  test("keeps the times of the files, by which a test tells whether build output is new", async ({ expect }) => {
    using repo = new Repo({ ...base, ".gitignore": "node_modules\ndist\n" });
    const checks = `import fs from "node:fs";\n${IMPORTS}test("clamps", () => {\n  expect(fs.statSync("src/add.ts").mtimeMs, "build first").toBeLessThanOrEqual(fs.statSync("dist/add.js").mtimeMs);\n  expect(add(-1, 0)).toBe(0);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": checks });
    repo.write({ "dist/add.js": "built" });
    const { stdout, status } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect((JSON.parse(stdout) as Json).tests).toMatchObject([{ verdict: "proved", reason: expect.stringContaining("expected -1 to be") }]);
    expect(status).toBe(0);
  });

  test("tells the tests their directory without a slash at the end", async ({ expect }) => {
    using repo = new Repo(base);
    const seen = path.join(repo.tmp, "seen");
    const notes = `import { writeFileSync } from "node:fs";\ntest("notes", () => {\n  writeFileSync(${JSON.stringify(seen)}, String(process.env.PWD));\n  expect(add(-1, 0)).toBe(0);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + notes });
    await repo.run(["tests", "--commit", "HEAD"]);
    expect(fs.readFileSync(seen, "utf8")).toMatch(/\/maomao-[^/]+$/);
  });

  test("does not count a test that fails with the change too", async ({ expect }) => {
    using repo = new Repo(base);
    const broken = `test("needs a server", () => {\n  expect(add(-1, 0)).toBe(7);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + broken });
    const { status, stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ "needs a server": "broken" });
    expect(status).toBe(2);

    repo.commit({ "src/add.test.ts": IMPORTS + OLD_TEST + broken + VACUOUS });
    const beside = await repo.run(["tests", "--json", "--commit", "HEAD~2..HEAD"]);
    expect(verdicts(beside.stdout)).toEqual({ "needs a server": "broken", "adds zero": "unproved" });
    expect(beside.stderr).toContain("has to fail without it");
    expect(beside.status).toBe(2);
  });

  test("counts a test as broken when a hook that fails keeps it from running", async ({ expect }) => {
    using repo = new Repo(base);
    const imports = `import { afterAll, beforeAll, describe } from "vitest";\n${IMPORTS}`;
    const hook = (body: string, when = "beforeAll") => `${when}(() => {\n  ${body}\n});\n`;
    const named = (name: string) => VACUOUS.replace("adds zero", name);
    const off = (name: string) => named(name).replace("test(", "test.skip(");
    const inSuite = `describe("database", () => {\n${hook(`throw new Error("no database");`)}${named("reads")}${off("writes")}});\n`;
    repo.commit({
      "src/add.ts": CLAMPED,
      "src/add.test.ts": IMPORTS + OLD_TEST + named("fails").replace("toBe(0)", "toBe(7)") + off("waits"),
      "src/file.test.ts": imports + hook(`throw new Error("no server");`) + named("has a server"),
      "src/suite.test.ts": imports + inSuite + PROVES,
      "src/after.test.ts": imports + hook(`throw new Error("no cleanup");`, "afterAll") + PROVES.replace("clamps", "cleans up") + off("rests"),
      "src/without.test.ts": imports + hook(`if (add(-1, 0) !== 0) throw new Error("not clamped");`) + named("needs the hook"),
    });
    const judged = async (...args: string[]) => {
      const { status, stdout } = await repo.run(["tests", "--json", "--commit", "HEAD", ...args]);
      expect(status).toBe(2);
      return Object.fromEntries((JSON.parse(stdout) as Json).tests.map(({ name, verdict, reason }) => [name, [verdict, reason]]));
    };
    expect(await judged()).toEqual({
      fails: ["broken", expect.stringContaining("expected +0 to be 7")],
      waits: ["skipped", ""],
      "has a server": ["broken", "no server"],
      "database reads": ["broken", "no database"],
      "database writes": ["skipped", ""],
      clamps: ["proved", expect.stringContaining("expected -1 to be")],
      "cleans up": ["proved", expect.stringContaining("expected -1 to be")],
      rests: ["skipped", ""],
      "needs the hook": ["inconclusive", "did not run without the change: not clamped"],
    });
    // The report of a new Vitest for each run tells only of a hook of a whole file.
    expect(await judged("--", "--reporter=dot")).toMatchObject({
      waits: ["skipped", ""],
      rests: ["skipped", ""],
      "has a server": ["broken", "no server"],
      "needs the hook": ["inconclusive", "did not run without the change: not clamped"],
    });
  });

  test("counts a type assertion as proof, and sets apart a test with any other type error", async ({ expect }) => {
    // Which rows are new is found out before the types are checked.
    const table = looped("  [2, 2, 4],\n");
    using repo = new Repo({
      ...base,
      "src/add.test.ts": IMPORTS + OLD_TEST + table,
      "tsconfig.json": JSON.stringify({
        compilerOptions: {
          target: "es2023", module: "nodenext", strict: true, skipLibCheck: true, noEmit: true,
          allowImportingTsExtensions: true, types: [],
        },
        include: ["src"],
      }),
    });
    repo.commit({
      "src/add.ts": "export const add = (a: number, b: number, _c?: string) => a + b;\n",
      "src/add.test.ts":
        IMPORTS + OLD_TEST + table +
        `test("takes a label", () => {\n  expectTypeOf(add).parameter(2).toEqualTypeOf<string | undefined>();\n});\n` +
        `test("ignores the label", () => {\n  expect(add(1, 2, "x")).toBe(3);\n});\n`,
    });
    const { status, stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ "takes a label": "proved", "ignores the label": "type-only" });
    expect(status).toBe(0);
    expect(repo.git("status", "--porcelain")).toBe("");
  });

  test("does not put a type error between two tests down to the test before it", async ({ expect }) => {
    const helped = (args: string) => `const labelled = (a: number) => add(${args});\ntest("uses the helper", () => {\n  expect(labelled(1)).toBe(1);\n});\n`;
    using repo = new Repo({
      ...base,
      "src/add.test.ts": IMPORTS + OLD_TEST + helped("a, 0"),
      "tsconfig.json": JSON.stringify({
        compilerOptions: { module: "nodenext", strict: true, skipLibCheck: true, noEmit: true, allowImportingTsExtensions: true, types: [] },
        include: ["src"],
      }),
    });
    repo.commit({
      "src/add.ts": "export const add = (a: number, b: number, _c?: string) => a + b;\n",
      "src/add.test.ts": IMPORTS + OLD_TEST + VACUOUS + helped(`a, 0, "x"`),
    });
    const { status, stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ "adds zero": "unproved" });
    expect(status).toBe(1);
  });

  test("reverts files the change deletes, adds, and renames", async ({ expect }) => {
    using repo = new Repo({ ...base, "src/old.ts": "export const old = 1;\n", "src/name.ts": "export const name = 'a';\n" });
    repo.commit({
      "src/old.ts": null,
      "src/name.ts": null,
      "src/renamed.ts": "export const name = 'a';\n",
      "src/files.test.ts": `import fs from "node:fs";\nimport { expect, test } from "vitest";\ntest("lists", () => {\n  expect(["old", "name", "renamed"].map((name) => fs.existsSync("src/" + name + ".ts"))).toEqual([false, false, true]);\n});\n`,
    });
    const { status, stdout } = await repo.run(["tests", "--commit", "HEAD"]);
    expect(stdout).toContain("expected [ true, true, false ] to deeply equal");
    expect(status).toBe(0);
    expect(repo.git("status", "--porcelain")).toBe("");
    expect(fs.readdirSync(path.join(repo.dir, "src")).sort()).toEqual([
      "add.test.ts", "add.ts", "files.test.ts", "renamed.ts",
    ]);
  });

  test("judges what is committed, whatever the checkout holds", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES });
    const draft = { "src/add.ts": "export const add = ;\n", "src/add.test.ts": "// moved\n", "src/new.ts": "" };
    repo.write(draft);
    const { status, stdout, stderr } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved" });
    expect(stderr).toContain("uncommitted changes are left out: src/add.test.ts, src/add.ts");
    expect(status).toBe(0);
    for (const [name, text] of Object.entries(draft)) expect(repo.read(name)).toBe(text);
  });

  test("stops at once and removes its copy when it is terminated", async ({ expect }) => {
    using repo = new Repo(base);
    const started = path.join(repo.dir, ".git/started");
    const slow = `import { writeFileSync } from "node:fs";\ntest("waits", async () => {\n  if (add(-1, 0) === 0) return;\n  writeFileSync(${JSON.stringify(started)}, "");\n  await new Promise((r) => setTimeout(r, 40_000));\n}, 50_000);\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + slow });
    const { child, result } = repo.start(["tests", "--commit", "HEAD"]);
    while (!fs.existsSync(started)) {
      expect(child.exitCode).toBeNull();
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
    const stopped = Date.now();
    child.kill("SIGTERM");
    expect((await result).status).toBe(143);
    expect(Date.now() - stopped).toBeLessThan(20_000);
    expect(await repo.left()).toEqual([]);
  });

  test("compares a branch with its merge base by default", async ({ expect }) => {
    using repo = new Repo(base);
    repo.git("checkout", "-q", "-b", "feature");
    repo.commit({ "src/add.ts": CLAMPED });
    repo.commit({ "src/add.test.ts": IMPORTS + OLD_TEST + PROVES });
    repo.git("checkout", "-q", "main");
    repo.commit({ "src/other.ts": "export const other = 1;\n" });
    repo.git("checkout", "-q", "feature");
    const { status, stdout, stderr } = await repo.run(["tests", "--json"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved" });
    expect(stderr).not.toContain("other.ts");
    expect(status).toBe(0);
  });

  test("judges a range from the merge base of its ends, whatever is checked out", async ({ expect }) => {
    using repo = new Repo(base);
    repo.git("checkout", "-q", "-b", "feature");
    repo.commit({ "src/add.ts": CLAMPED });
    repo.commit({ "src/add.test.ts": IMPORTS + OLD_TEST + PROVES });
    repo.git("checkout", "-q", "main");
    repo.commit({ "src/other.ts": "export const other = 1;\n" });
    const { status, stdout } = await repo.run(["tests", "--json", "--commit", "main..feature"]);
    expect(JSON.parse(stdout)).toMatchObject({ change: "main..feature", reverted: ["src/add.ts"] });
    expect(verdicts(stdout)).toEqual({ clamps: "proved" });
    expect(status).toBe(0);
  });

  test("judges a merged pull request by its merge commit", async ({ expect }) => {
    using repo = new Repo(base);
    repo.git("checkout", "-q", "-b", "feature");
    repo.commit({ "src/add.ts": CLAMPED });
    repo.commit({ "src/add.test.ts": IMPORTS + OLD_TEST + PROVES });
    repo.git("checkout", "-q", "main");
    const other = `import { expect, test } from "vitest";\nimport { other } from "./other.ts";\ntest("is one", () => {\n  expect(other).toBe(1);\n});\n`;
    repo.commit({ "src/other.ts": "export const other = 1;\n", "src/other.test.ts": other });
    repo.git("merge", "-q", "--no-ff", "-m", "merge", "feature");
    expect(repo.git("rev-list", "--parents", "-n", "1", "HEAD").split(" ")).toHaveLength(3);
    const { status, stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(JSON.parse(stdout)).toMatchObject({ reverted: ["src/add.ts"] });
    expect(verdicts(stdout)).toEqual({ clamps: "proved" });
    expect(status).toBe(0);
  });

  test("passes when there is nothing to judge", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.test.ts": IMPORTS + OLD_TEST + VACUOUS });
    const testsOnly = await repo.run(["tests", "--commit", "HEAD"]);
    expect(testsOnly.stdout).toContain("no source file");
    expect(testsOnly.status).toBe(0);

    repo.commit({ "src/add.ts": CLAMPED });
    const sourceOnly = await repo.run(["tests", "--commit", "HEAD"]);
    expect(sourceOnly.stdout).toContain("no added test");
    expect(sourceOnly.status).toBe(0);
  });

  test("says which test files Vitest runs no test of, and passes", async ({ expect }) => {
    using repo = new Repo(base);
    const spec = `${IMPORTS}test("stays above zero", () => {\n  expect(add(-2, 1)).toBe(0);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES, "src/add.spec.ts": spec });
    for (const more of [[], ["--reporter=default"]]) {
      const none = await repo.run(["tests", "--commit", "HEAD", "--", "--exclude", "src/**", ...more]);
      expect(none.stdout).toBe("Vitest runs no test of src/add.spec.ts, src/add.test.ts: its config or the arguments after -- leave them out\n");
      expect(none.status).toBe(0);
    }

    const one = await repo.run(["tests", "--json", "--commit", "HEAD", "--", "--exclude", "**/*.spec.ts"]);
    expect(verdicts(one.stdout)).toEqual({ clamps: "proved" });
    expect(one.stderr).toContain("maomao: Vitest runs no test of src/add.spec.ts: its config or the arguments after -- leave it out\n");
    expect(one.status).toBe(0);

    repo.commit({ "src/add.ts": CLAMPED.replace("a + b", "b + a"), "src/add.test.ts": `// The sum.\n${repo.read("src/add.test.ts")}` });
    const ran = await repo.run(["tests", "--commit", "HEAD"]);
    expect(ran.stdout).toBe("HEAD has no added test here, and no test of src/add.test.ts fails without the change\n");
    expect(ran.status).toBe(0);
  });

  test("reverts what --source names and keeps what --exclude names", async ({ expect }) => {
    using repo = new Repo({
      ...base,
      "src/test-helpers/limit.ts": "export const limit = -Infinity;\n",
    });
    const helper = `import { limit } from "./test-helpers/limit.ts";\n`;
    const usesHelper = `test("limits", () => {\n  expect(limit).toBe(0);\n});\n`;
    repo.commit({
      "src/add.ts": CLAMPED,
      "src/test-helpers/limit.ts": "export const limit = 0;\n",
      "src/add.test.ts": helper + IMPORTS + OLD_TEST + PROVES + usesHelper,
    });
    const plain = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(plain.stdout)).toEqual({ clamps: "proved", limits: "unproved" });
    const options = ["tests", "--json", "--source", "src/test-helpers", "--exclude", "src/add.ts", "--commit", "HEAD"];
    const swapped = await repo.run(options);
    expect(verdicts(swapped.stdout)).toEqual({ clamps: "unproved", limits: "proved" });
  });

  test("reverts mocks that have tests of their own, and not the ones that others use", async ({ expect }) => {
    const clock = (now: number) => `export const now = () => ${now};\n`;
    const clockTest = `import { expect, test } from "vitest";\nimport { now } from "./clock.ts";\n`;
    const user = `import { expect, test } from "vitest";\nimport { now } from "./mocks/clock.ts";\n`;
    using repo = new Repo({ ...base, "src/mocks/clock.ts": clock(1), "src/mocks/clock.test.ts": clockTest, "lib/mocks/clock.ts": clock(1) });
    repo.commit({
      "src/mocks/clock.ts": clock(2),
      "src/mocks/clock.test.ts": `${clockTest}test("ticks", () => {\n  expect(now()).toBe(2);\n});\n`,
      "lib/mocks/clock.ts": clock(2),
      "lib/a.test.ts": `${user}test("uses it", () => {\n  expect(now()).toBe(2);\n});\n`,
    });
    const { stdout, stderr } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ ticks: "proved", "uses it": "unproved" });
    expect(stderr).toContain("left as they are: lib/mocks/clock.ts");
  });

  test("leaves a setup file of the tests as it is", async ({ expect }) => {
    const setup = (matchers: string) => `import { expect } from "vitest";\nexpect.extend({${matchers}});\n`;
    const isZero = "\n  toBeZero: (n: number) => ({ pass: n === 0, message: () => `${n} is not zero` }),\n";
    using repo = new Repo({
      ...base,
      "vitest.config.ts": 'export default { test: { setupFiles: ["./vitest.setup.ts"] } };\n',
      "vitest.setup.ts": setup(""),
    });
    repo.commit({
      "src/add.ts": CLAMPED,
      "vitest.setup.ts": setup(isZero),
      "src/add.test.ts": IMPORTS + OLD_TEST + VACUOUS.replace("toBe(0)", "toBeZero()"),
    });
    const { stdout, stderr, status } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ "adds zero": "unproved" });
    expect(stderr).toContain("left as they are: vitest.setup.ts");
    expect(status).toBe(1);
  });

  test("names the helpers when a change has nothing else", async ({ expect }) => {
    using repo = new Repo({ ...base, "src/test-helpers/limit.ts": "export const limit = 1;\n" });
    repo.commit({ "src/test-helpers/limit.ts": "export const limit = 2;\n" });
    const { stdout, stderr, status } = await repo.run(["tests", "--commit", "HEAD"]);
    expect(stdout).toContain("changes no source file");
    expect(stderr).toContain("taken for test helpers: src/test-helpers/limit.ts; --source <pathspec> reverts them");
    expect(status).toBe(0);
  });

  test("judges an older commit as it was", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES });
    repo.commit({ "src/add.ts": null, "src/add.test.ts": `// moved\n${IMPORTS}${OLD_TEST}${PROVES}` });
    const { status, stdout } = await repo.run(["tests", "--json", "--commit", "HEAD^"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved" });
    expect(status).toBe(0);
  });

  test("says which added tests lie outside the current directory", async ({ expect }) => {
    using repo = new Repo({ ...base, "b/index.ts": "export const b = 1;\n" });
    repo.commit({
      "src/add.ts": CLAMPED,
      "src/add.test.ts": IMPORTS + OLD_TEST + PROVES,
      "b/b.test.ts": `import { expect, test } from "vitest";\nimport { add } from "../src/add.ts";\ntest("b", () => {\n  expect(add(-1, 0)).toBe(0);\n});\n`,
    });
    const { status, stdout, stderr } = await repo.run(["tests", "--json", "--commit", "HEAD"], "b");
    expect(verdicts(stdout)).toEqual({ b: "proved" });
    expect(stderr).toContain("src/add.test.ts");
    expect(status).toBe(0);
  });

  test("ignores the user's diff settings, and takes any file name", async ({ expect }) => {
    using repo = new Repo({ "src/足し算 [1].ts": base["src/add.ts"], "src/add.test.ts": "" });
    repo.git("config", "diff.noprefix", "true");
    repo.git("config", "diff.interHunkContext", "20");
    const imports = `import { expect, test } from "vitest";\nimport { add } from "./足し算 [1].ts";\n`;
    repo.commit({ "src/add.test.ts": imports + VACUOUS + "\n" });
    repo.commit({ "src/足し算 [1].ts": CLAMPED, "src/add.test.ts": `// top\n${imports}${VACUOUS}\n${PROVES}` });
    const { status, stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved" });
    expect(status).toBe(0);
    expect(repo.git("status", "--porcelain")).toBe("");
  });

  test("judges a test once across Vitest projects, and passes arguments on", async ({ expect }) => {
    const project = (name: string) => `{ test: { name: "${name}", env: { SIDE: "${name}" } } }`;
    using repo = new Repo({
      ...base,
      "vitest.config.ts": `export default { test: { projects: [${project("a")}, ${project("b")}] } };\n`,
    });
    const onlyA = `test("clamps in a", () => {\n  if (process.env.SIDE === "a") expect(add(-1, 0)).toBe(0);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + onlyA });
    const both = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect((JSON.parse(both.stdout) as Json).tests).toHaveLength(1);
    expect(verdicts(both.stdout)).toEqual({ "clamps in a": "proved" });
    const b = await repo.run(["tests", "--json", "--commit", "HEAD", "--", "--project", "b"]);
    expect(verdicts(b.stdout)).toEqual({ "clamps in a": "unproved" });
  });

  test("keeps its report apart from the one that a reporter in the arguments writes", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES + VACUOUS });
    const { stdout, status } = await repo.run(["tests", "--json", "--commit", "HEAD", "--", "--reporter=junit"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved", "adds zero": "unproved" });
    expect(status).toBe(1);
  });

  test("tells GitHub where the tests are that pass without the change", async ({ expect }) => {
    using repo = new Repo(base);
    const named = VACUOUS.replace("adds zero", "adds 100%, zero");
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES + named });
    const { stdout, status } = await repo.run(["tests", "--github", "--commit", "HEAD"]);
    expect(stdout.match(/^::.*$/gm)).toEqual(["::notice file=src/add.test.ts,line=9,title=maomao::adds 100%25, zero passes without the change"]);
    expect(stdout).toContain("2 added: 1 fail without the change, 1 pass\n");
    expect(status).toBe(1);

    const both = await repo.start(["tests", "--github", "--json", "--commit", "HEAD"]).result;
    expect(both.stderr).toContain("--github goes without --json");
    expect(both.status).toBe(2);
  });

  test("explains wrong arguments", async ({ expect }) => {
    using repo = new Repo(base);
    for (const args of [["tests", "--nope"], ["tests", "HEAD"], ["tests", "--since", "main", "--commit", "HEAD"], ["tests", "--commit", "no-such-ref"], ["tests", "--commit", "HEAD"]]) {
      const { status, stderr } = await repo.run(args);
      expect(stderr).toMatch(/^maomao: /);
      expect(status).toBe(2);
    }
  });

  test("says so when a branch has no commit in common with what it is compared with", async ({ expect }) => {
    using repo = new Repo(base);
    repo.git("checkout", "-q", "--orphan", "alone");
    repo.git("commit", "-q", "-m", "alone");
    for (const args of [["tests"], ["tests", "--commit", "main..HEAD"], ["tests", "--since", "main"], ["list", "--since", "main"]]) {
      const { status, stderr } = await repo.run(args);
      expect(stderr).toContain("maomao: main and HEAD have no commit in common here; in a shallow clone, fetch more history\n");
      expect(status).toBe(2);
    }
  });

  test("runs tests in an e2e directory only with --e2e", async ({ expect }) => {
    using repo = new Repo(base);
    const deployed = path.join(repo.dir, ".git/deployed");
    const e2e = `import { writeFileSync } from "node:fs";\nimport { expect, test } from "vitest";\nimport { add } from "../src/add.ts";\ntest("deploys", () => {\n  writeFileSync(${JSON.stringify(deployed)}, "");\n  expect(add(-1, 0)).toBe(0);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES, "e2e/deploy.test.ts": e2e });

    const plain = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(plain.stdout)).toEqual({ clamps: "proved" });
    expect(plain.stderr).toContain("e2e/deploy.test.ts");
    expect(fs.existsSync(deployed)).toBe(false);

    const all = await repo.run(["tests", "--json", "--e2e", "--commit", "HEAD"]);
    expect(verdicts(all.stdout)).toEqual({ clamps: "proved", deploys: "proved" });
    expect(fs.existsSync(deployed)).toBe(true);
  });

  test("stops when one of the test files does not load with the change", async ({ expect }) => {
    using repo = new Repo(base);
    const unloadable = `import { expect, test } from "vitest";\nimport { gone } from "not-installed";\ntest("lost", () => {\n  expect(gone).toBe(1);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES, "src/lost.test.ts": unloadable });
    const { status, stderr } = await repo.run(["tests", "--commit", "HEAD"]);
    expect(stderr).toMatch(/src\/lost\.test\.ts does not load with the change: .*not-installed/);
    expect(status).toBe(2);
  });

  test("stops with what went wrong when that keeps Vitest from running any test", async ({ expect }) => {
    using repo = new Repo({
      ...base,
      "vitest.config.ts": `export default { test: { globalSetup: "./setup.ts" } };\n`,
      "setup.ts": `export default () => {\n  throw new Error("no database");\n};\n`,
    });
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES });
    for (const args of [["tests", "--commit", "HEAD"], ["tests", "--commit", "HEAD", "--", "--reporter=default"]]) {
      const { status, stdout, stderr } = await repo.run(args);
      expect(stderr).toContain("maomao: Vitest ran no test: no database\n");
      expect(stdout).toBe("");
      expect(status).toBe(2);
    }
  });

  test("takes what a failing test throws for its message, also when that has no text for one", async ({ expect }) => {
    using repo = new Repo(base);
    const throws = `test("clamps", () => {\n  if (add(-1, 0) !== 0) throw { statusCode: 400, message: ["must not be negative"] };\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + throws });
    for (const args of [["tests", "--json", "--commit", "HEAD"], ["tests", "--json", "--commit", "HEAD", "--", "--reporter=default"]]) {
      const { status, stdout } = await repo.run(args);
      expect((JSON.parse(stdout) as Json).tests).toMatchObject([{ name: "clamps", verdict: "proved", reason: expect.stringContaining("must not be negative") }]);
      expect(status).toBe(0);
    }
  });

  test("says where it found no Vitest, before it makes a copy", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES });
    fs.rmSync(path.join(repo.dir, "node_modules"));
    // `maomao` would take a Vitest that is on the PATH.
    const dirs = (process.env.PATH ?? "").split(path.delimiter).filter((dir) => !fs.existsSync(path.join(dir, "vitest")));
    for (const args of [["tests", "--commit", "HEAD"], ["run", "--commit", "HEAD"]]) {
      const { status, stderr } = await repo.run(args, "src", { PATH: dirs.join(path.delimiter) });
      expect(stderr).toBe(
        `maomao: no node_modules/.bin/vitest in ${repo.dir}/src or above it; install the packages, or run maomao in the package that has the tests\n`,
      );
      expect(status).toBe(2);
      expect(fs.readdirSync(repo.tmp)).toEqual([]);
    }
  });

  test("uses ignored files and leaves them in place", async ({ expect }) => {
    using repo = new Repo({ ...base, ".gitignore": "node_modules\ndist\n.env\n" });
    repo.write({ "dist/built.js": "export const built = 1;\n", ".env": "A=1\n" });
    const usesBuild = `import { readFileSync } from "node:fs";\nimport { built } from "../dist/built.js";\ntest("uses the build", () => {\n  expect([built, readFileSync(".env", "utf8"), add(-1, 0)]).toEqual([1, "A=1\\n", 0]);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + usesBuild });
    const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ "uses the build": "proved" });
    expect(repo.read("dist/built.js")).toBe("export const built = 1;\n");
    expect(repo.read(".env")).toBe("A=1\n");
    expect(fs.existsSync(path.join(repo.dir, "node_modules/vitest/package.json"))).toBe(true);
  });

  test("keeps what a test writes to ignored files out of the checkout", async ({ expect }) => {
    using repo = new Repo({ ...base, ".gitignore": "node_modules\nout\n.env\n" });
    repo.write({ "out/deep/kept.txt": "kept", ".env": "A=1" });
    const writes = `import fs from "node:fs";\ntest("writes", () => {\n  for (const name of ["out/deep/kept.txt", "out/deep/new.txt", ".env"]) fs.writeFileSync(name, "written");\n  expect(add(-1, 0)).toBe(0);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + writes });
    const added = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(added.stdout)).toEqual({ writes: "proved" });
    const lines = await repo.run(["run", "--commit", "HEAD"]);
    expect(lines.stdout).toContain("1 added line(s) tried: 1 needed");
    expect(fs.readdirSync(path.join(repo.dir, "out/deep"))).toEqual(["kept.txt"]);
    expect([repo.read("out/deep/kept.txt"), repo.read(".env")]).toEqual(["kept", "A=1"]);
  });

  test("runs the tests without the change with the files they had with it", async ({ expect }) => {
    using repo = new Repo({ ...base, ".gitignore": "node_modules\nout\n" });
    repo.write({ "out/kept.txt": "kept" });
    const once = `import fs from "node:fs";\ntest("runs once", () => {\n  expect(fs.readdirSync("out")).toEqual(["kept.txt"]);\n  fs.writeFileSync("out/new.txt", "");\n  expect(add(0, 0)).toBe(0);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + once });
    const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ "runs once": "unproved" });
  });

  test("reverts a source file that an ignored directory links to", async ({ expect }) => {
    using repo = new Repo({ ...base, ".gitignore": "node_modules\nout\n" });
    fs.mkdirSync(path.join(repo.dir, "out"));
    fs.symlinkSync("../src/add.ts", path.join(repo.dir, "out/add.ts"));
    fs.symlinkSync("gone.ts", path.join(repo.dir, "out/broken.ts"));
    const imports = `import { expect, test } from "vitest";\nimport { add } from "../out/add.ts";\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/out.test.ts": imports + PROVES });
    const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ clamps: "proved" });
  });

  test("links to an ignored directory that is too large to copy, and says so", async ({ expect }) => {
    using repo = new Repo({ ...base, ".gitignore": "node_modules\ncache\nout\n" });
    repo.write({ "out/a.txt": "a", ...Object.fromEntries(Array.from({ length: 2001 }, (_, i) => [`cache/${i}`, ""])) });
    const writes = `import fs from "node:fs";\ntest("writes", () => {\n  fs.writeFileSync("cache/0", "written");\n  expect(add(-1, 0)).toBe(0);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + writes });
    const { stdout, stderr } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ writes: "proved" });
    expect(stderr).toContain("linked to, not copied, so what a test writes there stays in the checkout: cache\n");
    expect(repo.read("cache/0")).toBe("written");
  });

  test("reverts a workspace package that node_modules links to", async ({ expect }) => {
    using repo = new Repo({
      "packages/math/package.json": '{"name":"@x/math","type":"module","exports":"./add.ts"}\n',
      "packages/math/add.ts": base["src/add.ts"],
      "packages/app/package.json": '{"name":"app","type":"module"}\n',
    });
    const modules = path.join(repo.dir, "packages/app/node_modules");
    fs.mkdirSync(path.join(modules, "@x"), { recursive: true });
    fs.symlinkSync("../../../math", path.join(modules, "@x/math"));
    const imports = `import { expect, test } from "vitest";\nimport { add } from "@x/math";\n`;
    repo.commit({ "packages/math/add.ts": CLAMPED, "packages/app/add.test.ts": imports + PROVES });
    const { status, stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"], "packages/app");
    expect(verdicts(stdout)).toEqual({ clamps: "proved" });
    expect(status).toBe(0);
    expect(fs.readlinkSync(path.join(modules, "@x/math"))).toBe("../../../math");
  });

  test("starts a tool that pnpm 10 installed", async ({ expect }) => {
    using repo = new Repo(base);
    const modules = path.join(repo.dir, "node_modules");
    const vitest = fs.realpathSync(path.join(modules, "vitest"));
    fs.rmSync(modules);
    fs.mkdirSync(path.join(modules, ".pnpm/vitest@5/node_modules"), { recursive: true });
    fs.mkdirSync(path.join(modules, ".bin"));
    fs.symlinkSync(vitest, path.join(modules, ".pnpm/vitest@5/node_modules/vitest"));
    fs.symlinkSync(".pnpm/vitest@5/node_modules/vitest", path.join(modules, "vitest"));
    const script = `#!/bin/sh\nbasedir=$(dirname "$(echo "$0" | sed -e 's,\\\\,/,g')")\nexec node  "$basedir/../.pnpm/vitest@5/node_modules/vitest/vitest.mjs" "$@"\n`;
    fs.writeFileSync(path.join(modules, ".bin/vitest"), script, { mode: 0o755 });
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES });
    const { stdout, stderr } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(stderr).not.toContain("Cannot find module");
    expect(verdicts(stdout)).toEqual({ clamps: "proved" });
    const lines = await repo.run(["run", "src/add.ts:1", "--", "vitest", "run"]);
    expect(lines.stdout).toContain("1 line(s) tried");
  });

  test("reverts a workspace package whose command a test runs", { timeout: 60_000 }, async ({ expect }) => {
    using repo = new Repo({
      "package.json": '{"type":"module","devDependencies":{"vitest":"5.1.2"}}\n',
      "pnpm-workspace.yaml": "packages: [packages/*]\n",
      "packages/tool/package.json": '{"name":"tool","version":"1.0.0","type":"module","bin":"./cli.js"}\n',
      "packages/tool/cli.js": 'console.log("old");\n',
      "packages/app/package.json": '{"name":"app","type":"module","dependencies":{"tool":"workspace:*"}}\n',
    });
    fs.rmSync(path.join(repo.dir, "node_modules"));
    execFileSync("pnpm", ["install", "--prefer-offline"], { cwd: repo.dir, stdio: "ignore" });
    const bin = path.join(repo.dir, "packages/app/node_modules/.bin/tool");
    const older = `#!/bin/sh\nbasedir=$(dirname "$0")\nexec node  "$basedir/../../../tool/cli.js" "$@"\n`;
    const runsTool = `import { execFileSync } from "node:child_process";\nimport { expect, test } from "vitest";\ntest("prints", () => {\n  expect(execFileSync("node_modules/.bin/tool", { encoding: "utf8" })).toBe("new\\n");\n});\n`;
    repo.commit({ "packages/tool/cli.js": 'console.log("new");\n', "packages/app/tool.test.ts": runsTool });
    for (const script of [fs.readFileSync(bin, "utf8"), older]) {
      fs.writeFileSync(bin, script);
      const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"], "packages/app");
      expect(verdicts(stdout), script).toEqual({ prints: "proved" });
    }
  });

  test("ignores the repository Git names to a hook", async ({ expect }) => {
    using repo = new Repo(base);
    const git = path.join(repo.dir, ".git");
    const usesGit = `import { execFileSync } from "node:child_process";\ntest("asks Git", () => {\n  const dir = execFileSync("git", ["rev-parse", "--absolute-git-dir"], { encoding: "utf8" }).trim();\n  expect([dir === ${JSON.stringify(git)}, add(-1, 0)]).toEqual([false, 0]);\n});\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + usesGit });
    const env = { GIT_DIR: git, GIT_WORK_TREE: repo.dir, GIT_INDEX_FILE: path.join(git, "index") };
    const { status, stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"], ".", env);
    expect(verdicts(stdout)).toEqual({ "asks Git": "proved" });
    expect(status).toBe(0);
    expect(repo.git("symbolic-ref", "HEAD")).toBe("refs/heads/main");
    expect(repo.git("status", "--porcelain")).toBe("");
  });

  test("appends each run to the log it is given", async ({ expect }) => {
    using repo = new Repo(base);
    const log = path.join(repo.dir, ".git/new/maomao.jsonl");
    const records = () => fs.readFileSync(log, "utf8").trimEnd().split("\n").map((line) => JSON.parse(line));
    repo.git("checkout", "-q", "-b", "fix");
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES + VACUOUS });

    const { status, stderr } = await repo.run(["tests", "--log", log, "--commit", "HEAD"], "src");
    expect(stderr).toContain("one that pins what the change keeps can stay as it is");
    expect(status).toBe(1);
    expect(records()).toEqual([
      {
        at: expect.stringMatching(/^\d{4}-\d\d-\d\dT/),
        repository: path.join(repo.dir, ".git"),
        branch: "fix",
        directory: "src",
        head: repo.git("rev-parse", "HEAD"),
        exit: 1,
        ms: expect.any(Number),
        tests: [
          { file: "src/add.test.ts", name: "clamps", verdict: "proved" },
          { file: "src/add.test.ts", name: "adds zero", verdict: "unproved" },
        ],
      },
    ]);

    repo.commit({ "src/add.ts": base["src/add.ts"], "src/add.test.ts": `${IMPORTS}test("lost", () => {\n  expect(add(1, 1)).toBe(3);\n});\n` });
    expect((await repo.run(["tests", "--log", log, "--commit", "HEAD"])).status).toBe(2);
    expect(records().map((record) => [record.exit, record.directory, record.tests.length])).toEqual([[1, "src", 2], [2, "", 1]]);
  });

  test("logs a run that is stopped, and keeps its result when the log cannot be written", async ({ expect }) => {
    using repo = new Repo(base);
    const started = path.join(repo.dir, ".git/started");
    const slow = `import { writeFileSync } from "node:fs";\ntest("waits", async () => {\n  writeFileSync(${JSON.stringify(started)}, "");\n  await new Promise((r) => setTimeout(r, 40_000));\n}, 50_000);\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + slow });
    const log = path.join(repo.dir, ".git/log.jsonl");
    const { child, result } = repo.start(["tests", "--log", log, "--commit", "HEAD"]);
    while (!fs.existsSync(started)) {
      expect(child.exitCode).toBeNull();
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
    child.kill("SIGTERM");
    await result;
    expect(JSON.parse(fs.readFileSync(log, "utf8"))).toMatchObject({ exit: 143, tests: [] });

    repo.commit({ "src/add.ts": base["src/add.ts"], "src/add.test.ts": IMPORTS + OLD_TEST });
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES });
    const unwritable = await repo.run(["tests", "--log", path.join(repo.dir, "package.json/log"), "--commit", "HEAD"]);
    expect(unwritable.stderr).toContain("could not write the log");
    expect(unwritable.status).toBe(0);
  });

  test("leaves the installed packages alone when a test runs pnpm", { timeout: 60_000 }, async ({ expect }) => {
    using repo = new Repo({
      ...base,
      "package.json": '{"type":"module","scripts":{"hello":"node -v"},"devDependencies":{"vitest":"5.1.2"}}\n',
    });
    fs.rmSync(path.join(repo.dir, "node_modules"));
    execFileSync("pnpm", ["install", "--prefer-offline"], { cwd: repo.dir, stdio: "ignore" });
    const runsPnpm = `import { execSync } from "node:child_process";\n${IMPORTS}test("clamps", () => {\n  const output = execSync("pnpm run hello 2>&1", { encoding: "utf8" });\n  expect(output).toContain(process.version);\n  expect(output).not.toContain("Done in");\n  execSync("pnpm install --offline");\n  expect(add(-1, 0)).toBe(0);\n}, 30_000);\n`;
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": runsPnpm });
    const installed = () =>
      fs
        .readdirSync(path.join(repo.dir, "node_modules"), { recursive: true, encoding: "utf8" })
        .filter((name) => !/(^|\/)\.vite/.test(name))
        .map((name) => `${name} ${fs.lstatSync(path.join(repo.dir, "node_modules", name)).mtimeMs}`);
    const before = installed();

    const { stdout, status } = await repo.run(["tests", "--commit", "HEAD"]);
    expect(stdout).toContain("expected -1 to be");
    expect(status).toBe(0);
    expect(installed()).toEqual(before);
  });
});
