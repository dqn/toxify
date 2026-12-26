import fs from "node:fs";
import { describe, expect, test } from "vitest";
import { Repo } from "./repo.ts";

const base = {
  "src/add.ts": "export const add = (a: number, b: number) => a + b;\n",
  "src/add.test.ts": `import { expect, test } from "vitest";\nimport { add } from "./add.ts";\ntest("adds", () => {\n  expect(add(1, 2)).toBe(3);\n});\n`,
};
const GUARDED = `export const add = (a: number, b: number) => {
  // Too large to be exact.
  if (a > 1e15) throw new Error("too large");

  return a + b;
};
`;
const CLAMPS = `test("adds more", () => {\n  expect(add(2, 2)).toBe(4);\n});\n`;

const TSCONFIG =
  '{"compilerOptions":{"strict":true,"module":"nodenext","allowImportingTsExtensions":true,"noEmit":true,"types":["node"],"skipLibCheck":true}}\n';

type Json = { lines: { file: string; line: number; change?: { from: string; to: string }; verdict: string }[] };
const verdicts = (stdout: string) =>
  Object.fromEntries((JSON.parse(stdout) as Json).lines.filter((l) => !l.change).map((l) => [`${l.file}:${l.line}`, l.verdict]));
const changes = (stdout: string) =>
  Object.fromEntries(
    (JSON.parse(stdout) as Json).lines.flatMap((l) => (l.change ? [[`${l.line}: ${l.change.from} -> ${l.change.to}`, l.verdict]] : [])),
  );

describe.concurrent("karaburi lines", () => {
  test("names the added lines that the change's tests pass without", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });

    const text = await repo.run(["lines", "HEAD"]);
    expect(text.stdout).toContain('src/add.ts:3 if (a > 1e15) throw new Error("too large");');
    expect(text.stdout).not.toContain("return a + b");
    expect(text.stderr).not.toContain("Warning");
    expect(text.status).toBe(1);

    const json = await repo.run(["lines", "--json", "HEAD"]);
    expect(verdicts(json.stdout)).toEqual({
      "src/add.ts:1": "skipped",
      "src/add.ts:2": "skipped",
      "src/add.ts:3": "survived",
      "src/add.ts:5": "killed",
      "src/add.ts:6": "skipped",
    });
    expect(repo.git("status", "--porcelain")).toBe("");
    expect(repo.read("src/add.ts")).toBe(GUARDED);
    expect(fs.readdirSync(repo.tmp)).toEqual([]);
  });

  test("tries any file with any command", async ({ expect }) => {
    const check = `import fs from "node:fs";\nif (!fs.readFileSync("ci/config.yml", "utf8").includes("retries: 3")) process.exit(1);\n`;
    using repo = new Repo({ "ci/check.mjs": check, "ci/config.yml": "name: ci\nretries: 3\n" });
    repo.commit({ "ci/config.yml": "name: ci\n# Flaky network.\nretries: 3 # three\ncache: true\n" });

    const { stdout, status } = await repo.run(["lines", "--json", "HEAD", "--", "node", "ci/check.mjs"]);
    expect(verdicts(stdout)).toEqual({
      "ci/config.yml:2": "skipped",
      "ci/config.yml:3": "killed",
      "ci/config.yml:4": "survived",
    });
    expect(status).toBe(1);
  });

  test("counts a line that only the type check needs as killed", async ({ expect }) => {
    using repo = new Repo({ ...base, "tsconfig.json": TSCONFIG });
    const wrong = `const wrong: string = 1;\n`;
    repo.commit({ "src/add.ts": wrong + base["src/add.ts"] });
    const typed = `${wrong}const sizes: { small: number; large: number } = {\n  small: 1,\n  large: 2,\n};\nexport const add = (a: number, b: number) => a + b + sizes.small - 1;\n`;
    const unneeded = `Object.freeze(sizes);\n`;
    repo.commit({ "src/add.ts": typed + unneeded, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });

    const { stdout, status } = await repo.run(["lines", "--json", "HEAD"]);
    expect(verdicts(stdout)).toMatchObject({
      "src/add.ts:3": "killed",
      "src/add.ts:4": "types",
      "src/add.ts:7": "survived",
    });
    expect(status).toBe(1);
  });

  test("stops a run that hangs without a line, and what it started", async ({ expect }) => {
    using repo = new Repo({ "count.mjs": "export const count = () => 3;\n" });
    const loop = "export const count = () => {\n  let i = 0;\n  while (i < 3) {\n    i += 1;\n  }\n  return i;\n};\n";
    const check = `import { spawnSync } from "node:child_process";\nconst run = 'import("./count.mjs").then((m) => process.exit(m.count() === 3 ? 0 : 1)); // ${repo.dir}';\nprocess.exit(spawnSync(process.execPath, ["-e", run], { stdio: "inherit" }).status ?? 1);\n`;
    repo.commit({ "count.mjs": loop, "check.test.mjs": check });

    const { stdout, status } = await repo.run(["lines", "--json", "--timeout", "2", "HEAD", "--", "node", "check.test.mjs"]);
    expect(verdicts(stdout)).toMatchObject({ "count.mjs:4": "timeout", "count.mjs:6": "killed" });
    expect(status).toBe(0);
    expect(repo.processes()).toEqual([]);
  });

  test("cannot tell when the command fails with every line in place", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": GUARDED });

    const failing = await repo.run(["lines", "HEAD", "--", "node", "-e", "console.log('no luck'); process.exit(3)"]);
    expect(failing.stderr).toContain("no luck");
    expect(failing.status).toBe(2);

    const missing = await repo.run(["lines", "HEAD", "--", "no-such-command"]);
    expect(missing.stderr).toContain("no-such-command");
    expect(missing.status).toBe(2);

    const noTests = await repo.run(["lines", "HEAD"]);
    expect(noTests.stderr).toContain("changes no test");
    expect(noTests.status).toBe(2);
  });

  test("tries the files in the current directory, with its own commands on the PATH", async ({ expect }) => {
    using repo = new Repo({ "a/x.js": "export {};\n", "b/x.js": "export {};\n" });
    repo.commit({ "a/x.js": "export {};\nglobalThis.a = 1;\n", "b/x.js": "export {};\nglobalThis.b = 1;\n" });

    const { stdout, stderr, status } = await repo.run(["lines", "--json", "HEAD", "--", "vitest", "--version"], "a");
    expect(verdicts(stdout)).toEqual({ "a/x.js:2": "survived" });
    expect(stderr).toContain("outside the current directory: b/x.js");
    expect(status).toBe(1);
  });

  test("sums up in text, and leaves out a file the change deletes", async ({ expect }) => {
    using repo = new Repo({ ...base, "src/old.ts": "export {};\n" });
    repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS, "src/old.ts": null });
    const { stdout } = await repo.run(["lines", "HEAD"]);
    expect(stdout.split("\n\n")[1]).toBe("2 added line(s) tried: 1 needed, 1 not needed for the command to pass\n");

    repo.commit({ "src/add.ts": `// Adds.\n${GUARDED}` });
    const comment = await repo.run(["lines", "HEAD"]);
    expect(comment.stdout).toBe("HEAD adds no line to try here\n");
    expect(comment.status).toBe(0);
  });

  test("works from a Git hook of another repository", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });
    using other = new Repo({});
    const { status, stderr } = await repo.run(["lines", "HEAD"], ".", { GIT_DIR: `${other.dir}/.git`, GIT_WORK_TREE: other.dir });
    expect(stderr).toContain("trying 2 line(s)");
    expect(status).toBe(1);
  });

  test("changes the conditions and arguments of the lines the tests need", async ({ expect }) => {
    using repo = new Repo(base);
    const strict = `export const add = (a: number, b: number, strict = true) => {
  if (strict && a > 1e15) {
    throw new Error("too large");
  }
  if (b > 1e15 && strict) console.log("large");
  return Math.max(a + b, -1e15);
};
`;
    const throws = `test("limits", () => {\n  expect(() => add(1e16, 0)).toThrow("too large");\n});\n`;
    repo.commit({ "src/add.ts": strict, "src/add.test.ts": base["src/add.test.ts"] + throws });

    const json = await repo.run(["lines", "--json", "HEAD"]);
    expect(verdicts(json.stdout)).toMatchObject({ "src/add.ts:2": "skipped", "src/add.ts:5": "survived", "src/add.ts:6": "killed" });
    expect(changes(json.stdout)).toEqual({
      "2: && -> ||": "killed",
      "2: strict && a > 1e15 -> strict": "killed",
      "2: strict && a > 1e15 -> a > 1e15": "survived",
      "2: strict && a > 1e15 -> true": "killed",
      "2: strict && a > 1e15 -> false": "killed",
    });

    const text = await repo.run(["lines", "HEAD"]);
    expect(text.stdout).toBe(
      [
        " ✗ src/add.ts:2 if (strict && a > 1e15) {",
        "     with `strict && a > 1e15` replaced by `a > 1e15`",
        ' ✗ src/add.ts:5 if (b > 1e15 && strict) console.log("large");',
        "",
        "3 added line(s) tried: 2 needed, 1 not needed for the command to pass",
        "5 change(s) to conditions and arguments: 4 noticed, 1 not noticed",
        "",
      ].join("\n"),
    );
    expect(text.status).toBe(1);

    const whole = await repo.run(["lines", "--json", "--whole-lines", "HEAD"]);
    expect(changes(whole.stdout)).toEqual({});
    expect(verdicts(whole.stdout)).toEqual(verdicts(json.stdout));
  });

  test("fails for a change alone, and leaves one that only the type check notices", async ({ expect }) => {
    using repo = new Repo({ ...base, "tsconfig.json": TSCONFIG });
    const size = `export const add = (a: number, b: number, unit?: string) => {
  const sum = a + b;
  return unit !== undefined ? sum + unit.length : sum;
};
`;
    repo.commit({ "src/add.ts": size, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });

    const { stdout, status } = await repo.run(["lines", "--json", "HEAD"]);
    expect(Object.values(verdicts(stdout))).not.toContain("survived");
    expect(changes(stdout)).toEqual({
      "3: unit !== undefined -> true": "killed",
      "3: unit !== undefined -> false": "types",
      "3: !== -> ===": "killed",
    });
    expect(status).toBe(0);
  });

  test.each([
    ["two changes", ["HEAD", "HEAD~1"], "expected one commit or range"],
    ["no command after --", ["HEAD", "--"], "expected a command"],
    ["a timeout that is no number", ["--timeout", "soon"], "--timeout takes seconds"],
    ["an unknown option", ["--nope"], "--nope"],
  ])("rejects %s", async (_, args, message) => {
    using repo = new Repo(base);
    const { status, stderr } = await repo.run(["lines", ...args]);
    expect(stderr).toContain(message);
    expect(status).toBe(2);
  });
});
