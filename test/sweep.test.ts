import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { describe, test } from "vitest";
import { changes, TSCONFIG, verdicts, WORKERS } from "./lines.ts";
import { Repo } from "./repo.ts";

const testOf = (imports: string, body: string) => `import { beforeAll, expect, test } from "vitest";\n${imports}\n${body}\n`;
/** What counts before the config, on a machine with any number of cores. */
/** A config that notes each Vitest that starts. */
const STARTS = 'import fs from "node:fs";\nfs.appendFileSync(process.env.TMPDIR + "/../../starts", "x");\nexport default {};\n';
const ONE_WORKER = { VITEST_MAX_WORKERS: "1" };

describe.concurrent("maomao where the tests try one change after another", () => {
  const through = (from: string, name: string) => `import { ${from} } from "./${from}.ts";\nexport const ${name} = (n: number) => ${from}(n);\n`;
  const FAR = {
    "src/one.ts": "export const one = (n: number) => 0;\n",
    "src/two.ts": through("one", "two"),
    "src/three.ts": through("two", "three"),
    "src/two.test.ts": testOf('import { two } from "./two.ts";', 'test("is positive", () => expect(two(1)).toBeGreaterThan(-1));'),
    "src/three.test.ts": testOf('import { three } from "./three.ts";', 'test("is two", () => expect(three(1)).toBe(2));'),
  };

  test("leaves out the tests that use the code only through several modules, unless told to run them", async ({ expect }) => {
    using repo = new Repo(FAR);
    repo.commit({
      "src/one.ts": "export const one = (n: number) => n + 1;\n",
      "src/two.test.ts": testOf('import { two } from "./two.ts";', 'test("is positive", () => expect(two(1)).toBeGreaterThan(0));'),
    });

    const near = await repo.run(["run", "--json", "--commit", "HEAD"]);
    expect(changes(near.stdout)).toEqual({ "1: + -> -": "killed", "1: 1 -> 2": "survived" });
    expect(near.stderr).toContain("not tried with 1 test file(s) that use them only through several modules; --far tries those too");
    const far = await repo.run(["run", "--json", "--far", "--commit", "HEAD"]);
    expect(changes(far.stdout)).toEqual({ "1: + -> -": "killed", "1: 1 -> 2": "killed" });
    expect(far.stderr).not.toContain("not tried");
  });

  test("begins with the test file that is named after the code", async ({ expect }) => {
    using repo = new Repo({ "src/one.ts": "export const one = (n: number) => n + 1;\n" });
    const log = `${repo.dir}-log`;
    const noting = (name: string, more = "") =>
      testOf('import { appendFileSync } from "node:fs";\nimport { one } from "./one.ts";', `test("adds", () => {\n  appendFileSync(${JSON.stringify(log)}, "${name}\\n");\n  expect(one(1)).toBe(2);\n});\n${more}`);
    // Vitest itself begins with the largest one, unless it finds how long they took before.
    repo.write({ "vitest.config.ts": `export default { cacheDir: ${JSON.stringify(`${repo.dir}-cache`)} };\n` });
    repo.write({ "src/a.test.ts": noting("a", "// Long.\n".repeat(100)), "src/one.test.ts": noting("one"), "src/z.test.ts": noting("z", "// Long.\n".repeat(50)) });
    const { stdout } = await repo.run(["run", "--json", "src/one.ts"], undefined, ONE_WORKER);
    expect(changes(stdout)).toEqual({ "1: + -> -": "killed", "1: 1 -> 2": "killed" });
    // It tries both changes, so that each of the others runs once until the files load again.
    expect(fs.readFileSync(log, "utf8")).toMatch(/^(one\n){5}a\nz\n/);
  });

  test("tries what survives with the tests far from the code too when the change edits no tests", async ({ expect }) => {
    using repo = new Repo(FAR);
    repo.commit({ "src/one.ts": "export const one = (n: number) => {\n  if (n > 99) {\n    return 7;\n  }\n  return n + 1;\n};\n" });

    const { stdout, stderr } = await repo.run(["run", "--commit", "HEAD"]);
    expect(stderr).toMatch(/trying .* with 1 test file\(s\)\n[^]*trying .* of them again with the 1 test file\(s\) that use them/);
    expect(stderr).not.toContain("not tried");
    expect(stdout).toContain("src/one.ts:3 return 7;");
    expect(stdout).toMatch(/src\/one\.ts:3 .*\(no test runs it\)/);
    expect(stdout).not.toContain("src/one.ts:5");
  });

  test("says that no test runs what survives when none of those far from the code uses it", async ({ expect }) => {
    using repo = new Repo(FAR);
    repo.commit({ "src/one.ts": "export const one = (n: number) => n;\nexport const idle = (n: number) => {\n  return n;\n};\n" });

    const { stdout, stderr } = await repo.run(["run", "--commit", "HEAD"]);
    expect(stdout).toMatch(/src\/one\.ts:3 .*\(no test runs it\)/);
    expect(stdout).not.toContain("src/one.ts:1");
    expect(stderr).not.toContain("not tried");
  });

  test("finds the tests that use the code by other ways than a plain import", async ({ expect }) => {
    const config = `const sfc = { name: "sfc", transform: (code: string, id: string) => (id.endsWith(".vue") ? code.replace(/<\\/?script>/g, "") : undefined) };
export default { plugins: [sfc], resolve: { alias: { "@": new URL("./src", import.meta.url).pathname } } };\n`;
    const clamp = (most: number) => `export function clamp(n: number) {\n  if (n > 5) return ${most};\n  return n;\n}\n`;
    const user = (imports: string, clamped: string) => testOf(imports, `test("clamps", async () => expect(${clamped}).toBe(5));`);
    const sources = (most: number) => ({
      ...Object.fromEntries(["src/shown", "src/globbed", "src/named", "src/real", "src/ignored", "src/linked", "index"].map((name) => [`${name}.ts`, clamp(most)])),
      "src/config.ts": `export const config = {\n  most: ${most},\n};\nexport const load = () => "real";\n`,
      "src/barrel.ts": `export { clamp } from "./${most === 5 ? "kept" : "old"}.ts";\n`,
      "src/most.ts": `/** The most there can be. */ export const most = ${most};\n`,
      "src/routes.ts": `export const app = { routes: new Map<string, (n: number) => number>(), get(path: string, run: (n: number) => number) { return this.routes.set(path, run); } };
const routes = app.get("/clamp", (n) => {
  if (n > 5) return ${most};
  return n;
});
export type Routes = typeof routes;\n`,
    });
    using repo = new Repo({
      ".gitignore": "node_modules\nsrc/made/\n",
      "vitest.config.ts": config,
      ...sources(4),
      "src/made/client.ts": 'export { clamp } from "../ignored.ts";\n',
      "src/ignored.test.ts": user('import { clamp } from "./made/client.js";', "clamp(9)"),
      "src/link.test.ts": user('import { clamp } from "./link.ts";', "clamp(9)"),
      "test/root.test.ts": user('import { clamp } from "..";', "clamp(9)"),
      "src/Shown.vue": '<script>\nimport { clamp } from "./shown.ts";\nexport default { shown: (n) => clamp(n) };\n</script>\n',
      "src/shown.test.ts": user('import Shown from "@/Shown.vue";', "Shown.shown(9)"),
      "src/globbed.test.ts": user('const all = import.meta.glob<{ clamp: (n: number) => number }>("./glob*.ts", { eager: true });', "Object.values(all)[0]!.clamp(9)"),
      "src/named.test.ts": user("", '(await import("@/named.ts")).clamp(9)'),
      "src/kept.ts": clamp(5),
      "src/old.ts": clamp(5),
      "src/barrel.test.ts": user('import { clamp } from "./barrel.ts";', "clamp(9)"),
      "src/most.test.ts": user('import { most } from "./most.ts";', "most"),
      "src/routes.test.ts": user('import { app } from "./routes.ts";', 'app.routes.get("/clamp")!(9)'),
      "src/real.test.ts": user(
        'import { vi } from "vitest";\nvi.mock("./real.ts", () => ({ clamp: vi.fn(() => 0) }));\nconst real = await vi.importActual<typeof import("./real.ts")>("./real.ts");',
        "real.clamp(9)",
      ),
      "src/config.test.ts": user('import { vi } from "vitest";\nimport { config, load } from "./config.ts";\nvi.mock("./config.ts");', "load() ?? config.most"),
      "src/other.test.ts": testOf("", 'test("is", () => expect(1).toBe(1));'),
    });
    fs.symlinkSync("linked.ts", `${repo.dir}/src/link.ts`);
    repo.commit({ ...sources(5), "src/other.test.ts": testOf("", 'test("is", () => expect(2).toBe(2));') });

    const { stdout } = await repo.run(["run", "--json", "--whole-lines", "--far", "--commit", "HEAD"]);
    const first = ["src/barrel.ts:1", "src/most.ts:1", "src/routes.ts:3"];
    const second = ["index.ts:2", ...["config", "globbed", "ignored", "linked", "named", "real", "shown"].map((name) => `src/${name}.ts:2`)];
    expect(verdicts(stdout)).toEqual(Object.fromEntries([...first, ...second].map((line) => [line, "killed"])));
  });

  test("tries what runs before the tests with test files that it loads again", async ({ expect }) => {
    const source = `const sizes = new Map([["small", 1], ["large", 5]]);
const cache = new Map<string, number>();
const double = (n: number) => n * 2;
export const sizeOf = (name: string) => {
  if (!cache.has(name)) cache.set(name, double(sizes.get(name) ?? 7));
  return cache.get(name);
};
export const start = () => {
  return "started";
};
`;
    using repo = new Repo({
      "src/size.ts": source,
      "src/size.test.ts": testOf(
        'import { sizeOf, start } from "./size.ts";',
        `let state: string;
beforeAll(() => {
  state = start();
});
test("knows small ones", () => expect(sizeOf("small")).toBe(2));
test("starts", () => expect(state).toBe("started"));`,
      ),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/size.ts:1-9", "--", "vitest", "run"]);
    expect(changes(stdout)).toMatchObject({
      "1: 1 -> 2": "killed",
      "1: 5 -> 6": "survived",
      // What the cache keeps from the first run hides this one from the next.
      "3: * -> /": "killed",
      '9: "started" -> ""': "killed",
    });
    expect(verdicts(stdout)).toMatchObject({ "src/size.ts:5": "killed", "src/size.ts:9": "killed" });
    expect(stderr).toMatch(/making sure of \d+ of them, with test files that load again/);
  });

  /** Nothing tells a change in `double` from the code without it once the cache has the value. */
  const CACHED = `const cache = new Map<string, number>();
const double = (n: number) => n * 2;
export const sizeOf = (name: string) => {
  if (!cache.has(name)) cache.set(name, double(name.length));
  return cache.get(name);
};
export const other = (n: number) => {
  const more = n + 1;
  return more > 0;
};
`;

  test.for([
    ["waits", "", "await new Promise((resolve) => setTimeout(resolve, 1200));"],
    ["waits for a process", 'import { execFile } from "node:child_process";\nimport { promisify } from "node:util";', 'await promisify(execFile)("sleep", ["1.2"]);'],
  ])("loads a file that takes long again for what a cache hides from it, also when others run more of the code: %s", async ([, imports, waits], { expect }) => {
    using repo = new Repo({
      "src/size.ts": CACHED,
      "test/long.test.ts": testOf(
        `${imports}\nimport { sizeOf } from "../src/size.ts";`,
        `test("knows sizes", async () => {\n  ${waits}\n  expect(sizeOf("small")).toBe(10);\n});`,
      ),
      "test/wide.test.ts": testOf(
        'import { other, sizeOf } from "../src/size.ts";',
        'test("runs more", () => expect([typeof sizeOf("small"), typeof other(1)]).toEqual(["number", "boolean"]));',
      ),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/size.ts:2"]);
    expect(changes(stdout)).toMatchObject({ "2: * -> /": "killed", "2: 2 -> 3": "killed" });
    expect(stderr.includes("spreading the tests of test/long.test.ts")).toBe(imports !== "" && WORKERS > 1);
  });

  /** A cache keeps all but the first run of a test from what \`adds\` has, which are as many changes. */
  const hiding = (adds: number) => `const cache = new Map<string, number[]>();
const make = (n: number) => {
${Array.from({ length: adds }, (_, index) => `  const by${index} = n + ${100 + index};\n`).join("")}  return [${Array.from({ length: adds }, (_, index) => `by${index}`).join(", ")}];
};
export const sums = (n: number) => {
  if (!cache.has(String(n))) cache.set(String(n), make(n));
  return cache.get(String(n))!;
};
`;
  const TAKES = ["--sub-literal", "+", "--to", "-"];

  test("does not try one change after another with a test that a cache keeps from all of them", async ({ expect }) => {
    using repo = new Repo({ "src/sums.ts": hiding(20) });
    const runs = `${repo.dir}-runs`;
    repo.write({
      "src/sums.test.ts": testOf(
        'import { appendFileSync } from "node:fs";\nimport { sums } from "./sums.ts";',
        `test("adds", () => {\n  const isKept = globalThis.ran;\n  globalThis.ran = true;\n  if (isKept) appendFileSync(${JSON.stringify(runs)}, "x");\n  expect(sums(1)[0]).toBe(101);\n});`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "src/sums.ts:3-22", ...TAKES], undefined, ONE_WORKER);
    expect(Object.values(changes(stdout)).filter((verdict) => verdict === "killed")).toHaveLength(1);
    expect(Object.keys(changes(stdout))).toHaveLength(20);
    // The first change shows that none of them is reached again.
    expect(fs.readFileSync(runs, "utf8").length).toBeLessThan(5);
  });

  test("tries what the quick tests of a file notice without its slow ones", async ({ expect }) => {
    using repo = new Repo({ "src/sums.ts": hiding(30) });
    const runs = `${repo.dir}-runs`;
    const quick = Array.from({ length: 30 }, (_, index) => `test("adds ${index}", () => expect(sums(1)[${index}]).toBe(${101 + index}));`).join("\n");
    repo.write({
      "src/sums.test.ts": testOf(
        'import { appendFileSync } from "node:fs";\nimport { sums } from "./sums.ts";',
        `test("takes long", async () => {\n  appendFileSync(${JSON.stringify(runs)}, "x");\n  await new Promise((resolve) => setTimeout(resolve, 1200));\n  expect(sums(1)).toHaveLength(30);\n});\n${quick}`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "src/sums.ts:3-32", ...TAKES]);
    expect(Object.values(changes(stdout))).toEqual(Array(30).fill("killed"));
    expect(fs.readFileSync(runs, "utf8").length).toBeLessThan(15);
  });

  test.for([
    ["", "starts"],
    // Nothing undoes that, so the file fails when the same worker loads it again.
    ["builtin.loaded = (builtin.loaded ?? 0) + 1;\n  expect(builtin.loaded).toBe(1);", "starts once in a process"],
  ])("loads a file with each of many changes as if nothing had run before (%#)", async ([start, name], { expect }) => {
    const rows = Array.from({ length: 40 }, (_, index) => `table.n${index + 2} = 100 + ${index + 2};\n`).join("");
    using repo = new Repo({
      "src/table.ts": `export const table: Record<string, number> = {};\n${rows}`,
      "src/table.test.ts": testOf(
        'import events from "node:events";\nimport { table } from "./table.ts";',
        `const kept = globalThis as { first?: number };
const builtin = events as unknown as { loaded?: number };
test("${name}", () => {
  ${start}
});
test.each([2, 3, 4, 5, 6, 7, 8, 9])("has %i", (n) => expect(table[\`n\${n}\`]).toBe(100 + n));
test("keeps the first one", () => {
  kept.first ??= table.n20;
  process.env.FIRST ??= String(table.n21);
  expect([kept.first, process.env.FIRST]).toEqual([120, "121"]);
});
test("takes long", async () => {
  await new Promise((resolve) => setTimeout(resolve, 200));
  expect(table.n30).toBe(130);
});`,
      ),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/table.ts:2-41"]);
    const noticed = [2, 3, 4, 5, 6, 7, 8, 9, 20, 21, 30];
    const lines = Array.from({ length: 40 }, (_, index) => index + 2);
    expect(verdicts(stdout)).toEqual(Object.fromEntries(lines.map((n) => [`src/table.ts:${n}`, noticed.includes(n) ? "killed" : "survived"])));
    expect(changes(stdout)).toMatchObject(Object.fromEntries(noticed.map((n) => [`${n}: + -> -`, "killed"])));
    expect(stderr).toMatch(/making sure of \d{2} of them, with test files that load again/);
    expect(stderr).not.toContain("by themselves");
  });

  const SIZES = `export const sizeOf = (name: string) => {
  if (name === "small") return 1;
  return name.length > 3 ? 5 : 0;
};
`;
  /** The first test takes long, and leaves something for the second one where `state` is what that asks for. */
  const lasting = (runs: string, state: string) => testOf(
    'import { appendFileSync } from "node:fs";\nimport { sizeOf } from "./size.ts";',
    `let state = "";
test("prepares", async () => {
  appendFileSync(${JSON.stringify(runs)}, "x");
  await new Promise((resolve) => setTimeout(resolve, 1500));
  state = "ready";
});
test("knows sizes", () => {
  expect([${state}, sizeOf("small"), sizeOf("large")]).toEqual([${state && '"ready"'}, 1, 5]);
});`,
  );

  test("loads a file that takes long again without the tests that do not reach what survives", async ({ expect }) => {
    using repo = new Repo({ "src/size.ts": SIZES });
    const runs = `${repo.dir}-runs`;
    repo.write({ "src/size.test.ts": lasting(runs, "") });
    const { stdout } = await repo.run(["run", "--json", "src/size.ts:1-4", "--", "vitest", "run"]);
    expect(changes(stdout)).toMatchObject({ "2: 1 -> 2": "killed", "3: 0 -> 1": "survived", "3: 5 -> 6": "killed" });
    expect(fs.readFileSync(runs, "utf8")).toBe("x");
  });

  test("does not take it for noticing a change that a test fails without the ones before it", async ({ expect }) => {
    using repo = new Repo({ "src/size.ts": SIZES });
    repo.write({ "src/size.test.ts": lasting(`${repo.dir}-runs`, "state") });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/size.ts:1-4", "--", "vitest", "run"]);
    expect(changes(stdout)).toMatchObject({ "2: 1 -> 2": "killed", "3: 0 -> 1": "survived", "3: 5 -> 6": "killed" });
    expect(stderr).not.toContain("by themselves");
  });

  const VISITS = `export const seen: string[] = [];
export const visit = (name: string, keeps: boolean) => {
  if (keeps) seen.push(name);
  return name.length;
};
export const other = (n: number) => (n > 1 ? "more" : "less");
`;
  const visiting = (body: string) =>
    testOf('import { other, seen, visit } from "./visits.ts";', `${body}\ntest("keeps", () => {\n  visit("ab", true);\n  expect([seen.pop(), other(1)]).toEqual(["ab", "less"]);\n});`);
  const TRIED = { "3: keeps -> true": "killed", "3: keeps -> false": "killed", "6: > -> >=": "killed", '6: "more" -> ""': "survived" };
  // The ID is one that a worker has which goes on with a test file after another.
  const ends = 'if (/^\\d+0\\d+$/.test(process.env.VITEST_WORKER_ID ?? "")) process.kill(process.pid, "SIGKILL");\n';
  // Each passes as it is, and fails after a change that the first test does not notice.
  test.for([
    ["a test", 'test("visits", () => expect(visit("a", false)).toBe(1));\ntest("keeps none", () => expect(seen).toEqual([]));'],
    [
      "a test that needs the one before it",
      'let size = 0;\ntest("visits", () => void (size = visit("a", false)));\ntest("keeps none", () => expect([size, ...seen]).toEqual([1]));',
    ],
    ["a test, which no other worker gets to,", `${ends}test("visits", () => expect(visit("a", false)).toBe(1));\ntest("keeps none", () => expect(seen).toEqual([]));`],
    ["a hook", 'test("visits", () => expect(visit("a", false)).toBe(1));\nbeforeAll(() => () => expect(seen).toEqual([]));'],
  ] as const)("does not leave a test file out as %s fails for what a change left there", async ([, body], { expect }) => {
    using repo = new Repo({ "src/visits.ts": VISITS, "src/visits.test.ts": visiting(body) });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/visits.ts"]);
    expect(stderr).not.toContain("failing without a change");
    expect(changes(stdout)).toMatchObject(TRIED);
  });

  test("does not leave a test file out whose code calls itself about as deep as it can", async ({ expect }) => {
    const depth = (n: number): number => (n === 0 ? 0 : 1 + depth(n - 1));
    let most = 1000;
    try {
      for (; ; most += 100) depth(most);
    } catch {}
    using repo = new Repo({
      "src/depth.ts": "export const depth = (n: number): number => (n === 0 ? 0 : 1 + depth(n - 1));\n",
      "src/depth.test.ts": testOf('import { depth } from "./depth.ts";', `test("goes deep", () => expect(depth(${Math.floor(most * 0.8)})).toBeGreaterThan(9));`),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/depth.ts"]);
    expect(stderr).not.toContain("failing without a change");
    expect(changes(stdout)).toMatchObject({ "1: 0 -> 1": "survived", "1: + -> -": "killed" });
  });

  test.for([
    ["", ""],
    [", also when no other worker gets to its end", ends],
  ])("leaves a test file out that fails without a change after it tried some%s", async ([, before], { expect }) => {
    const body = `${before}test("visits", () => expect(visit("a", false)).toBe(1));\ntest("fails", () => expect(other(2)).toBe("less"));`;
    const own = testOf('import { visit } from "./visits.ts";', 'test("visits", () => expect(visit("ab", true)).toBe(2));');
    using repo = new Repo({ "src/visits.ts": VISITS, "src/visits.test.ts": visiting(body), "src/own.test.ts": own });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/visits.ts:3-6"]);
    expect(stderr).toContain("left out, failing without a change: src/visits.test.ts");
    expect(verdicts(stdout)).toMatchObject({ "src/visits.ts:3": "survived", "src/visits.ts:4": "killed", "src/visits.ts:6": "survived" });
  });

  test("does not take it for noticing a change that a test file fails beside itself", async ({ expect }) => {
    using repo = new Repo({
      "src/size.ts": 'const sizes = new Map([["small", 1], ["large", 5], ["huge", 9]]);\nexport const sizeOf = (name: string) => sizes.get(name);\n',
      "src/size.test.ts": testOf(
        'import { mkdirSync, rmdirSync } from "node:fs";\nimport { tmpdir } from "node:os";\nimport { sizeOf } from "./size.ts";',
        `beforeAll(async () => {
  mkdirSync(tmpdir() + "/lock");
  await new Promise((resolve) => setTimeout(resolve, 500));
  return () => rmdirSync(tmpdir() + "/lock");
});
test("knows small ones", () => expect(sizeOf("small")).toBe(1));`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "src/size.ts:1", "--", "vitest", "run"]);
    expect(changes(stdout)).toMatchObject({ "1: 1 -> 2": "killed", "1: 5 -> 6": "survived", "1: 9 -> 10": "survived" });
  });

  test("does not try a change with a test in which it gives the same values", async ({ expect }) => {
    using repo = new Repo({ "src/clamp.ts": "export const clamp = (n: number, most: number) => {\n  if (n > most) return most;\n  return n;\n};\n" });
    const runs = `${repo.dir}-runs`;
    const noting = (name: string) => `appendFileSync(${JSON.stringify(runs)}, "${name}");`;
    repo.write({
      "src/clamp.test.ts": testOf(
        'import { appendFileSync } from "node:fs";\nimport { clamp } from "./clamp.ts";',
        `test("keeps small ones", () => {\n  ${noting("s")}\n  expect(clamp(1, 5)).toBe(1);\n});\ntest("cuts large ones", () => {\n  ${noting("l")}\n  expect(clamp(9, 5)).toBe(5);\n});`,
      ),
    });
    const subs = ["n >= most", "n < most"].flatMap((to) => ["--sub-literal", "n > most", "--to", to]);
    const { stdout } = await repo.run(["run", "--json", "src/clamp.ts:2", ...subs, "--", "vitest", "run"]);
    expect(changes(stdout)).toEqual({ "2: n > most -> n >= most": "survived", "2: n > most -> n < most": "killed" });
    // Each runs without a change, with "<", and once more, and both load with ">=".
    expect(fs.readFileSync(runs, "utf8")).toBe("ssslllsl");
  });

  test("does not try a change with a test for whose processes it gives the same values", async ({ expect }) => {
    using repo = new Repo({ "src/clamp.ts": "export const clamp = (n: number, most: number) => {\n  if (n > most) return most;\n  return n;\n};\n" });
    const runs = `${repo.dir}-runs`;
    repo.write({
      "src/main.ts": `import { appendFileSync, writeSync } from "node:fs";
import { clamp } from "./clamp.ts";
const [name, n, isGone] = process.argv.slice(2);
appendFileSync(${JSON.stringify(runs)}, name!);
writeSync(1, String(clamp(Number(n), 5)));
if (isGone) process.kill(process.pid, "SIGKILL");
`,
      "src/clamp.test.ts": testOf(
        'import { spawnSync } from "node:child_process";\nconst run = (...args: string[]) => spawnSync(process.execPath, ["src/main.ts", ...args], { encoding: "utf8" }).stdout;',
        `test("keeps a small one", () => expect(run("s", "1")).toBe("1"));
test("keeps the largest one too", () => expect(run("s", "1") + run("l", "5")).toBe("15"));
test("is gone without a word", () => expect(run("g", "1", "gone")).toBe("1"));`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "src/clamp.ts:2", "--sub-literal", "n > most", "--to", "n >= most", "--", "vitest", "run"], undefined, ONE_WORKER);
    expect(changes(stdout)).toEqual({ "2: n > most -> n >= most": "survived" });
    // More workers can join when it takes long. The second one and the last one run with it too, and then all load with it.
    expect(fs.readFileSync(runs, "utf8")).toBe(["s", "slsl", "gg", "sslg"].join(""));
  });

  test.for([
    ["in little time", 0],
    ["in much time", 1100],
  ] as const)("does not take a change for one that no test notices when another one makes up for it %s", async ([, ms], { expect }) => {
    const names = ["a", "b", "c", "d"];
    using repo = new Repo({
      "src/shift.ts": `export const shift = (n: number) => {\n${names.map((name) => `  const ${name} = n + 3;\n  n = ${name} - 3;\n`).join("")}  return n;\n};\n`,
      "src/shift.test.ts": testOf(
        'import { shift } from "./shift.ts";',
        `test("is back", async () => {
  await new Promise((resolve) => setTimeout(resolve, 50));
  expect(shift(1)).toBe(1);
});
test("waits", () => new Promise((resolve) => setTimeout(resolve, ${ms})));`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "src/shift.ts:2-9", "--sub-literal", "3", "--to", "4", "--", "vitest", "run", "--bail", "1"]);
    expect(Object.values(changes(stdout))).toEqual(Array.from({ length: 8 }, () => "killed"));
  });

  test("makes sure of many changes at the same time when a test file does not fail beside itself", async ({ expect }) => {
    const names = ["a", "b", "c", "d"];
    using repo = new Repo({
      "src/size.ts": `const sizes = new Map([${names.map((name, index) => `["${name}", ${index + 1}]`).join(", ")}]);\nexport const sizeOf = (name: string) => sizes.get(name);\n`,
    });
    const runs = `${repo.dir}-runs`;
    repo.write({
      "src/size.test.ts": testOf(
        'import { appendFileSync } from "node:fs";\nimport { sizeOf } from "./size.ts";',
        `beforeAll(async () => {
  appendFileSync(${JSON.stringify(runs)}, "(");
  await new Promise((resolve) => setTimeout(resolve, 300));
  return () => appendFileSync(${JSON.stringify(runs)}, ")");
});
test("knows sizes", () => expect(${JSON.stringify(names)}.map(sizeOf)).toEqual([1, 2, 3, 4]));`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "src/size.ts:1", "--", "vitest", "run"]);
    expect(changes(stdout)).toMatchObject({ "1: 1 -> 2": "killed", "1: 4 -> 5": "killed" });
    // One after another, each ends before the next one starts, which is what one worker does.
    if (WORKERS > 1) expect(fs.readFileSync(runs, "utf8")).not.toMatch(/(\(\)){8}$/);
    else expect(fs.readFileSync(runs, "utf8")).toMatch(/^(\(\))+$/);
  });

  test("tries the changes in what a test runs in another process, unless that cannot tell which one is on", async ({ expect }) => {
    const run = (options: string) => testOf(
      'import { execFileSync } from "node:child_process";',
      `test("greets", () => expect(execFileSync(process.execPath, ["src/main.ts", "bo"], { encoding: "utf8"${options} })).toBe("hi bo\\n"));`,
    );
    using repo = new Repo({
      "src/greet.ts": 'export const greet = (name: string) => {\n  const text = "hi " + name;\n  return text.length > 3 ? text : "";\n};\n',
      "src/main.ts": 'import { greet } from "./greet.ts";\nconsole.log(greet(process.argv[2]!));\n',
      "src/main.test.ts": run(""),
      "src/bare.test.ts": run(", env: {}"),
    });
    const expected = { '2: "hi " + name -> "hi "': "killed", "3: > -> >=": "survived", "3: text.length > 3 -> false": "killed" };
    const told = await repo.run(["run", "--json", "src/greet.ts:2-3", "--", "vitest", "run", "src/main.test.ts"]);
    expect(changes(told.stdout)).toMatchObject(expected);
    expect(told.stderr).not.toContain("by themselves");
    const bare = await repo.run(["run", "--json", "src/greet.ts:2-3", "--", "vitest", "run", "src/bare.test.ts"]);
    expect(changes(bare.stdout)).toMatchObject(expected);
    expect(bare.stderr).toContain("by themselves");
  });

  test("does not go on with what the type check finds wrong when the tests take long", async ({ expect }) => {
    const names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    using repo = new Repo({
      "tsconfig.json": TSCONFIG,
      "src/wait.ts": `export const wait = async (ms: number) => {\n${names.map((name) => `  const ${name}: number = 0;\n`).join("")}  await new Promise((resolve) => setTimeout(resolve, ms));\n  return [${names.join(", ")}].length;\n};\n`,
    });
    const runs = `${repo.dir}-runs`;
    repo.write({
      "src/wait.test.ts": testOf(
        'import { appendFileSync } from "node:fs";\nimport { wait } from "./wait.ts";',
        `test("waits", async () => {\n  appendFileSync(${JSON.stringify(runs)}, "x");\n  expect(await wait(4000)).toBe(8);\n});`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "src/wait.ts:2-9", "--sub-literal", " = 0", "--to", ' = "0"', "--", "vitest", "run"]);
    expect(Object.values(changes(stdout))).toEqual(names.map(() => "types"));
    // Once without a change, and with those that it had tried by then.
    expect(fs.readFileSync(runs, "utf8").length).toBeLessThan(8);
  });

  const steps = ["a", "b", "c", "d", "e", "f"];
  /** Each test notes in `waits`, if that is given, from when to when it waited for its process. */
  const waiting = (lock: string, waits = "") => ({
    "src/steps.ts": `export const steps = (names: string[]) => {\n${steps.map((name) => `  names.push("${name}");\n`).join("")}  return names;\n};\n`,
    "src/main.ts": 'import { steps } from "./steps.ts";\nconst [, , from, to] = process.argv;\nsetTimeout(() => console.log(steps([]).slice(Number(from), Number(to)).join()), 1500);\n',
    "src/steps.test.ts": testOf(
      'import { execFile } from "node:child_process";\nimport { appendFileSync, mkdirSync, rmdirSync } from "node:fs";\nimport { promisify } from "node:util";',
      `const run = async (from: number, to: number) => {
  const started = Date.now();
  ${lock && `mkdirSync("${lock}");`}
  try {
    return (await promisify(execFile)(process.execPath, ["src/main.ts", String(from), String(to)])).stdout.trim();
  } finally {
    ${lock && `rmdirSync("${lock}");`}
    ${waits && `appendFileSync(${JSON.stringify(waits)}, started + " " + Date.now() + "\\n");`}
  }
};
test("starts", async () => expect(await run(0, 2)).toBe("a,b"));
test("goes on", async () => expect(await run(2, 4)).toBe("c,d"));
test("says something", async () => expect(await run(0, 6)).toContain("a"));`,
    ),
  });
  // With the last ones gone, all that the tests ask for is still there.
  const said = { "2": "killed", "3": "killed", "4": "killed", "5": "killed", "6": "survived", "7": "survived" };
  const linesOf = (stdout: string) => Object.fromEntries(Object.entries(verdicts(stdout)).map(([line, verdict]) => [line.split(":")[1], verdict]));

  // With one worker its tests wait for more than 30 seconds one after another, as those of the next test do.
  test("spreads tests that wait for other processes over many workers", { timeout: 180_000 }, async ({ expect }) => {
    using repo = new Repo({ "a.txt": "" });
    const noted = `${repo.dir}-waits`;
    repo.commit(waiting("", noted));
    const { stdout, stderr } = await repo.run(["run", "--json", "--whole-lines", "--commit", "HEAD", "--exclude", "src/main.ts"]);
    expect(linesOf(stdout)).toMatchObject(said);
    const waits = fs.readFileSync(noted, "utf8").trim().split("\n").map((line) => line.split(" ").map(Number) as [number, number]);
    // Spread, some tests wait at the same moment. One worker runs them one after another.
    const atOnce = Math.max(...waits.map(([from]) => waits.filter(([other, until]) => other <= from && from < until).length));
    expect([atOnce > 1, stderr.includes("over many workers")]).toEqual([WORKERS > 1, WORKERS > 1]);
  });

  test.skipIf(WORKERS < 2)("tries a test again when its process hangs once while many workers share the tests", { timeout: 180_000 }, async ({ expect }) => {
    using repo = new Repo({ "a.txt": "" });
    const files = waiting("");
    // Each worker has a directory for temporary files of its own then.
    const hung = `${repo.dir}-hung`;
    const hang = `import fs from "node:fs";
const isNew = () => {
  try {
    return fs.writeFileSync(${JSON.stringify(hung)}, "", { flag: "wx" }) === undefined;
  } catch {
    return false;
  }
};
// Only with a change that no test notices.
if (!steps([]).includes("f") && JSON.parse(fs.readFileSync(".git/maomao-plan.json", "utf8")).spread && isNew()) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
`;
    repo.commit({ "vitest.config.ts": STARTS, ...files, "src/main.ts": files["src/main.ts"] + hang });
    const { stdout } = await repo.run(["run", "--json", "--whole-lines", "--commit", "HEAD", "--exclude", "src/main.ts", "--exclude", "vitest.config.ts"]);
    expect(linesOf(stdout)).toMatchObject(said);
    expect(fs.existsSync(hung)).toBe(true);
    expect(fs.readFileSync(path.join(repo.tmp, "../starts"), "utf8")).toBe("x");
  });

  // Its tests wait for more than 30 seconds one after another, which leaves little of the usual time while other tests run.
  test("does not trust many workers at once with tests that fail beside themselves", { timeout: 180_000 }, async ({ expect }) => {
    using repo = new Repo({ "a.txt": "" });
    repo.commit(waiting("lock"));
    const { stdout } = await repo.run(["run", "--json", "--whole-lines", "--commit", "HEAD", "--exclude", "src/main.ts"]);
    expect(linesOf(stdout)).toMatchObject(said);
  });

  test("leaves no process behind that does not end with a change", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "" });
    const mark = `maomao-left-${process.pid}`;
    repo.commit({
      "src/main.ts": "const timer = setInterval(() => {}, 100);\nsetTimeout(() => {\n  clearInterval(timer);\n}, 300);\n",
      "src/main.test.ts": testOf(
        'import { spawn } from "node:child_process";',
        `test("ends", async () => {
  // One in a session of its own does not end with the process that started it.
  const child = spawn(process.execPath, ["src/main.ts", "${mark}"], { detached: true });
  expect(await new Promise((resolve) => child.once("close", resolve))).toBe(0);
});`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "--whole-lines", "--commit", "HEAD"]);
    expect(linesOf(stdout)).toMatchObject({ "3": "killed" });
    const left = spawnSync("ps", ["-Awwo", "command="], { encoding: "utf8" }).stdout.split("\n").filter((command) => command.endsWith(`src/main.ts ${mark}`));
    expect(left).toEqual([]);
  });

  test.for([
    ["many workers", {}],
    ["one worker", ONE_WORKER],
  ] as const)("gives a test up early whose processes take more and more memory with a change, with %s", async ([, env], { expect }) => {
    using repo = new Repo({ "a.txt": "" });
    // With the change, the process is over what it may take after a few turns of its timer, and stops at 1.5 GB.
    // It holds bytes that do not compress and keeps reading them: a machine that is short of memory puts away
    // what is not in use, and then that does not count. The test may take longer than the usual 5 seconds, so
    // that it is the program that gives it up.
    repo.commit({
      "src/main.ts": `import { randomFillSync } from "node:crypto";
const kept = [];
let [left, seen] = [20, 0];
const timer = setInterval(() => {
  left -= 1;
  if (left === 0) clearInterval(timer);
  if (left < 0 && kept.length < 24) kept.push(randomFillSync(new Uint8Array(64_000_000)));
  for (const part of kept) for (let at = 0; at < part.length; at += 4096) seen += part[at];
}, 50);
`,
      "src/main.test.ts": testOf(
        'import { spawn } from "node:child_process";',
        `test("ends", { timeout: 30_000 }, async () => {
  const child = spawn(process.execPath, ["src/main.ts"]);
  expect(await new Promise((resolve) => child.once("close", resolve))).toBe(0);
});`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "--whole-lines", "--commit", "HEAD"], undefined, env);
    const { verdict, failed } = JSON.parse(stdout).lines.find(({ line }: { line: number }) => line === 6);
    expect(verdict).toBe("killed");
    expect(failed[0].message).toMatch(/^Error: Test took more than \d+ MiB/);
  });

  test("ends the processes of a test that it gives up before the next test", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "" });
    const noted = `${repo.dir}-there`;
    const mark = `maomao-there-${process.pid}`;
    repo.commit({
      "src/main.ts": "const timer = setInterval(() => {}, 100);\nsetTimeout(() => {\n  clearInterval(timer);\n}, 300);\n",
      "src/main.test.ts": testOf(
        'import { spawn, spawnSync } from "node:child_process";\nimport { appendFileSync } from "node:fs";',
        `test("ends", async () => {
  const child = spawn(process.execPath, ["src/main.ts", "${mark}"]);
  expect(await new Promise((resolve) => child.once("close", resolve))).toBe(0);
});
test("looks", () => {
  const { stdout } = spawnSync("ps", ["-Awwo", "command="], { encoding: "utf8" });
  appendFileSync(${JSON.stringify(noted)}, stdout.split("\\n").filter((command) => command.endsWith("src/main.ts ${mark}")).length + "\\n");
});`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "--whole-lines", "--commit", "HEAD"], undefined, ONE_WORKER);
    expect(linesOf(stdout)).toMatchObject({ "3": "killed" });
    expect(new Set(fs.readFileSync(noted, "utf8").trim().split("\n"))).toEqual(new Set(["0"]));
  });

  test("does not give a test up for the memory of processes that it left behind before", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "" });
    const noted = `${repo.dir}-runs`;
    repo.commit({
      "src/main.ts": `import { randomFillSync } from "node:crypto";
const kept = randomFillSync(new Uint8Array(150_000_000));
const unused = [1];
unused.push(2);
unused.push(3);
unused.push(4);
console.log("ready");
let seen = 0;
const reading = setInterval(() => {
  for (let at = 0; at < kept.length; at += 4096) seen += kept[at];
}, 50);
setTimeout(() => clearInterval(reading), 8000);
`,
      // Each run takes longer than the one before it, which is when the memory counts.
      "src/main.test.ts": testOf(
        'import { spawn } from "node:child_process";\nimport { appendFileSync, statSync } from "node:fs";',
        `test("is ready", { timeout: 30_000 }, async () => {
  appendFileSync(${JSON.stringify(noted)}, "x");
  const child = spawn(process.execPath, ["src/main.ts"], { detached: true });
  expect(String(await new Promise((resolve) => child.stdout.once("data", resolve)))).toBe("ready\\n");
  await new Promise((resolve) => setTimeout(resolve, 300 * Math.min(1 + statSync(${JSON.stringify(noted)}).size, 6)));
});`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "--whole-lines", "src/main.ts:4-6", "--", "vitest", "run"], undefined, ONE_WORKER);
    expect(linesOf(stdout)).toEqual({ "4": "survived", "5": "survived", "6": "survived" });
  });

  test("goes on without a change that a test does not end with", async ({ expect }) => {
    const source = `export const steps = () => {
  return 3;
};
export const add = (a: number, b: number) => {
  let sum = a;
  for (let i = 0; i < b; i++) sum++;
  return sum;
};
`;
    using repo = new Repo({
      "src/steps.ts": source,
      "src/walk.ts": 'import { steps } from "./steps.ts";\nexport const walk = () => {\n  const most = steps();\n  let at = 0;\n  while (at !== most) at++;\n  return at;\n};\n',
      "src/steps.test.ts": testOf(
        'import { add } from "./steps.ts";\nimport { walk } from "./walk.ts";',
        'test("walks", () => expect(walk()).toBe(3));\ntest("adds", () => expect(add(1, 2)).toBe(3));',
      ),
    });
    const subs = [["return 3", "return -1"], ["sum = a", "sum = 0"], ["i++", "i--"]].flatMap(([from, to]) => ["--sub-literal", from!, "--to", to!]);
    const { stdout } = await repo.run(["run", "--json", "src/steps.ts:1-8", ...subs, "--", "vitest", "run"]);
    expect(changes(stdout)).toEqual({ "2: return 3 -> return -1": "timeout", "5: sum = a -> sum = 0": "killed", "6: i++ -> i--": "timeout" });
    expect(repo.processes()).toEqual([]);
  });

  test.for([
    ["one after another", []],
    ["by itself", ["--", "vitest", "run", "--retry=0"]],
    ["by itself in a Vitest of its own", ["--", "npx", "vitest", "run", "--pool=vmThreads"]],
  ] as const)("reads what a test says that has half of a character in it, with each change %s", async ([, more], { expect }) => {
    using repo = new Repo({
      "src/half.ts": 'export const half = () => "\\ud83d";\n',
      "src/half.test.ts": testOf('import { half } from "./half.ts";', 'test("is half", () => {\n  if (half() !== "\\ud83d") throw new Error(`not \\ud83d but ${half()}`);\n});'),
    });
    const { stdout } = await repo.run(["run", "--json", "src/half.ts", ...more]);
    expect(changes(stdout)).toMatchObject({ '1: "\\ud83d" -> ""': "killed" });
    expect(stdout).toContain("not \ufffd but");
  });

  test("tries a change in a process in which a test takes away what Node gives", async ({ expect }) => {
    const program = (rest: string) => `globalThis.process = undefined;\nconst { one } = await import("./src/one.ts");\n${rest}`;
    using repo = new Repo({
      "src/one.ts": "export const one = () => 1;\nexport const two = () => 2;\n",
      "src/one.test.ts": testOf(
        'import { execFileSync } from "node:child_process";\nimport { two } from "./one.ts";',
        `test("is one", () => expect(String(execFileSync(process.execPath, ["--input-type=module", "--eval", ${JSON.stringify(program("console.log(one());"))}]))).toBe("1\\n"));\ntest("is two", () => expect(two()).toBe(2));`,
      ),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/one.ts"]);
    expect(changes(stdout)).toEqual({ "1: 1 -> 2": "killed", "2: 2 -> 3": "killed" });
    expect(stderr).not.toContain("failing without a change");
  });

  test.for(["skip", "todo"] as const)("needs no run by itself for a test file that has nothing but a test.%s", async (kind, { expect }) => {
    using repo = new Repo({
      "src/table.ts": "const make = (size: number) => {\n  const table: number[] = [];\n  for (let at = 0; at < size; at++) table.push(at * 2);\n  return table;\n};\nexport const table = make(4);\n",
      "src/table.test.ts": testOf('import { table } from "./table.ts";', 'test("is long", () => expect(table.length).toBeGreaterThan(2));'),
      "src/later.test.ts": testOf('import { table } from "./table.ts";', `test.${kind}("is right"${kind === "skip" ? ", () => expect(table).toEqual([0, 2, 4, 6])" : ""});\nvoid [table, beforeAll, expect];`),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/table.ts"]);
    expect(changes(stdout)).toMatchObject({ "3: 2 -> 3": "survived", "3: < -> <=": "survived", "3: 0 -> 1": "survived" });
    expect(stderr).toContain("with test files that load again");
    expect(stderr).not.toContain("by themselves");
  });

  test("goes on with the other test files while one does not end with a change", async ({ expect }) => {
    using repo = new Repo({
      "src/steps.ts": "export const steps = () => {\n  return 3;\n};\nexport const add = (a: number, b: number) => {\n  return a + b;\n};\nexport const less = (a: number) => {\n  return a - 1;\n};\n",
      "src/walk.ts": 'import { steps } from "./steps.ts";\nexport const walk = () => {\n  const most = steps();\n  let at = 0;\n  while (at !== most) at++;\n  return at;\n};\n',
      "src/steps.test.ts": testOf(
        'import { add, less } from "./steps.ts";\nimport { walk } from "./walk.ts";',
        'test("adds", () => expect(add(1, 2)).toBe(3));\ntest("walks", () => expect(walk()).toBe(3));\ntest("takes away", () => expect(less(3)).toBe(2));',
      ),
      "src/long.test.ts": testOf(
        'import { appendFileSync } from "node:fs";\nimport { less } from "./steps.ts";',
        'appendFileSync("loads", "x");\ntest("takes long", () => new Promise((resolve) => setTimeout(resolve, 7000)), 30_000);\ntest("is there", () => expect(less).toBeTypeOf("function"));',
      ),
    });
    const loads = path.join(repo.dir, "loads");
    fs.writeFileSync(loads, "");
    const long = fs.readFileSync(path.join(repo.dir, "src/long.test.ts"), "utf8").replace('"loads"', JSON.stringify(loads));
    repo.commit({ "src/long.test.ts": long });
    const subs = [["return 3", "return -1"], ["a + b", "a - b"], ["a - 1", "a + 1"]].flatMap(([from, to]) => ["--sub-literal", from!, "--to", to!]);
    const { stdout } = await repo.run(["run", "--json", "src/steps.ts", ...subs]);
    expect(changes(stdout)).toEqual({ "2: return 3 -> return -1": "timeout", "5: a + b -> a - b": "killed", "8: a - 1 -> a + 1": "killed" });
    expect(fs.readFileSync(loads, "utf8")).toBe("x");
    expect(repo.processes()).toEqual([]);
  });

  test("ends each loop that goes on for good where it is", async ({ expect }) => {
    const names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    const loops = names.map((name) => `export const ${name} = (n: number) => {\n  let at = 0;\n  while (at < n) at++;\n  do {\n    at += 1;\n  } while (at < n + 2);\n  return at;\n};\n`);
    using repo = new Repo({
      "src/loops.ts": loops.join(""),
      "src/loops.test.ts": testOf(`import { ${names.join(", ")} } from "./loops.ts";`, `test.each([${names.join(", ")}])("counts", (count) => expect(count(3)).toBe(5));`),
    });
    const subs = [["at++", "at--"], ["at += 1", "at += 0"]].flatMap(([from, to]) => ["--sub-literal", from!, "--to", to!]);
    const { stdout, stderr } = await repo.run(["run", "--json", "src/loops.ts", ...subs]);
    const found = (JSON.parse(stdout) as { lines: { verdict: string }[] }).lines.map(({ verdict }) => verdict);
    expect(found).toEqual(Array.from({ length: 16 }, () => "timeout"));
    expect(stderr).not.toContain("with the tests that run them");
  });

  const COUNTS = ["a", "b", "c", "d", "e", "f"].map((name) => `export const ${name} = (n: number) => {\n  let at = 0;\n  while (at < n) at++;\n  return at;\n};\n`).join("");
  const CALLS = 'import * as counts from "./counts.ts";\nexport const call = (name: string) => counts[name as "a"](3);\n';
  const SLOW = `import { one } from "./one.ts";\nconst wait = () => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 2);\n`;

  test.for([
    [
      "takes its time",
      { "src/counts.ts": SLOW + COUNTS.replaceAll("at++;", "{ wait(); at += one; }"), "src/one.ts": "export const one = 1;\n" },
      'import { call } from "./call.ts";',
      "call(name)",
    ],
    [
      "runs in another process",
      { "src/counts.ts": COUNTS, "src/main.ts": 'import { call } from "./call.ts";\nconsole.log(call(process.argv[2]!));\n' },
      'import { execFileSync } from "node:child_process";',
      'Number(execFileSync(process.execPath, ["src/main.ts", name], { encoding: "utf8" }))',
    ],
  ] as const)("ends each loop that goes on for good also when it %s", { timeout: 120_000 }, async ([, files, imports, count], { expect }) => {
    using repo = new Repo({
      ...files,
      "vitest.config.ts": STARTS,
      "src/call.ts": CALLS,
      "src/counts.test.ts": testOf(imports, `test.each(["a", "b", "c", "d", "e", "f"])("counts %s", (name) => expect(${count}).toBe(3));`),
    });
    const { stdout } = await repo.run(["run", "--json", "src/counts.ts", "--sub-literal", "at < n", "--to", "true", "--", "vitest", "run"]);
    expect(Object.values(changes(stdout))).toEqual(Array.from({ length: 6 }, () => "timeout"));
    expect(fs.readFileSync(path.join(repo.tmp, "../starts"), "utf8")).toBe("x");
  });

  test("tries the changes in what a global setup makes of the code, apart from what runs in the setup itself", async ({ expect }) => {
    using repo = new Repo({
      ".gitignore": "dist\n",
      "vitest.config.ts": STARTS.replace("{}", '{ test: { globalSetup: "test/setup.ts" } }'),
      "src/size.ts": "export const double = (n: number) => n * 2;\nexport const half = (n: number) => n / 2;\nexport const most = (n: number) => Math.max(n, 9);\n",
      // Nothing but the copy tells that the setup reads the file.
      "test/setup.ts": `import { execFileSync } from "node:child_process";
import fs from "node:fs";
export default () => {
  fs.mkdirSync("dist", { recursive: true });
  execFileSync("cp", ["src/size.ts", "dist/size.ts"]);
  process.env.MOST = String(execFileSync(process.execPath, ["-e", "import('./src/size.ts').then(({ most }) => console.log(most(5)))"])).trim();
};
`,
      "test/size.test.ts": testOf(
        'import { double, half } from "../dist/size.ts";',
        'test("doubles", () => expect(double(2)).toBe(4));\ntest("halves", () => expect(half(0)).toBe(0));\ntest("has the most", () => expect(process.env.MOST).toBe("9"));',
      ),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/size.ts", "--sub-literal", "n * 2", "--to", "n * 3", "--sub-literal", "n / 2", "--to", "n / 3", "--sub-literal", "9", "--to", "8", "--", "vitest", "run"]);
    expect(changes(stdout)).toEqual({ "1: n * 2 -> n * 3": "killed", "2: n / 2 -> n / 3": "survived", "3: 9 -> 8": "killed" });
    expect(stderr).toContain("trying up to 1 of them by themselves");
  });

  test("does not wait for a test that has nothing left to wait for, unless it only seems so", async ({ expect }) => {
    const names = ["a", "b", "c", "d", "e", "f"];
    using repo = new Repo({
      "src/wait.ts": names.map((name) => `export const ${name} = (done: () => void) => void setTimeout(done, 1);\n`).join("") + "export const pause = (ms: number) => ms * 1;\n",
      "src/wait.test.ts": testOf(
        'import * as wait from "./wait.ts";',
        `test.each(${JSON.stringify(names)})("waits %s", (name) => new Promise<void>((resolve) => wait[name as "a"](resolve)));`,
      ),
      // Nothing in the list of what is active tells of a thread that waits.
      "src/pause.test.ts": testOf(
        'import { Worker } from "node:worker_threads";\nimport { pause } from "./wait.ts";',
        `test("has a thread wait", async () => {
  const thread = new Worker("Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, require('node:worker_threads').workerData)", { eval: true, workerData: pause(1) });
  await new Promise((resolve) => thread.on("exit", resolve));
});`,
      ),
    });
    const subs = [["setTimeout(done, 1)", "0"], ["ms * 1", "ms * 700"]].flatMap(([from, to]) => ["--sub-literal", from!, "--to", to!]);
    const since = performance.now();
    const { stdout } = await repo.run(["run", "--json", "src/wait.ts", ...subs], undefined, ONE_WORKER);
    expect(Object.values(changes(stdout))).toEqual([...names.map(() => "killed"), "survived"]);
    // Each would take two seconds otherwise.
    expect(performance.now() - since).toBeLessThan(names.length * 2000);
  });

  test.for([
    ["a timer", "await new Promise((resolve) => setTimeout(resolve, pause(1)));"],
    ["what blocks it, and then a timer", "await 0;\n  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, pause(1));\n  await new Promise((resolve) => setTimeout(resolve, 20));"],
  ] as const)("waits for %s that only takes longer with a change", async ([, waits], { expect }) => {
    using repo = new Repo({
      "src/pause.ts": "export const pause = (ms: number) => ms * 1;\n",
      "src/pause.test.ts": testOf('import { pause } from "./pause.ts";', `test("waits", async () => {\n  ${waits}\n});`),
    });
    for (const command of [[], ["--", "vitest", "run"]]) {
      const { stdout } = await repo.run(["run", "--json", "src/pause.ts", "--sub-literal", "ms * 1", "--to", "ms * 1700", ...command]);
      expect(Object.values(changes(stdout))).toEqual(["survived"]);
    }
  });

  test.for([4, 24])("does not wait for that either when it loads the file with each of %i changes", async (count, { expect }) => {
    const names = Array.from({ length: count }, (_, at) => `n${at}`);
    using repo = new Repo({
      "src/wait.ts": `const sizes = {\n${names.map((name) => `  ${name}: 1,\n`).join("")}};\nexport const wait = (name: "n0", done: () => void) => void (sizes[name] === 1 && setTimeout(done, 1));\n`,
      "src/wait.test.ts": testOf(
        'import { wait } from "./wait.ts";',
        `test.each(${JSON.stringify(names)})("waits %s", (name) => new Promise<void>((resolve) => wait(name as "n0", resolve)));`,
      ),
    });
    const { stdout } = await repo.run(["run", "--json", `src/wait.ts:2-${count + 1}`, "--sub-literal", ": 1", "--to", ": 2", "--", "vitest", "run", "--bail", "1"]);
    expect(Object.values(changes(stdout))).toEqual(names.map(() => "killed"));
    // Each waited for its five seconds before.
    expect(stdout.match(/with nothing left to wait for/g)?.length).toBeGreaterThanOrEqual(count);
    expect(stdout).not.toMatch(/timed out in 5000ms/);
  });

  test.for([
    ["once with a change", 1, "change && size(3) === 3"],
    ["twice in a row with a change", 2, "change && size(3) === 3"],
    ["once without one", 1, "!change"],
    ["once with a change that the file loads with", 1, 'change && size(3) === 3 && JSON.parse(fs.readFileSync(".git/maomao-plan.json", "utf8")).pairs.length > 0'],
  ] as const)("tries again when a process that a test waits for hangs %s", { timeout: 60_000 }, async ([, times, when], { expect }) => {
    using repo = new Repo({
      "vitest.config.ts": STARTS,
      "src/size.ts": "export const size = (n: number) => n * 1;\n",
      "src/main.ts": `import fs from "node:fs";
import { size } from "./size.ts";
const [change] = JSON.parse(process.env.MAOMAO_RUN ?? "[[0]]")[0];
const isNew = (_, at) => {
  try {
    return fs.writeFileSync(process.env.TMPDIR + "/../../hung" + (at + 1), "", { flag: "wx" }) === undefined;
  } catch {
    return false;
  }
};
if ((${when}) && Array.from({ length: ${times} }).some(isNew)) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
console.log(size(3));
`,
      "src/main.test.ts": testOf('import { execFileSync } from "node:child_process";', 'test("prints", () => expect(String(execFileSync(process.execPath, ["src/main.ts"]))).toBe("3\\n"));'),
    });
    const subs = ["n / 1", "n + 1"].flatMap((to) => ["--sub-literal", "n * 1", "--to", to]);
    const { stdout, stderr } = await repo.run(["run", "--json", "src/size.ts:1", ...subs, "--", "vitest", "run"]);
    expect(fs.existsSync(path.join(repo.tmp, `../hung${times}`))).toBe(true);
    expect(changes(stdout)).toEqual({ "1: n * 1 -> n / 1": "survived", "1: n * 1 -> n + 1": "killed" });
    expect(stderr).not.toContain("by themselves");
    expect(fs.readFileSync(path.join(repo.tmp, "../starts"), "utf8")).toBe("x");
  });

  test("tries one change after another where Vite loads the files as for a browser", async ({ expect }) => {
    using repo = new Repo({
      // As that of jsdom does.
      "environment.mjs": 'export default { name: "page", viteEnvironment: "client", setup: () => ({ teardown() {} }) };\n',
      "vitest.config.ts": 'export default { test: { environment: "./environment.mjs" } };\n',
      "src/size.ts": "export const size = (n: number) => n * 1;\n",
      "src/size.test.ts": testOf('import { size } from "./size.ts";', 'test("knows sizes", () => expect(size(3)).toBe(3));'),
    });
    const subs = ["n / 1", "n + 1"].flatMap((to) => ["--sub-literal", "n * 1", "--to", to]);
    const { stdout, stderr } = await repo.run(["run", "--json", "src/size.ts", ...subs]);
    expect(changes(stdout)).toEqual({ "1: n * 1 -> n / 1": "survived", "1: n * 1 -> n + 1": "killed" });
    expect(stderr).not.toContain("with the tests that run them");
  });

  test.for([
    ["a parameter that is a property too", "constructor(public readonly size: number) {"],
    ["a property", "size = 3;\n  constructor(size: number) {"],
  ] as const)("has a class work without a change that sets %s after it calls that of its parent", async ([, start], { expect }) => {
    using repo = new Repo({
      "tsconfig.json": '{"compilerOptions":{"target":"ES2021","useDefineForClassFields":false,"strict":true}}\n',
      "src/large.ts": `export class Large extends Error {\n  ${start}\n    const text = "has " + size;\n    super(text);\n  }\n}\n`,
      "src/large.test.ts": testOf('import { Large } from "./large.ts";', 'test("tells its size", () => expect([new Large(3).size, new Large(3).message]).toEqual([3, "has 3"]));'),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/large.ts"]);
    expect(stderr).not.toMatch(/failing without a change|with the tests that run them/);
    const found = changes(stdout);
    expect(found).toMatchObject({ [`${start.startsWith("size") ? 4 : 3}: "has " -> ""`]: "killed" });
    expect(Object.values(found)).not.toContain("survived");
  });

  test("does not take a loop for one without an end when something else keeps it from going on", async ({ expect }) => {
    using repo = new Repo({
      "src/walk.ts": "export const walk = (wait: () => void) => {\n  let steps = 0;\n  for (let at = 0; at < 300000; at += 300000) if (++steps === 150000) wait();\n  return steps > 0;\n};\n",
      "src/walk.test.ts": testOf(
        'import { walk } from "./walk.ts";',
        'test("arrives", () => expect(walk(() => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 400))).toBe(true));',
      ),
    });
    const { stdout } = await repo.run(["run", "--json", "src/walk.ts:3", "--sub-literal", "at += 300000", "--to", "at += 1"]);
    expect(Object.values(changes(stdout))).toEqual(["survived"]);
  });

  test("goes on without many changes that tests do not end with", async ({ expect }) => {
    const names = ["a", "b", "c", "d", "e", "f", "g"];
    using repo = new Repo({
      "src/most.ts": names.map((name) => `export const ${name} = () => {\n  return 3;\n};\n`).join(""),
      "src/walk.ts": "export const walk = (most: number) => {\n  let at = 0;\n  while (at !== most) at++;\n  return at;\n};\n",
      // The last one is tried once the others are left out.
      ...Object.fromEntries(
        names.slice(0, -1).map((name) => [
          `src/${name}.test.ts`,
          testOf(
            `import { g, ${name} } from "./most.ts";\nimport { walk } from "./walk.ts";`,
            `test("walks", () => expect(walk(${name}())).toBe(3));\n${name === "f" ? 'test("walks on", () => expect(walk(g())).toBe(3));' : ""}`,
          ),
        ]),
      ),
    });
    const { stdout, stderr } = await repo.run(["run", "--json", "src/most.ts", "--sub-literal", "return 3", "--to", "return -1"]);
    expect(Object.values(changes(stdout))).toEqual(names.map(() => "timeout"));
    expect(stderr).not.toContain("with the tests that run them");
  });
});
