import fs from "node:fs";
import path from "node:path";
import { describe, test } from "vitest";
import { verdicts, WORKERS } from "./lines.ts";
import { Repo } from "./repo.ts";

// Each load of the config, which is once per Vitest, adds a line to the file.
const CONFIG = (options = "") => `import fs from "node:fs";
fs.appendFileSync(process.env.TMPDIR + "/../../starts", process.pid + "\\n");
export default { test: { ${options} } };
`;
const SOURCE = `export const limits = [1, 2];
export const total = (values: number[]) => {
  let sum = 0;
  for (let i = 0; i < values.length; i++) sum += values[i]!;
  return sum;
};
export const unused = 1;
`;
const TESTS = `import { expect, test } from "vitest";
import { limits, total } from "./a.ts";
test("adds", () => {
  expect(total([1, 2])).toBe(3);
});
test("limits", () => {
  expect(limits).toEqual([1, 2]);
});
`;
const files = { "vitest.config.ts": CONFIG(), "src/a.ts": SOURCE, "src/a.test.ts": TESTS, "src/b.test.ts": TESTS };

const LOOP = `export const limits = [1, 2];
export const unused = 1;
export const total = (values: number[]) => {
  let [sum, i] = [0, 0];
  while (i < values.length) {
    sum += values[i]!;
    i++;
  }
  return sum;
};
`;
// With other limits, the test fails from then on in the same Vitest.
const LASTING = `import fs from "node:fs";
import { expect, test } from "vitest";
import { limits, total } from "./a.ts";
test("lasting", () => {
  const mine = process.env.TMPDIR + "/../../lasting-" + process.ppid;
  if (limits?.length !== 2) fs.writeFileSync(mine, "");
  expect(total([1, 2])).toBe(3);
  expect(fs.existsSync(mine)).toBe(false);
});
`;

const linesOf = (stdout: string) =>
  (JSON.parse(stdout) as { lines: { line: number; verdict: string }[] }).lines.map(({ line, verdict }) => [line, verdict]);

/** How often Vitest started since the last call. */
function starts(repo: Repo): number {
  const file = path.join(repo.tmp, "../starts");
  const count = fs.readFileSync(file, "utf8").trim().split("\n").length;
  fs.rmSync(file);
  return count;
}

describe.concurrent("maomao with a Vitest that it keeps", () => {
  for (const [name, options] of [["isolated", ""], ["shared", "isolate: false, maxWorkers: 1"], ["threads", 'pool: "threads"'], ["vmThreads", 'pool: "vmThreads"']] as const) {
    // It starts Vitest once for each line, which takes far longer while other tests run.
    test(`gives what a new one for each run gives (${name})`, { timeout: 180_000 }, async ({ expect }) => {
      using repo = new Repo({ ...files, "vitest.config.ts": CONFIG(options) });
      const args = ["--concurrency", "1", "--json", "src/a.ts:1-7", "--", "vitest", "run", "src"];
      const kept = await repo.run(["run", ...args]);
      const some = starts(repo);
      const fresh = await repo.run(["run", "--fresh", ...args]);
      const { lines } = JSON.parse(kept.stdout) as { lines: { verdict: string }[] };
      expect(JSON.parse(kept.stdout)).toEqual(JSON.parse(fresh.stdout));
      expect(some).toBe(1);
      expect(starts(repo)).toBe(1 + lines.filter(({ verdict }) => verdict !== "skipped").length);
      expect(kept.status).toBe(1);
    });
  }

  test("tries what passes again with a new one, which can load more", async ({ expect }) => {
    const setup = `import fs from "node:fs";
import { limits } from "./a.ts";
export default () => {
  if (limits.length !== 2) throw new Error("limits");
};
`;
    using repo = new Repo({ ...files, "vitest.config.ts": CONFIG('globalSetup: "src/test-setup.ts"'), "src/test-setup.ts": setup, "src/a.test.ts": TESTS.replace(/test\("limits"[^]*/, ""), "src/b.test.ts": "" });
    const { stdout } = await repo.run(["run", "--json", "--concurrency", "1", "src/a.ts:1-7", "--sub-literal", "[1, 2]", "--to", "[1]", "--sub", "unused = 1", "--to", "unused = 2", "--", "vitest", "run", "src/a.test.ts"]);
    const { lines } = JSON.parse(stdout) as { lines: { line: number; verdict: string }[] };
    expect(lines.map(({ line, verdict }) => [line, verdict])).toEqual([[1, "killed"], [7, "survived"]]);
  });

  test("starts a new one for each run when the tests fail in the same one later", async ({ expect }) => {
    const once = `import fs from "node:fs";
import { expect, test } from "vitest";
import { limits } from "./a.ts";
test("once", () => {
  const mine = process.env.TMPDIR + "/../../once-" + process.ppid;
  expect(fs.existsSync(mine)).toBe(false);
  fs.writeFileSync(mine, "");
  expect(limits).toEqual([1, 2]);
});
`;
    using repo = new Repo({ ...files, "src/a.test.ts": once });
    const { stdout, stderr } = await repo.run(["run", "--concurrency", "1", "--whole-lines", "--json", "src/a.ts:1-7", "--", "vitest", "run", "src/a.test.ts"]);
    expect(verdicts(stdout)).toMatchObject({ "src/a.ts:1": "killed", "src/a.ts:3": "survived", "src/a.ts:7": "survived" });
    expect(stderr).toContain("starting Vitest for each run, since the tests fail in one that keeps running");
  });

  for (const [name, loads] of [
    ["imports", 'import { limits } from "./src/a.ts";\nconst count = limits.length;\n'],
    ["reads", 'const count = fs.readFileSync("src/a.ts", "utf8").includes("[1, 2]") ? 2 : 0;\n'],
  ] as const) {
    test(`tries what passes again with a new one when the config ${name} the file`, async ({ expect }) => {
      const config = CONFIG().replace("export default", `${loads}if (count !== 2) throw new Error("limits");\nexport default`);
      using repo = new Repo({ ...files, "vitest.config.ts": config, "src/a.test.ts": TESTS.replace(/test\("limits"[^]*/, "") });
      const { stdout } = await repo.run(["run", "--json", "--concurrency", "1", "src/a.ts:1-7", "--sub-literal", "[1, 2]", "--to", "[1]", "--sub", "unused = 1", "--to", "unused = 2", "--", "vitest", "run", "src/a.test.ts"]);
      expect(linesOf(stdout)).toEqual([[1, "killed"], [7, "survived"]]);
    });
  }

  test("tries what passes again with a new one when a plugin hides the changes from it", async ({ expect }) => {
    const plugin = `const seen = new Map();
const load = (id) => {
  if (!id.endsWith("/a.ts")) return;
  if (!seen.has(id)) seen.set(id, fs.readFileSync(id, "utf8"));
  return seen.get(id);
};
`;
    const config = CONFIG().replace("export default {", `${plugin}export default { plugins: [{ name: "seen", enforce: "pre", load }],`);
    using repo = new Repo({ ...files, "vitest.config.ts": config });
    const { stdout } = await repo.run(["run", "--json", "--concurrency", "1", "src/a.ts:1-7", "--sub-literal", "[1, 2]", "--to", "[1]", "--sub", "unused = 1", "--to", "unused = 2", "--", "vitest", "run", "src/a.test.ts"]);
    expect(linesOf(stdout)).toEqual([[1, "killed"], [7, "survived"]]);
  });

  test("tries again what it noticed before a run that does not finish", async ({ expect }) => {
    using repo = new Repo({ ...files, "src/a.ts": LOOP, "src/a.test.ts": LASTING });
    const subs = [["[1, 2]", "[1]"], ["unused = 1", "unused = 2"], ["i++", "i += 0"]].flatMap(([from, to]) => ["--sub-literal", from!, "--to", to!]);
    // The loop ends by how often it turns. The timeout is for the run in a new Vitest, which takes a fraction of
    // a second, and many times that while other tests run.
    const { stdout } = await repo.run(["run", "--concurrency", "1", "--timeout", "30", "--json", "src/a.ts:1-10", ...subs, "--", "vitest", "run", "src/a.test.ts"]);
    expect(linesOf(stdout)).toEqual([[1, "killed"], [2, "survived"], [7, "timeout"]]);
    expect(await repo.left()).toEqual([]);
  });

  test("tries those again once, before the parts of the lines", async ({ expect }) => {
    using repo = new Repo({ ...files, "src/a.ts": LOOP, "src/b.test.ts": "" });
    const { stdout, stderr } = await repo.run(["run", "--concurrency", "1", "--timeout", "3", "--json", "src/a.ts:1-7", "--exclude", "src/a.ts:2-6"]);
    expect(stderr).not.toContain("TypeError");
    expect(linesOf(stdout)).toEqual(expect.arrayContaining([[1, "killed"], [7, "timeout"]]));
  });

  test("keeps no Vitest in which the tests fail without a change, also without a command", async ({ expect }) => {
    using repo = new Repo({ ...files, "src/a.ts": LOOP, "src/a.test.ts": LASTING, "src/b.test.ts": "" });
    const { stdout, stderr } = await repo.run(["run", "--concurrency", "1", "--whole-lines", "--json", "src/a.ts:1-2"]);
    expect(linesOf(stdout)).toEqual([[1, "killed"], [2, "survived"]]);
    expect(stderr).toContain("starting Vitest for each run, since the tests fail in one that keeps running");
  });

  test("goes on after a run that does not finish", async ({ expect }) => {
    using repo = new Repo(files);
    const command = ["src/a.ts:4-7", "--sub-literal", "i++", "--to", "i += 0", "--sub-literal", "sum;", "--to", "sum + 1;", "--", "vitest", "run", "src/a.test.ts"];
    const { stdout } = await repo.run(["run", "--concurrency", "1", "--timeout", "5", "--json", ...command]);
    const { lines } = JSON.parse(stdout) as { lines: { line: number; verdict: string }[] };
    expect(lines.map(({ line, verdict }) => [line, verdict])).toEqual([[4, "timeout"], [5, "killed"]]);
    expect(repo.processes()).toEqual([]);
  });

  test("runs only the tests that the command chooses", async ({ expect }) => {
    using repo = new Repo(files);
    const run = async (...choice: string[]) => {
      const { stdout } = await repo.run(["run", "--json", "--concurrency", "1", "src/a.ts:1-7", "--sub-literal", "[1, 2]", "--to", "[1]", "--sub-literal", "return sum", "--to", "return 0", "--", "vitest", "run", ...choice]);
      const found = Object.fromEntries(linesOf(stdout));
      return { found, starts: starts(repo) };
    };
    expect(await run("src/a.test.ts", "-t", "adds")).toEqual({ found: { 1: "survived", 5: "killed" }, starts: 1 });
    expect(await run("src/a.test.ts", "--testNamePattern=limits")).toEqual({ found: { 1: "killed", 5: "survived" }, starts: 1 });
    expect(await run("src/a.test.ts:6")).toEqual({ found: { 1: "killed", 5: "survived" }, starts: 1 });
  });

  test("adds a copy for a long run, unless told how many to use", async ({ expect }) => {
    const names = Array.from({ length: 18 }, (_, index) => `n${index}`);
    const source = names.map((name, index) => `export const ${name} = ${index};\n`).join("");
    // What another process loads has to be tried by itself.
    const slow = `import { execFileSync } from "node:child_process";
import { expect, test } from "vitest";
test("all", async () => {
  await new Promise((resolve) => setTimeout(resolve, 600));
  expect(String(execFileSync(process.execPath, ["src/count.ts"]))).toBe("18\\n");
});
`;
    const count = 'import * as all from "./a.ts";\nconsole.log(Object.keys(all).length);\n';
    using repo = new Repo({ ...files, "src/a.ts": source, "src/count.ts": count, "src/a.test.ts": slow });
    const run = async (...options: string[]) => {
      const { stdout } = await repo.run(["run", "--json", "--whole-lines", ...options, "src/a.ts:1-18", "--", "vitest", "run", "src/a.test.ts"]);
      return { found: new Set(linesOf(stdout).map(([, verdict]) => verdict)), starts: starts(repo) };
    };
    // A second copy takes a worker of its own.
    expect(await run()).toEqual({ found: new Set(["killed"]), starts: Math.min(WORKERS, 2) });
    expect(await run("--concurrency", "1", "--exclude", "src/a.ts:4-18")).toEqual({ found: new Set(["killed"]), starts: 1 });
  });

  test("leaves no process when it is stopped", async ({ expect }) => {
    using repo = new Repo({ ...files, "src/b.test.ts": TESTS.replace("() => {\n  expect(total", "async () => {\n  await new Promise((resolve) => setTimeout(resolve, 2000));\n  expect(total") });
    const { child, result } = repo.start(["run", "--concurrency", "2", "src/a.ts:1-7", "--", "vitest", "run", "src"]);
    await new Promise((resolve) => setTimeout(resolve, 6000));
    child.kill("SIGTERM");
    expect((await result).stderr).toContain("stopped by SIGTERM");
    expect(repo.processes()).toEqual([]);
    expect((await repo.left()).filter((name) => name.startsWith("maomao"))).toEqual([]);
  });

  test("closes it, which ends what the global setup starts", async ({ expect }) => {
    const setup = `import fs from "node:fs";
const note = (text: string) => fs.appendFileSync(process.env.TMPDIR + "/../../setups", text);
export default () => {
  note("+");
  return () => note("-");
};
`;
    using repo = new Repo({ ...files, "vitest.config.ts": CONFIG('globalSetup: "src/test-setup.ts"'), "src/test-setup.ts": setup });
    await repo.run(["run", "--concurrency", "1", "src/a.ts:3-5", "--", "vitest", "run", "src/a.test.ts"]);
    const noted = fs.readFileSync(path.join(repo.tmp, "../setups"), "utf8");
    expect(noted.replaceAll("+", "").length).toBe(noted.replaceAll("-", "").length);
  });
});

describe.concurrent("maomao tests with a Vitest that it keeps", () => {
  const rows = (more: string) =>
    `const rows = [\n  1,\n${more}];\nfor (const n of rows) {\n  test("row " + n, () => {\n    expect(total([n, 0])).toBe(n);\n  });\n}\n`;
  const types = (type: string) => `export type Limit = ${type};\nexport const most: Limit = 9;\n`;
  const uses = 'test("most", () => {\n  expect(most).toBe(9);\n});\n';
  const before = { ...files, "src/types.ts": types("number"), "src/a.ts": SOURCE.replace("[1, 2];", "[1];"), "src/a.test.ts": TESTS.replace(/test\("limits"[^]*/, "") + rows("") };
  const after = { "src/types.ts": types("9"), "src/a.ts": SOURCE, "src/a.test.ts": `import { most } from "./types.ts";\n${TESTS}${uses}${rows("  2,\n")}` };
  const judged = (stdout: string) =>
    Object.fromEntries((JSON.parse(stdout) as { tests: { name: string; verdict: string }[] }).tests.map(({ name, verdict }) => [name, verdict]));

  test("starts one for each copy to judge the tests of a change", async ({ expect }) => {
    using repo = new Repo(before);
    repo.commit(after);
    const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(judged(stdout)).toEqual({ limits: "proved", most: "unproved", "row 2": "unproved" });
    expect(starts(repo)).toBe(Math.min(WORKERS, 2));
  });

  for (const [name, options, extra] of [
    ["the config loads what the change is to", "", 'import { limits } from "./src/a.ts";\nprocess.env.LIMITS = String(limits.length);\n'],
    ["there is a global setup", 'globalSetup: "src/test-setup.ts"', ""],
  ] as const) {
    test(`starts a new one for each run when ${name}`, async ({ expect }) => {
      const config = CONFIG(options).replace("export default", `${extra}export default`);
      const setup = 'import { limits } from "./a.ts";\nexport default () => void (process.env.LIMITS = String(limits.length));\n';
      using repo = new Repo({ ...before, "vitest.config.ts": config, "src/test-setup.ts": setup });
      const fromSetup = 'test("from the setup", () => {\n  expect(process.env.LIMITS).toBe("2");\n});\n';
      repo.commit({ "src/a.ts": SOURCE, "src/a.test.ts": `${TESTS}${fromSetup}` });
      const { stdout } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
      expect(judged(stdout)).toEqual({ limits: "proved", "from the setup": "proved" });
      expect(starts(repo)).toBe(3);
    });
  }

  test("does not trust one that a plugin hides the change from", async ({ expect }) => {
    const plugin = `const seen = new Map();
const load = (id) => {
  if (!id.endsWith("/a.ts")) return;
  if (!seen.has(id)) seen.set(id, fs.readFileSync(id, "utf8"));
  return seen.get(id);
};
`;
    const config = CONFIG().replace("export default {", `${plugin}export default { plugins: [{ name: "seen", enforce: "pre", load }],`);
    using repo = new Repo({ ...before, "vitest.config.ts": config });
    const outdated = 'test("outdated", () => {\n  expect(limits).toHaveLength(1);\n});\n';
    repo.commit({ "src/a.ts": SOURCE, "src/a.test.ts": TESTS.replace(/test\("limits"[^]*/, outdated) });
    const { stdout, status } = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(judged(stdout)).toEqual({ outdated: "broken" });
    expect(status).toBe(2);
  });
});
