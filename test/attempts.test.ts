import fs from "node:fs";
import path from "node:path";
import { describe, test } from "vitest";
import { changes, verdicts } from "./lines.ts";
import { Repo } from "./repo.ts";

describe.concurrent("maomao without a command", () => {
  const HALF = "export const half = (n: number) => {\n  if (n < 0) return -half(-n);\n  return Math.floor(n / 2);\n};\nexport const unused = (n: number) => n + 1;\n";
  const testOf = (body: string, from = ".") => `import { expect, test } from "vitest";\nimport { half } from "${from}/half.ts";\ntest("half", () => {\n  ${body}\n});\n`;
  const PROJECTS = `export default { test: { projects: [
    { test: { name: "unit", include: ["src/**/*.test.ts"] } },
    { test: { name: "e2e", include: ["e2e/**/*.test.ts"] } },
  ] } };\n`;
  const files = {
    "vitest.config.ts": PROJECTS,
    "src/half.ts": "export const half = (n: number) => 0;\n",
    "src/old.test.ts": testOf("expect(half(-5)).toBe(-2);"),
    "src/other.test.ts": 'import { test } from "vitest";\nimport "./half.ts";\ntest("other", () => {});\n',
    "src/broken.test.ts": testOf("expect(half(4)).toBe(5);"),
    "e2e/half.test.ts": `import fs from "node:fs";\nfs.writeFileSync(process.env.TMPDIR + "/../../e2e-ran", "");\n${testOf("expect(half(-5)).toBe(-2);", "../src")}`,
  };
  const e2eRan = (repo: Repo) => fs.existsSync(path.join(repo.tmp, "../e2e-ran"));

  test("tries what the changed tests do not notice with the others that run it", async ({ expect }) => {
    using repo = new Repo(files);
    repo.commit({ "src/half.ts": HALF, "src/half.test.ts": testOf("expect(half(4)).toBe(2);") });
    const { stdout, stderr, status } = await repo.run(["run", "--json", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({
      "src/half.ts:1": "skipped",
      "src/half.ts:2": "killed",
      "src/half.ts:3": "killed",
      "src/half.ts:4": "skipped",
      "src/half.ts:5": "survived",
    });
    expect(changes(stdout)).toMatchObject({ "2: < -> <=": "survived", "2: < -> !=": "killed", "2: n < 0 -> false": "killed", "2: -half(-n) -> half(-n)": "killed" });
    const { lines } = JSON.parse(stdout) as { lines: { line: number; uncovered?: true; failed?: { file: string }[] }[] };
    expect(lines.find(({ line }) => line === 2)!.failed).toMatchObject([{ file: "src/old.test.ts" }]);
    expect(lines.filter(({ uncovered }) => uncovered).map(({ line }) => line)).toEqual([]);
    expect(stderr).toContain("left out, failing without a change: src/broken.test.ts");
    expect(e2eRan(repo)).toBe(false);
    expect(status).toBe(1);
  });

  test("tries given lines with the tests that import the file", async ({ expect }) => {
    using repo = new Repo(files);
    repo.write({ "src/half.ts": HALF });
    const { stdout } = await repo.run(["run", "--json", "src/half.ts:2-5"]);
    expect(verdicts(stdout)).toMatchObject({ "src/half.ts:2": "killed", "src/half.ts:3": "killed", "src/half.ts:5": "survived" });
    expect(e2eRan(repo)).toBe(false);
    const text = await repo.run(["run", "src/half.ts:5", "--sub", "1", "--to", "2"]);
    expect(text.stdout).toMatch(/^ ✗ src\/half\.ts:5 .*\n     with `1` replaced by `2` \[\w+\] \(no test runs it\)\n/);
  });

  test("says which of the lines inside a function no test that imports the file runs", async ({ expect }) => {
    // With a runner of their own, the tests cannot try one change after another at once.
    const own = { "vitest.config.ts": 'export default { test: { runner: "./runner.ts" } };\n', "runner.ts": 'export { TestRunner as default } from "vitest";\n' };
    const source = "export const f = (n: number) => {\n  if (n > 100) {\n    return 0;\n  }\n  return n;\n};\nexport function g(n: number) {\n  const m = n + 1;\n  return m;\n}\n";
    const tested = 'import { expect, test } from "vitest";\nimport { f } from "./d.ts";\ntest("f", () => {\n  expect(f(1)).toBe(1);\n});\n';
    using repo = new Repo({ ...own, "src/d.ts": source, "src/d.test.ts": tested });
    const { stdout, stderr } = await repo.run(["run", "--json", "--whole-lines", "src/d.ts:3,5,8"]);
    expect(stderr).toContain("running the 1 test file(s) that import src/d.ts");
    const { lines } = JSON.parse(stdout) as { lines: { line: number; verdict: string; uncovered?: true }[] };
    expect(lines.map(({ line, verdict, uncovered }) => [line, verdict, uncovered ?? false])).toEqual([[3, "survived", true], [5, "killed", false], [8, "survived", true]]);
  });

  // It runs 16 test files many times, which takes far longer while other tests run.
  test("finds each test that imports the file, whichever copy looks for it", { timeout: 180_000 }, async ({ expect }) => {
    const all = Array.from({ length: 16 }, (_, at) => at + 1);
    const testOfOne = (at: number) => [`src/${"abcd"[at % 4]}/${at}/one.test.ts`, `import { expect, test } from "vitest";\nimport { n${at} } from "../../many.ts";\ntest("is", () => {\n  expect(n${at}).toBe(${at});\n});\n`];
    const many = all.map((at) => `export const n${at} = ${at};\n`).join("");
    using repo = new Repo({ "src/many.ts": many, ...Object.fromEntries(all.map(testOfOne)) });
    const { stdout } = await repo.run(["run", "--json", "--whole-lines", "--concurrency", "2", "src/many.ts:1-16"]);
    expect(verdicts(stdout)).toEqual(Object.fromEntries(all.map((at) => [`src/many.ts:${at}`, "killed"])));
  });

  test("says so when it cannot pick the tests", async ({ expect }) => {
    using repo = new Repo({ "a.go": "package a\n\nvar x = 1\n" });
    const { stderr, status } = await repo.run(["run", "a.go:3"]);
    expect(stderr).toContain("cannot tell which tests run a.go; name a command after --");
    expect(status).toBe(2);
  });

  test("leaves the others out when they would take longer than the budget", async ({ expect }) => {
    // The other tests take far longer than the budget by themselves, and those of the change far less.
    const slow = files["src/old.test.ts"].replace("  expect", "  await new Promise((resolve) => setTimeout(resolve, 60_000));\n  expect").replace("() =>", "async () =>").replace("});", "}, 90_000);");
    using repo = new Repo({ ...files, "src/old.test.ts": slow });
    repo.commit({ "src/half.ts": HALF, "src/half.test.ts": testOf("expect(half(4)).toBe(2);") });
    const { stdout, stderr } = await repo.run(["run", "--whole-lines", "--json", "--budget", "8", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toMatchObject({ "src/half.ts:2": "survived", "src/half.ts:3": "killed" });
    expect(stderr).toContain("not tried with the other tests that use them, over the budget of 8s");
  });

  test("counts the time until the runs in what is over the budget, and in the shards that it names", async ({ expect }) => {
    // What no test can try with the others takes a run each, after the tests of the change ran once.
    const unused = Array.from({ length: 16 }, (_, index) => `export const unused${index} = ${index};\n`).join("");
    const waits = 'import { beforeAll } from "vitest";\nbeforeAll(() => new Promise((resolve) => setTimeout(resolve, 2000)));\n';
    using repo = new Repo({ "src/half.ts": files["src/half.ts"] });
    repo.commit({ "src/half.ts": `export const half = (n: number) => Math.floor(n / 2);\n${unused}`, "src/half.test.ts": waits + testOf("expect(half(4)).toBe(2);") });
    const { status, stderr } = await repo.run(["run", "--whole-lines", "--budget", "6", "--commit", "HEAD"]);
    expect(stderr).toMatch(/17 line\(s\), about ([89]|\d\d+)s in all, over the budget of 6s; /);
    // Not the only one, which is the run that it refused. With many of them, the first is --shard 1/17.
    expect(stderr).not.toMatch(/--shard 1\/1\b/);
    expect(status).toBe(2);
  });

  test("says how long it would take in all with every test that imports the file", async ({ expect }) => {
    const own = { "vitest.config.ts": 'export default { test: { runner: "./runner.ts" } };\n', "runner.ts": 'export { TestRunner as default } from "vitest";\n' };
    const source = "export const f = (n: number) => {\n  const a = n + 1;\n  const b = a + 1;\n  const c = b + 1;\n  const d = c + 1;\n  return d;\n};\n";
    const tested = 'import { beforeAll, expect, test } from "vitest";\nimport { f } from "./d.ts";\nbeforeAll(() => new Promise((resolve) => setTimeout(resolve, 2000)));\ntest("f", () => {\n  expect(f(1)).toBe(5);\n});\n';
    using repo = new Repo({ ...own, "src/d.ts": source, "src/d.test.ts": tested });
    const { status, stderr } = await repo.run(["run", "--whole-lines", "--budget", "6", "src/d.ts:2-6"]);
    // It names no time when the tests did not end within the budget.
    expect(stderr).toMatch(/5 line\(s\) with every test that imports src\/d\.ts, (about ([89]|\d\d+)s in all, )?over the budget of 6s; name a command that tests them after --, or raise it\n/);
    expect(status).toBe(2);
  });
});

test.concurrent("tries in several copies at once, and in one when the command fails in several", async ({ expect }) => {
  using repo = new Repo({ "a.js": "export const a = 1;\nexport const b = 2;\nexport const c = 3;\n" });
  // A run says that it is there, waits, and counts the runs that are. Told to meet, the first three runs of a
  // script, which are in three copies at once, first wait until another one is there, or for 30 seconds.
  const wait = (name: string) => `fs.appendFileSync(dir + "-runs-${name}", "x");
const run = fs.statSync(dir + "-runs-${name}").size;
for (const since = Date.now(); process.env.MEET && run <= 3 && fs.readdirSync(dir).length < 2 && Date.now() - since < 30_000; ) await new Promise((resolve) => setTimeout(resolve, 10));
await new Promise((resolve) => setTimeout(resolve, 300));`;
  const count = (name: string) => `import fs from "node:fs";\nconst dir = process.env.TMPDIR + "/../../running";\nfs.mkdirSync(dir, { recursive: true });\nconst mine = dir + "/" + process.pid;\nfs.writeFileSync(mine, "");\n${wait(name)}\nconst n = fs.readdirSync(dir).length;\nfs.appendFileSync(dir + "-most", n + "\\n");\nfs.rmSync(mine);\nconst m = await import("./a.js");\n`;
  repo.commit({ "check.mjs": `${count("check")}process.exit(m.a === 1 && m.b === 2 ? 0 : 1);\n`, "alone.mjs": `${count("alone")}process.exit(n === 1 && m.a === 1 ? 0 : 1);\n` });
  const meet = { MEET: "1" };
  const most = () => {
    const file = path.join(repo.tmp, "../running-most");
    const found = Math.max(...fs.readFileSync(file, "utf8").trim().split("\n").map(Number));
    fs.rmSync(file);
    return found;
  };
  const several = await repo.run(["run", "--json", "--whole-lines", "--concurrency", "3", "a.js:1-3", "--", "node", "check.mjs"], undefined, meet);
  expect(verdicts(several.stdout)).toEqual({ "a.js:1": "killed", "a.js:2": "killed", "a.js:3": "survived" });
  expect(most()).toBeGreaterThan(1);
  await repo.run(["run", "--whole-lines", "a.js:1-3", "--", "node", "check.mjs"]);
  expect(most()).toBe(1);
  const alone = await repo.run(["run", "--json", "--whole-lines", "--concurrency", "3", "a.js:1-3", "--", "node", "alone.mjs"], undefined, meet);
  expect(verdicts(alone.stdout)).toEqual({ "a.js:1": "killed", "a.js:2": "survived", "a.js:3": "survived" });
  expect(alone.stderr).toContain("the command fails in several copies at once, so one at a time");
});

describe.concurrent("tests that get in each other's way in several copies", () => {
  // Fails while another copy runs it, as a server on a fixed port does, once it ran more than `after` times.
  // The next two runs are in two copies at once: the one that comes first goes on until another one came, or for
  // 30 seconds. One does not count when its failure has another reason: the first line is gone, or the file is
  // one that holds all changes, which is given up when it fails.
  const holds = (after: number) => `import fs from "node:fs";
import { test } from "vitest";
test("holds", { timeout: 40_000 }, async () => {
  const [lock, runs, met] = ["lock", "runs", "met"].map((name) => process.env.TMPDIR + "/../../" + name);
  fs.appendFileSync(runs, "x");
  const run = fs.statSync(runs).size;
  if (run <= ${after}) return;
  try {
    fs.closeSync(fs.openSync(lock, "wx"));
  } catch (error) {
    if (fs.readFileSync("src/a.ts", "utf8").startsWith("export const used =")) fs.writeFileSync(met, "");
    throw error;
  }
  for (const since = Date.now(); run <= ${after + 2} && !fs.existsSync(met) && Date.now() - since < 30_000; ) await new Promise((resolve) => setTimeout(resolve, 10));
  fs.rmSync(lock);
});
`;
  const lines = ["export const used = 1;", ...Array.from({ length: 6 }, (_, at) => `export const unused${at} = ${at};`), ""];
  const files = {
    "src/a.ts": lines.join("\n"),
    "src/a.test.ts": `import { expect, test } from "vitest";\nimport { used } from "./a.ts";\ntest("is", () => {\n  expect(used).toBe(1);\n});\n`,
  };

  test("gives each copy a temporary directory of its own", async ({ expect }) => {
    // Another copy that has the same one deletes the file, or leaves its own there.
    const writes = `import fs from "node:fs";
import os from "node:os";
import { expect, test } from "vitest";
import "./a.ts";
test("writes", async () => {
  const file = os.tmpdir() + "/written";
  fs.writeFileSync(file, process.cwd());
  await new Promise((resolve) => setTimeout(resolve, 200));
  expect(fs.readFileSync(file, "utf8")).toBe(process.cwd());
  fs.rmSync(file);
});
`;
    using repo = new Repo({ ...files, "src/writes.test.ts": writes });
    const { stdout, stderr } = await repo.run(["run", "--json", "--whole-lines", "--concurrency", "2", "src/a.ts:1-7", "--", "vitest", "run"]);
    const unused = Object.fromEntries([2, 3, 4, 5, 6, 7].map((line) => [`src/a.ts:${line}`, "survived"]));
    expect(verdicts(stdout)).toEqual({ "src/a.ts:1": "killed", ...unused });
    expect(stderr).not.toContain("one at a time");
    expect(await repo.left()).toEqual([]);
  });

  // The first two runs are without a change.
  test.for([["from the start", 0], ["later", 2]] as const)("does not take that for noticing a change, %s", async ([, after], { expect }) => {
    // With a runner of their own, the tests cannot try one change after another at once.
    const own = { "vitest.config.ts": 'export default { test: { runner: "./runner.ts" } };\n', "runner.ts": 'export { TestRunner as default } from "vitest";\n' };
    using repo = new Repo({ ...files, ...own, "src/holds.test.ts": holds(after) });
    const { stdout, stderr } = await repo.run(["run", "--json", "--whole-lines", "--concurrency", "2", "src/a.ts:1-7", "--", "vitest", "run"]);
    const unused = Object.fromEntries([2, 3, 4, 5, 6, 7].map((line) => [`src/a.ts:${line}`, "survived"]));
    expect(verdicts(stdout)).toEqual({ "src/a.ts:1": "killed", ...unused });
    expect(stderr).toContain("the command fails in several copies at once, so one at a time");
    expect(stderr).not.toContain("starting Vitest for each run");
  });
});
