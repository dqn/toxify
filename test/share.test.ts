import fs from "node:fs";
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
