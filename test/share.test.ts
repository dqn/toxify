import fs from "node:fs";
import path from "node:path";
import { describe, test } from "vitest";
import { changes, verdicts, WORKERS } from "./lines.ts";
import { Repo } from "./repo.ts";

const testOf = (imports: string, body: string) => `import { expect, test } from "vitest";\n${imports}\n${body}\n`;
const numbers = Array.from({ length: 16 }, (_, index) => index + 1);
/** What gives a number for each line from the second one on, and the changes that take each from `n` instead. */
const ADDS = `export const sums = (n: number) => [\n${numbers.map((by) => `  n + ${by},\n`).join("")}];\n`;
const TAKES = ["--sub-literal", "+", "--to", "-"];
const sums = JSON.stringify(numbers.map((by) => 10 + by));
/** All of them are to be noticed apart from some. */
const noticed = (...survive: number[]) => Object.fromEntries(numbers.map((by) => [`${by + 1}: + -> -`, survive.includes(by) ? "survived" : "killed"]));
/** How many of the spans, each a line with when it started and ended, went on at the same moment. */
const atOnce = (text: string) => {
  const spans = text.trim().split("\n").map((line) => line.split(" ").map(Number) as [number, number]);
  return Math.max(...spans.map(([from]) => spans.filter(([other, until]) => other <= from && from < until).length));
};

describe.concurrent("maomao with a test file that takes long with the changes", () => {
  test("has many workers share them", async ({ expect }) => {
    using repo = new Repo({ "src/sums.ts": ADDS });
    const spans = `${repo.dir}-spans`;
    repo.write({
      "src/sums.test.ts": testOf(
        'import { appendFileSync } from "node:fs";\nimport { sums } from "./sums.ts";',
        `test("adds", async () => {
  const started = Date.now();
  await new Promise((resolve) => setTimeout(resolve, 300));
  appendFileSync(${JSON.stringify(spans)}, started + " " + Date.now() + "\\n");
  expect(sums(10)).toEqual(${sums});
});`,
      ),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/sums.ts", ...TAKES]);
    expect(changes(stdout)).toEqual(noticed());
    expect(stderr).not.toContain("making sure");
    expect(atOnce(fs.readFileSync(spans, "utf8")) > 1).toBe(WORKERS > 1);
  });

  test("does not take it for noticing one that the file fails beside itself", async ({ expect }) => {
    using repo = new Repo({ "src/sums.ts": ADDS });
    repo.write({
      "src/sums.test.ts": testOf(
        'import { mkdirSync, rmdirSync } from "node:fs";\nimport { sums } from "./sums.ts";',
        `test("adds", async () => {
  mkdirSync("lock");
  await new Promise((resolve) => setTimeout(resolve, 200));
  rmdirSync("lock");
  expect(sums(10).slice(0, 12)).toEqual(${sums}.slice(0, 12));
});`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "src/sums.ts", ...TAKES]);
    expect(changes(stdout)).toEqual(noticed(13, 14, 15, 16));
  });

  test("does not take it for noticing one that the file fails beside itself when the workers start one after another", async ({ expect }) => {
    using repo = new Repo({ "src/sums.ts": ADDS });
    const at = `${repo.dir}-at`;
    fs.mkdirSync(at);
    repo.write({
      "vitest.config.ts": `export default { test: { execArgv: ["--import", ${JSON.stringify(path.join(repo.dir, "late.mjs"))}] } };\n`,
      // Only those that load the file without a change, to see whether it passes beside itself.
      "late.mjs": `import { mkdirSync, readFileSync } from "node:fs";
const { pairs = [] } = JSON.parse(readFileSync(".git/maomao-plan.json", "utf8"));
if (pairs.length > 1 && pairs.every(([ids]) => ids.length === 0)) {
  let count = 0;
  for (;; count++) try { mkdirSync(${JSON.stringify(at)} + "/late-" + count); break; } catch {}
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, count * 400);
}
`,
      "src/sums.test.ts": testOf(
        'import { mkdirSync, rmdirSync } from "node:fs";\nimport { sums } from "./sums.ts";',
        `test("adds", async () => {
  mkdirSync("lock");
  await new Promise((resolve) => setTimeout(resolve, 200));
  rmdirSync("lock");
  expect(sums(10).slice(0, 4)).toEqual(${sums}.slice(0, 4));
});`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "src/sums.ts", ...TAKES]);
    expect(changes(stdout)).toEqual(noticed(...numbers.slice(4)));
    if (WORKERS > 1) expect(fs.readdirSync(at).length).toBeGreaterThan(1);
  });

  test("has few workers load several files beside themselves without waiting for each other", { timeout: 60_000 }, async ({ expect }) => {
    using repo = new Repo({
      "src/sums.ts": ADDS,
      "vitest.config.ts": "export default { test: { maxWorkers: 2 } };\n",
      // Each notices every fourth one, and the first file takes longer, so that the workers come to different files.
      ...Object.fromEntries(
        [0, 1, 2].map((rest) => [
          `src/by${rest}.test.ts`,
          testOf(
            'import { sums } from "./sums.ts";',
            `${rest === 0 ? "await new Promise((resolve) => setTimeout(resolve, 300));\n" : ""}const all = sums(10);\ntest("adds", () => expect(all.filter((_, at) => at % 4 === ${rest})).toEqual(${sums}.filter((_, at) => at % 4 === ${rest})));`,
          ),
        ]),
      ),
    });
    const since = performance.now();
    const { stdout, stderr } = await repo.run(["run", "--json", "src/sums.ts", ...TAKES]);
    expect(changes(stdout)).toEqual(noticed(...numbers.filter((by) => (by - 1) % 4 === 3)));
    expect(stderr).toContain("with test files that load again");
    // One that nobody comes to waits for 30 seconds.
    expect(performance.now() - since).toBeLessThan(25_000);
  });

  test("does not take it for noticing one that the file fails with once, as others run it", async ({ expect }) => {
    using repo = new Repo({ "src/sums.ts": ADDS });
    const at = `${repo.dir}-at`;
    fs.mkdirSync(at);
    repo.write({
      "src/sums.test.ts": testOf(
        'import { mkdirSync, readdirSync, rmdirSync } from "node:fs";\nimport { sums } from "./sums.ts";',
        `test("adds", async () => {
  const [change] = JSON.parse(process.env.MAOMAO_RUN ?? "[[]]")[0];
  mkdirSync(${JSON.stringify(at)} + "/by-" + process.pid);
  await new Promise((resolve) => setTimeout(resolve, 300));
  const others = readdirSync(${JSON.stringify(at)}).filter((name) => name.startsWith("by-")).length - 1;
  rmdirSync(${JSON.stringify(at)} + "/by-" + process.pid);
  // Only the first time, which is what two runs that seldom meet look like.
  if (change && others > 0) expect(() => mkdirSync(${JSON.stringify(at)} + "/met-" + change[1])).toThrow();
  expect(sums(10).slice(0, 12)).toEqual(${sums}.slice(0, 12));
});`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "src/sums.ts", ...TAKES]);
    expect(changes(stdout)).toEqual(noticed(13, 14, 15, 16));
    expect(fs.readdirSync(at).some((name) => name.startsWith("met-"))).toBe(WORKERS > 1);
  });

  test("does not take it for noticing one that the file fails to load with once, as others load it", async ({ expect }) => {
    // So many that the same workers load the file with one after another.
    const by = Array.from({ length: 2 * WORKERS + 8 }, (_, index) => index + 1);
    using repo = new Repo({ "src/sums.ts": `export const sums = (n: number) => [\n${by.map((by) => `  n + ${by},\n`).join("")}];\n` });
    const at = `${repo.dir}-at`;
    fs.mkdirSync(at);
    repo.write({
      "src/sums.test.ts": testOf(
        'import { mkdirSync } from "node:fs";\nimport { sums } from "./sums.ts";',
        `const all = sums(10);
const [change] = JSON.parse(process.env.MAOMAO_RUN ?? "[[]]")[0];
const meets = () => {
  try {
    mkdirSync(${JSON.stringify(at)} + "/met-" + change[1]);
    return true;
  } catch {
    return false;
  }
};
if (change && meets()) throw new Error("in the way");
test("adds", () => expect(all.slice(0, 12)).toEqual(${JSON.stringify(by.slice(0, 12).map((by) => 10 + by))}));`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "src/sums.ts", ...TAKES]);
    expect(changes(stdout)).toEqual(Object.fromEntries(by.map((by) => [`${by + 1}: + -> -`, by > 12 ? "survived" : "killed"])));
  });

  test("loads a file that takes long with several of them on at once", { timeout: 60_000 }, async ({ expect }) => {
    // Each in a statement of its own, as those in the same one cannot be on at once.
    const adds = `export const sums = (n: number) => {\n${numbers.map((by) => `  const by${by} = n + ${by};\n`).join("")}  return [${numbers.map((by) => `by${by}`).join(", ")}];\n};\n`;
    for (const seen of [[], [16]]) {
      using repo = new Repo({ "src/sums.ts": adds });
      const loads = `${repo.dir}-loads`;
      const checks = (by: number[]) => by.map((by) => `expect(all[${by - 1}]).toBe(${10 + by});`).join(" ");
      repo.write({
        "src/quick.test.ts": testOf('import { sums } from "./sums.ts";\nconst all = sums(10);', `test("adds some", () => { ${checks(numbers.slice(0, 8))} });`),
        "src/slow.test.ts": testOf(
          'import { appendFileSync } from "node:fs";\nimport { sums } from "./sums.ts";\nconst all = sums(10);',
          `appendFileSync(${JSON.stringify(loads)}, "x");\ntest("waits", async () => {\n  await new Promise((resolve) => setTimeout(resolve, 1100));\n  ${checks(seen)}\n});`,
        ),
      });
      const { stdout } = await repo.run(["run", "--json", "src/sums.ts", ...TAKES]);
      expect(changes(stdout)).toEqual(noticed(...numbers.slice(8).filter((by) => !seen.includes(by))));
      // Once without a change, and once with all eight that the other file does not notice.
      if (seen.length === 0) expect(fs.readFileSync(loads, "utf8").length).toBeLessThan(8);
    }
  });

  test("goes on in another worker after one that spoils what follows", async ({ expect }) => {
    using repo = new Repo({
      "src/sums.ts": ADDS,
      "src/seen.ts": "const seen = new Set<number>();\nexport const see = (n: number) => {\n  seen.add(n + 0);\n  return seen.size;\n};\n",
    });
    const loads = `${repo.dir}-loads`;
    repo.write({
      "src/sums.test.ts": testOf(
        'import { appendFileSync } from "node:fs";\nimport { see } from "./seen.ts";\nimport { sums } from "./sums.ts";',
        `appendFileSync(${JSON.stringify(loads)}, "x");
test("sees one", () => expect(see(1)).toBe(1));
test("adds", () => expect(sums(10)).toEqual(${sums}));`,
      ),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/seen.ts:3", "src/sums.ts", ...TAKES, "--sub-literal", "n + 0", "--to", "n + 9"]);
    expect(changes(stdout)).toMatchObject({ ...noticed(), "3: n + 0 -> n + 9": "survived" });
    expect(stderr).not.toContain("by themselves");
    expect(fs.readFileSync(loads, "utf8").length).toBeLessThan(10);
  });
});

describe.concurrent("maomao with changes that cannot be turned on where they are", () => {
  const files = {
    "src/one.ts": "export const one = 1;\nexport const other = 2;\n",
    "src/sum.ts": 'import { one } from "./one.ts";\nimport "./other.ts";\nexport class Sum {\n  from = one;\n  unused = 3;\n  of(n: number) {\n    return this.from + n;\n  }\n}\n',
    "src/other.ts": "export const other = 1;\n",
  };
  const removed = { "src/sum.ts:1": "killed", "src/sum.ts:2": "survived", "src/sum.ts:4": "killed", "src/sum.ts:5": "survived" };

  test("loads the file with each of them in the same workers", async ({ expect }) => {
    const sums = testOf('import { Sum } from "./sum.ts";', 'test("adds", () => expect(new Sum().of(2)).toBe(3));');
    const dynamic = testOf("", 'test("adds", async () => expect(new (await import("./sum.ts")).Sum().of(2)).toBe(3));');
    for (const text of [sums, dynamic]) {
      using repo = new Repo({ ...files, "src/sum.test.ts": text });
      const { stdout, stderr } = await repo.run(["run", "--json", "--whole-lines", "src/sum.ts:1-5"]);
      expect(verdicts(stdout)).toMatchObject(removed);
      expect(stderr).not.toContain("by themselves");
    }
  });

  test("tries them by themselves where another process loads the file", async ({ expect }) => {
    using repo = new Repo({
      ...files,
      "src/main.ts": 'import { Sum } from "./sum.ts";\nconsole.log(new Sum().of(2));\n',
      "src/sum.test.ts": testOf('import { execFileSync } from "node:child_process";', 'test("prints", () => expect(String(execFileSync(process.execPath, ["src/main.ts"]))).toBe("3\\n"));'),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "--whole-lines", "src/sum.ts:1-5", "--", "vitest", "run"]);
    expect(verdicts(stdout)).toMatchObject(removed);
    expect(stderr).toContain("by themselves");
  });
});

describe.concurrent("maomao with tests that start processes", () => {
  const STEPS = 'for (const [at, name] of ["a", "b"].entries()) console.log(name + at);\n';
  const processes = (wait: number) => testOf(
    'import { execFile } from "node:child_process";\nimport { promisify } from "node:util";',
    `const run = async () => (await promisify(execFile)(process.execPath, ["src/main.ts"])).stdout.trim();
test("says both", async () => {
  await new Promise((resolve) => setTimeout(resolve, ${wait}));
  expect(await run()).toBe("a0\\nb1");
});`,
  );

  test("sees what a process reaches that takes a while to tell", { timeout: 120_000 }, async ({ expect }) => {
    using repo = new Repo({ "src/main.ts": "" });
    repo.commit({
      "slow.mjs": `import fs from "node:fs";
fs.appendFileSync = (file, text) => {
  const to = fs.openSync(file, "a");
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 500);
  fs.writeSync(to, text);
  fs.closeSync(to);
};
`,
      "src/main.ts": STEPS,
      "src/main.test.ts": processes(1100).replace('["src/main.ts"]', '["--import", "./slow.mjs", "src/main.ts"]'),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "--whole-lines", "--commit", "HEAD", "--exclude", "slow.mjs"]);
    expect(stderr.includes("over many workers")).toBe(WORKERS > 1);
    expect(verdicts(stdout)).toEqual({ "src/main.ts:1": "killed" });
  });

  test("spreads only those that take long, and keeps what the others said", { timeout: 120_000 }, async ({ expect }) => {
    for (const wait of [1100, 0]) {
      using repo = new Repo({ "src/main.ts": "" });
      const runs = `${repo.dir}-runs`;
      repo.commit({
        "src/main.ts": STEPS,
        "src/main.test.ts": processes(wait),
        // One that writes to the repository does not keep the others from sharing anything.
        "src/other.test.ts": testOf('import { appendFileSync } from "node:fs";', `test("is", () => {\n  appendFileSync(${JSON.stringify(runs)}, "x");\n  appendFileSync("written.txt", "x");\n});`),
      });
      const { stdout, stderr } = await repo.run(["run", "--json", "--whole-lines", "--commit", "HEAD"]);
      expect(verdicts(stdout)).toEqual({ "src/main.ts:1": "killed" });
      expect(stderr.includes("over many workers")).toBe(wait > 0 && WORKERS > 1);
      expect(fs.readFileSync(runs, "utf8")).toBe("x");
    }
  });
});
