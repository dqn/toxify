import fs from "node:fs";
import path from "node:path";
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

const withoutIds = (stdout: string) => stdout.replace(/ \[[0-9a-f]{8}\]$/gm, "");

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

    const { stdout, status } = await repo.run(["lines", "--json", "--whole-lines", "--timeout", "2", "HEAD", "--", "node", "check.test.mjs"]);
    expect(verdicts(stdout)).toMatchObject({ "count.mjs:4": "timeout", "count.mjs:6": "killed" });
    expect(status).toBe(0);
    expect(repo.processes()).toEqual([]);
  });

  test("stops what a command leaves running, even with its output open", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "a\n" });
    const left = `setTimeout(() => {}, 20_000); // ${repo.dir}`;
    const leave = `require("node:child_process").spawn(process.execPath, ["-e", ${JSON.stringify(left)}], { stdio: "inherit" }).unref();`;
    const started = Date.now();
    const { stdout } = await repo.run(["lines", "--json", "a.txt:1", "--", "node", "-e", leave]);
    expect(verdicts(stdout)).toEqual({ "a.txt:1": "survived" });
    expect(Date.now() - started).toBeLessThan(15_000);
    expect(repo.processes()).toEqual([]);
  });

  test("runs a command that names the checkout by its full path on the copy", async ({ expect }) => {
    using repo = new Repo({ "a b/x.txt": "1\n2\n" });
    const file = path.join(repo.dir, "a b/x.txt");
    const check = `process.exit(require("fs").readFileSync(process.argv[1].replace("--file=", ""), "utf8").includes("2") ? 0 : 1)`;
    for (const command of [
      ["node", "-e", check, file],
      ["node", "-e", check, "--", `--file=${file}`],
      ["sh", "-c", `cd '${repo.dir}' && grep -q 2 'a b/x.txt'`],
      ["sh", "-c", `cd ${repo.dir}; grep -q 2 'a b/x.txt'`],
    ]) {
      const { stdout } = await repo.run(["lines", "--json", "a b/x.txt:1-2", "--", ...command]);
      expect(verdicts(stdout), command.join(" ")).toEqual({ "a b/x.txt:1": "survived", "a b/x.txt:2": "killed" });
    }
  });

  test("leaves a path that only starts like the checkout's alone", async ({ expect }) => {
    using repo = new Repo({ "x.txt": "1\n" });
    const beside = `${repo.dir}-beside`;
    fs.writeFileSync(beside, "");
    const { stdout } = await repo.run(["lines", "--json", "x.txt:1", "--", "test", "-e", beside]);
    expect(verdicts(stdout)).toEqual({ "x.txt:1": "survived" });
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
    const { stdout } = await repo.run(["lines", "--whole-lines", "HEAD"]);
    expect(stdout.split("\n\n")[1]).toBe("2 added line(s) tried: 1 needed, 1 not needed for the command to pass\n");

    repo.commit({ "src/add.ts": `// Adds.\n${GUARDED}` });
    const comment = await repo.run(["lines", "HEAD"]);
    expect(comment.stdout).toBe("HEAD adds no line to try here\n");
    expect(comment.status).toBe(0);
  });

  test("tries what is not committed yet, unless it is given a commit", async ({ expect }) => {
    using repo = new Repo({});
    repo.commit(base);
    repo.write({ "src/add.ts": base["src/add.ts"].replace("a + b", "b + a") });
    repo.git("add", "-A");
    const draft = { "src/add.ts": GUARDED, "src/more.test.ts": base["src/add.test.ts"] };
    repo.write(draft);
    // With a split index, Git also writes to files beside the index, and `git status` does so too.
    repo.git("config", "core.splitIndex", "true");
    repo.git("config", "splitIndex.maxPercentChange", "0");
    repo.git("update-index", "--split-index");
    repo.git("status");
    const inGit = () => fs.readdirSync(path.join(repo.dir, ".git"), { recursive: true }).sort();
    const state = () => [inGit(), repo.git("status", "--porcelain"), repo.git("ls-files", "-s")];
    const before = state();

    const { stdout, status } = await repo.run(["lines", "--json"]);
    expect(verdicts(stdout)).toMatchObject({ "src/add.ts:3": "survived", "src/add.ts:5": "killed" });
    expect(status).toBe(1);
    expect(state()).toEqual(before);
    for (const [name, text] of Object.entries(draft)) expect(repo.read(name)).toBe(text);
    expect(fs.readdirSync(repo.tmp)).toEqual([]);

    const committed = await repo.run(["lines", "HEAD"]);
    expect(committed.stderr).toContain("uncommitted changes are left out: src/add.ts\n");
    expect(committed.stdout).toContain("1 added line(s) tried: 1 needed");
  });

  test("tries a file that Git tracks although it ignores it", async ({ expect }) => {
    using repo = new Repo({ ".gitignore": "node_modules\n*.log\n" });
    repo.write({ "kept.log": "kept\n" });
    repo.git("add", "-f", "kept.log");
    const { stdout } = await repo.run(["lines", "--json", "kept.log:1", "--", "node", "--version"]);
    expect(verdicts(stdout)).toEqual({ "kept.log:1": "survived" });
  });

  test("tries the changed files it is told to", async ({ expect }) => {
    using repo = new Repo({ "a.mjs": "", "b.mjs": "", ".github/ci.yml": "" });
    repo.commit({ "a.mjs": "export {};\n", "b.mjs": "export {};\n", ".github/ci.yml": "name: ci\n" });
    const { stdout } = await repo.run(["lines", "--json", "--source", ".github", "--keep", "b.mjs", "HEAD", "--", "node", "--version"]);
    expect(verdicts(stdout)).toEqual({ ".github/ci.yml:1": "survived", "a.mjs:1": "survived" });
  });

  test("tries what the checkout adds since a commit", async ({ expect }) => {
    using repo = new Repo({ "a.mjs": "const a = 1;\n", "b.mjs": "const b = 1;\n", "c.mjs": "const c = 1;\n" });
    repo.commit({ "a.mjs": "const a = 1;\nexport { a };\n" });
    repo.commit({ "b.mjs": "const b = 1;\nexport { b };\n" });
    repo.write({ "c.mjs": "const c = 1;\nexport { c };\n" });
    const { stdout } = await repo.run(["lines", "--json", "--since", "HEAD~1", "--", "node", "--version"]);
    expect(verdicts(stdout)).toEqual({ "b.mjs:2": "survived", "c.mjs:2": "survived" });
  });

  test("tries the given lines, changed or not", async ({ expect }) => {
    using repo = new Repo({ ...base, "src/add.ts": GUARDED, "lib/twice.mjs": "export const twice = (n) => {\n  return n * 2;\n};\n" });
    const command = ["--", "vitest", "run", "add.test.ts"];
    const { stdout, status } = await repo.run(["lines", "--json", "add.ts:2,3-5", ...command], "src");
    expect(verdicts(stdout)).toEqual({ "src/add.ts:2": "skipped", "src/add.ts:3": "survived", "src/add.ts:5": "killed" });
    expect(status).toBe(1);

    repo.write({ "src/add.ts": `// Adds.\n${GUARDED}` });
    const several = await repo.run(["lines", "--whole-lines", "add.ts:4", "../lib/twice.mjs:2", "add.ts:6", ...command], "src");
    expect(withoutIds(several.stdout)).toBe(
      [
        ' ✗ src/add.ts:4 if (a > 1e15) throw new Error("too large");',
        " ✗ lib/twice.mjs:2 return n * 2;",
        "",
        "3 line(s) tried: 1 needed, 2 not needed for the command to pass",
        "",
      ].join("\n"),
    );

    const nothing = await repo.run(["lines", "add.ts:1-3", ...command], "src");
    expect(nothing.stderr).toContain("no line to try in src/add.ts:1-3");
    expect(nothing.status).toBe(2);
  });

  test("leaves a symbolic link, and the file it points to, alone", async ({ expect }) => {
    using repo = new Repo({});
    const outside = path.join(repo.dir, "../outside.mjs");
    fs.writeFileSync(outside, "export {};\n");
    fs.symlinkSync(outside, path.join(repo.dir, "link.mjs"));
    repo.commit({ "own.mjs": "export {};\n" });
    const check = `const fs = require("node:fs"); if (fs.readFileSync(${JSON.stringify(outside)}, "utf8") !== "export {};\\n") fs.writeFileSync(${JSON.stringify(`${outside}.changed`)}, "");`;

    const { stdout } = await repo.run(["lines", "--json", "HEAD", "--", "node", "-e", check]);
    expect(fs.existsSync(`${outside}.changed`)).toBe(false);
    expect(verdicts(stdout)).toEqual({ "own.mjs:1": "survived" });

    const named = await repo.run(["lines", "link.mjs:1", "--", "node", "-e", check]);
    expect(named.stderr).toContain("cannot try link.mjs");
    expect(named.status).toBe(2);
  });

  describe("by ID", () => {
    type Tried = { id: string; file: string; line: number; change?: { from: string; to: string }; verdict?: string; failed?: { file: string; line: number; name: string; message: string }[] };
    const tried = (stdout: string) => (JSON.parse(stdout) as { lines: Tried[] }).lines;
    const label = ({ line, change }: Tried) => `${line}${change ? ` ${change.from} -> ${change.to}` : ""}`;
    const ids = (stdout: string) => Object.fromEntries(tried(stdout).map((one) => [label(one), one.id]));
    const DOUBLE = "export const double = (n) => {\n  if (n) return n;\n  return n * 2;\n};\nexport const again = (n) => {\n  return n * 2;\n};\n";

    test("lists what it would try, without a command", async ({ expect }) => {
      using repo = new Repo({ "a.js": DOUBLE });
      const { stdout, status } = await repo.run(["lines", "--list", "--json", "a.js:1-3"]);
      expect(status).toBe(0);
      expect(tried(stdout).map(label)).toEqual(["2", "2 n -> true", "2 n -> false", "2 n -> undefined", "3", "3 * -> /", "3 2 -> 3"]);
      expect(tried(stdout).every((one) => /^[0-9a-f]{8}$/.test(one.id) && one.verdict === undefined)).toBe(true);
      const text = await repo.run(["lines", "--list", "a.js:3-4"]);
      const known = ids(stdout);
      expect(text.stdout).toBe(
        [
          ` - a.js:3 return n * 2; [${known["3"]}]`,
          `     with \`*\` replaced by \`/\` [${known["3 * -> /"]}]`,
          `     with \`2\` replaced by \`3\` [${known["3 2 -> 3"]}]`,
          "",
          "1 line(s) and 2 change(s) to try",
          "",
        ].join("\n"),
      );
    });

    test("gives each its own ID, which stays when other lines move", async ({ expect }) => {
      using repo = new Repo({ "a.js": DOUBLE });
      const first = await repo.run(["lines", "--list", "--json", "a.js:1-7"]);
      const all = tried(first.stdout).map(({ id }) => id);
      expect(new Set(all).size).toBe(all.length);
      repo.write({ "a.js": `// Moved.\n\nconst other = [1, 2];\n${DOUBLE}` });
      const moved = await repo.run(["lines", "--list", "--json", "a.js:4-10"]);
      expect(tried(moved.stdout).map(({ id }) => id)).toEqual(all);
      const part = await repo.run(["lines", "--list", "--json", "a.js:9"]);
      expect(tried(part.stdout).map(({ id }) => id)).toEqual(all.slice(-tried(part.stdout).length));
      const sub = await repo.run(["lines", "--list", "--json", "a.js:9", "--sub", "2", "--to", "3"]);
      expect(tried(sub.stdout).map(({ id }) => id)).toEqual([ids(part.stdout)["9 2 -> 3"]]);
    });

    test("tries only the ones it is given, and shows the tests that fail", async ({ expect }) => {
      using repo = new Repo(base);
      repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });
      const list = ids((await repo.run(["lines", "--list", "--json", "HEAD"])).stdout);
      const [plus, limit] = [list["5 + -> -"]!, list["3 > -> >="]!];
      const only = ["--only", plus, "--only", limit.slice(0, 6)];
      const { stdout, status } = await repo.run(["lines", ...only, "HEAD", "--", "vitest", "run"]);
      expect(status).toBe(1);
      expect(stdout).toBe(
        [
          ' ✗ src/add.ts:3 if (a > 1e15) throw new Error("too large");',
          `     with \`>\` replaced by \`>=\` [${limit}]`,
          " ✓ src/add.ts:5 return a + b;",
          `     with \`+\` replaced by \`-\` [${plus}]`,
          "       src/add.test.ts:3 adds: AssertionError: expected -1 to be 3 // Object.is equality",
          "       src/add.test.ts:6 adds more: AssertionError: expected +0 to be 4 // Object.is equality",
          "",
          "2 change(s) inside a line: 1 noticed, 1 not noticed",
          "",
        ].join("\n"),
      );
      const json = await repo.run(["lines", "--json", "--only", plus, "HEAD"]);
      expect(tried(json.stdout)).toMatchObject([{ id: plus, verdict: "killed", failed: [{ file: "src/add.test.ts", line: 3, name: "adds" }, { line: 6, name: "adds more" }] }]);
      expect(json.status).toBe(0);
    });

    test("shows a test file that does not load, with the reporter of the command", async ({ expect }) => {
      using repo = new Repo(base);
      const command = ["src/add.ts:1", "--", "vitest", "run", "--reporter=dot"];
      const { stdout } = await repo.run(["lines", "--json", "--sub-literal", "add =", "--to", "sum =", ...command]);
      expect(tried(stdout)[0]!.failed![0]).toMatchObject({ file: "src/add.test.ts", line: 3 });
      const throws = await repo.run(["lines", "--json", "--sub", "^export", "--to", "throw 1; export", ...command]);
      expect(tried(throws.stdout)[0]!.failed).toMatchObject([{ file: "src/add.test.ts", line: 0, name: "" }]);
    });

    test("refuses an ID that names nothing, or more than one", async ({ expect }) => {
      using repo = new Repo({ "a.js": DOUBLE });
      const run = (id: string) => repo.run(["lines", "--only", id, "a.js:1-7", "--", "node", "--version"]);
      const none = await run("ffffffff");
      expect(none.stderr).toContain("--only ffffffff names nothing in a.js:1-7");
      expect(none.status).toBe(2);
      expect((await run("ab")).stderr).toContain("--only takes 4 characters or more of an ID, got ab");
    });
  });

  test("names the tree of the files it tries", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "a\n" });
    const committed = repo.git("rev-parse", "HEAD^{tree}");
    repo.write({ "a.txt": "a\nb\n", "new.txt": "n\n" });
    const command = ["--", "node", "--version"];
    const [uncommitted, lines, head] = await Promise.all([
      repo.run(["lines", ...command]),
      repo.run(["lines", "a.txt:1", ...command]),
      repo.run(["lines", "HEAD", ...command]),
    ]);
    repo.commit({});
    const now = repo.git("rev-parse", "HEAD^{tree}");
    expect(uncommitted.stderr).toContain(`karaburi: tree ${now}\n`);
    expect(lines.stderr).toContain(`karaburi: tree ${now}\n`);
    expect(head.stderr).toContain("has no parent");
    const back = await repo.run(["lines", "--json", "HEAD", ...command]);
    expect(back.stderr).toContain(`karaburi: tree ${now}\n`);
    expect(now).not.toBe(committed);
  });

  test("leaves out the lines it is told to skip", async ({ expect }) => {
    using repo = new Repo({ "a/x.txt": "1\n" });
    repo.commit({ "a/x.txt": "1\n2\n3\n4\n", "a/y.txt": "1\n2\n" });
    const run = (...args: string[]) => repo.run(["lines", "--json", ...args, "--", "node", "--version"], "a");
    const change = await run("--skip", "x.txt:1-2,4", "--skip", "y.txt:1", "HEAD");
    expect(verdicts(change.stdout)).toEqual({ "a/x.txt:3": "survived", "a/y.txt:2": "survived" });
    const lines = await run("x.txt:1-3", "--skip", "x.txt:2");
    expect(verdicts(lines.stdout)).toEqual({ "a/x.txt:1": "survived", "a/x.txt:3": "survived" });
    const part = await run("x.txt:1-3", "--skip", "x.txt:2", "--sub", "\\d");
    expect(changes(part.stdout)).toEqual({ "1: 1 -> ": "survived", "3: 3 -> ": "survived" });
  });

  test("skips lines around a change too", async ({ expect }) => {
    const before = "export const a = () => {\n  one();\n  two();\n  three();\n};\n";
    using repo = new Repo({ "a.js": before });
    repo.commit({ "a.js": before.replace("three", "four") });
    const { stdout } = await repo.run(["lines", "--json", "--around", "--skip", "a.js:2", "HEAD", "--", "node", "--version"]);
    expect(verdicts(stdout)).toEqual({ "a.js:1": "skipped", "a.js:3": "survived", "a.js:4": "survived", "a.js:5": "skipped" });
  });

  test("tries only the changes it is given", async ({ expect }) => {
    const check = `import fs from "node:fs";\nif (!/retries: [1-9]/.test(fs.readFileSync("ci.yml", "utf8"))) process.exit(1);\n`;
    using repo = new Repo({ "check.mjs": check, "ci.yml": "# 3 tries\nretries: 3\ncache: true\n" });
    const run = (...args: string[]) => repo.run(["lines", "ci.yml:1-3", ...args, "--", "node", "check.mjs"]);

    const { stdout, stderr, status } = await run("--sub", "\\d", "--to", "0", "--sub", "\\d", "--to", "1", "--sub-literal", ": true", "--sub", "nope");
    expect(withoutIds(stdout)).toBe(
      [
        " ✗ ci.yml:2 retries: 3",
        "     with `3` replaced by `1`",
        " ✗ ci.yml:3 cache: true",
        "     without `: true`",
        "",
        "3 change(s) tried: 1 noticed, 2 not noticed",
        "",
      ].join("\n"),
    );
    expect(stderr).toContain("trying 3 change(s)");
    expect(stderr).toContain("nothing to change for --sub nope");
    expect(status).toBe(1);

    const none = await run("--sub", "nope");
    expect(none.stderr).toContain("nothing to change in ci.yml:1-3");
    expect(none.status).toBe(2);
  });

  test("does not count a line that the code does not build without", async ({ expect }) => {
    const check = `import fs from "node:fs";
const code = fs.readFileSync("a.go", "utf8");
if (!code.includes("sum := ")) console.log("./a.go:3:9: undefined: sum\\nFAIL\\tx [build failed]");
if (!code.includes("sum := ") || !code.includes("return")) process.exit(1);
`;
    using repo = new Repo({ "check.mjs": check, "a.go": "sum := 1\nlog()\nreturn sum\n" });
    const command = ["--", "node", "check.mjs"];
    const json = await repo.run(["lines", "--json", "a.go:1-3", ...command]);
    expect(verdicts(json.stdout)).toEqual({ "a.go:1": "skipped", "a.go:2": "survived", "a.go:3": "killed" });

    const part = await repo.run(["lines", "a.go:1-3", "--sub", "sum := ", "--sub", "log", ...command]);
    expect(part.stderr).toContain("not counted, the code does not build: a.go:1 without `sum := ` (./a.go:3:9: undefined: sum)");
    expect(part.stdout).toContain("1 change(s) tried: 0 noticed, 1 not noticed");

    const nothing = await repo.run(["lines", "a.go:1", ...command]);
    expect(nothing.stderr).toContain("not counted, the code does not build: a.go:1 (");
    expect(nothing.stderr).toContain("no line to try in a.go:1");
    expect(nothing.status).toBe(2);
  });

  test("does not take a slow first run, such as one that builds, for the budget", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "1\n2\n3\n" });
    const built = path.join(repo.dir, "../built");
    const command = ["--", "sh", "-c", `[ -e '${built}' ] || { sleep 2; touch '${built}'; }`];
    const { status, stderr } = await repo.run(["lines", "a.txt:1-3", "--budget", "5", ...command]);
    expect(stderr).toMatch(/trying 3 line\(s\), about [12]s/);
    expect(status).toBe(1);
  });

  test("stops before a run over the budget, and takes the batches it names", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "1\n2\n\n3\n4\n5\n6\n7\n8\n" });
    const slow = ["--", "node", "-e", "setTimeout(() => {}, 1000)"];
    const over = await repo.run(["lines", "a.txt:1-9", "--budget", "5", ...slow]);
    expect(over.stderr).toMatch(/about \d+s, over the budget of 5s; run these one after another: --batch 1\/(\d), .*--batch \1\/\1\n/);
    expect(over.stdout).toBe("");
    expect(over.status).toBe(2);

    const hopeless = await repo.run(["lines", "a.txt:1-9", "--budget", "1", ...slow]);
    expect(hopeless.stderr).toContain("over the budget of 1s; name a command that runs only the tests for these lines");

    const quick = ["--", "node", "--version"];
    const batch = async (spec: string) => Object.keys(verdicts((await repo.run(["lines", "--json", "a.txt:1-9", "--batch", spec, ...quick])).stdout));
    expect([...(await batch("1/2")), ...(await batch("2/2"))]).toEqual([1, 2, 4, 5, 6, 7, 8, 9].map((line) => `a.txt:${line}`));
    expect(await batch("2/4")).toEqual(["a.txt:4", "a.txt:5"]);

    const none = await repo.run(["lines", "a.txt:1", "--batch", "2/2", ...quick]);
    expect(none.stderr).toContain("batch 2/2 holds no line of a.txt:1");
    expect(none.status).toBe(2);
  });

  test("tries the lines around the change in the same function when it is told to", async ({ expect }) => {
    const before = `export const add = (a: number, b: number) => {
  if (a > 1e15) throw new Error("too large");
  if (
    b > 1e15
  ) throw new Error("too large");
  return a + b;
};

export const other = () => {
  console.log("other");
};
`;
    using repo = new Repo({ ...base, "src/add.ts": before });
    const more = `test("adds more", () => {\n  expect(add(0, 0)).toBe(0);\n});\n`;
    repo.commit({ "src/add.ts": before.replace("a + b", "b + a"), "src/add.test.ts": base["src/add.test.ts"] + more });

    const plain = await repo.run(["lines", "--json", "HEAD"]);
    expect(verdicts(plain.stdout)).toEqual({ "src/add.ts:6": "killed" });

    const json = await repo.run(["lines", "--json", "--around", "HEAD"]);
    expect(verdicts(json.stdout)).toMatchObject({ "src/add.ts:1": "skipped", "src/add.ts:2": "survived", "src/add.ts:6": "killed" });
    expect(Object.keys(verdicts(json.stdout))).not.toContain("src/add.ts:10");
    expect(changes(json.stdout)).toEqual({
      "4: b > 1e15 -> true": "killed",
      "4: b > 1e15 -> false": "survived",
      "4: > -> >=": "survived",
      "4: 1e15 -> 1000000000000001": "survived",
      '5: throw new Error("too large"); -> ;': "survived",
      "6: + -> -": "killed",
    });

    const text = await repo.run(["lines", "--around", "HEAD"]);
    expect(withoutIds(text.stdout)).toBe(
      [
        ' ✗ src/add.ts:2 (unchanged) if (a > 1e15) throw new Error("too large");',
        " ✗ src/add.ts:4 (unchanged) b > 1e15",
        "     with `b > 1e15` replaced by `false`",
        "     with `>` replaced by `>=`",
        "     with `1e15` replaced by `1000000000000001`",
        ' ✗ src/add.ts:5 (unchanged) ) throw new Error("too large");',
        '     with `throw new Error("too large");` replaced by `;`',
        "",
        "2 line(s) tried: 1 needed, 1 not needed for the command to pass",
        "6 change(s) inside a line: 2 noticed, 4 not noticed",
        "",
      ].join("\n"),
    );
  });

  test("names a given change that the file does not parse with", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });
    const { stdout, stderr, status } = await repo.run(["lines", "--json", "HEAD", "--sub", " \\+ b", "--sub", "\\+"]);
    expect(changes(stdout)).toEqual({ "5:  + b -> ": "killed", "5: + -> ": "skipped" });
    expect(stderr).toContain("not tried, the file does not parse with it: src/add.ts:5 without `+`");
    expect(status).toBe(0);

    const broken = await repo.run(["lines", "HEAD", "--sub", "\\+"]);
    expect(broken.stderr).toContain("nothing to change in HEAD");
    expect(broken.status).toBe(2);
  });

  test("works from a Git hook of another repository", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });
    using other = new Repo({});
    const { status, stderr } = await repo.run(["lines", "HEAD"], ".", { GIT_DIR: `${other.dir}/.git`, GIT_WORK_TREE: other.dir });
    expect(stderr).toContain("trying 2 line(s)");
    expect(status).toBe(1);
  });

  test("changes the parts of the lines the tests need", async ({ expect }) => {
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
      "1: true -> false": "killed",
      "2: && -> ||": "killed",
      "2: strict && a > 1e15 -> strict": "killed",
      "2: strict && a > 1e15 -> a > 1e15": "survived",
      "2: strict && a > 1e15 -> true": "killed",
      "2: strict && a > 1e15 -> false": "killed",
      "2: > -> >=": "survived",
      "2: 1e15 -> 1000000000000001": "survived",
      "6: Math.max(a + b, -1e15) -> undefined": "killed",
      "6: max -> min": "killed",
      "6: + -> -": "killed",
      "6: -1e15 -> 1e15": "killed",
      "6: 1e15 -> 1000000000000001": "survived",
    });

    const text = await repo.run(["lines", "HEAD"]);
    expect(withoutIds(text.stdout)).toBe(
      [
        " ✗ src/add.ts:2 if (strict && a > 1e15) {",
        "     with `strict && a > 1e15` replaced by `a > 1e15`",
        "     with `>` replaced by `>=`",
        "     with `1e15` replaced by `1000000000000001`",
        ' ✗ src/add.ts:5 if (b > 1e15 && strict) console.log("large");',
        " ✗ src/add.ts:6 return Math.max(a + b, -1e15);",
        "     with `1e15` replaced by `1000000000000001`",
        "",
        "3 added line(s) tried: 2 needed, 1 not needed for the command to pass",
        "13 change(s) inside a line: 9 noticed, 4 not noticed",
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
      "2: + -> -": "killed",
      "3: + -> -": "survived",
    });
    expect(status).toBe(1);
  });

  test.each([
    ["two changes", ["HEAD", "HEAD~1"], "expected one commit or range"],
    ["no command after --", ["HEAD", "--"], "expected a command"],
    ["a timeout that is no number", ["--timeout", "soon"], "--timeout takes seconds"],
    ["a budget that is no number", ["--budget", "0"], "--budget takes seconds, got 0"],
    ["a batch that is none", ["--batch", "3/2"], "--batch takes <k>/<n>, got 3/2"],
    ["an unknown option, with its own help", ["--nope"], "usage: karaburi lines"],
    ["whole lines beside a change", ["--whole-lines", "--sub", "a"], "--whole-lines goes without --sub"],
    ["a --to alone", ["--to", "a"], "--to goes right after"],
    ["a commit beside lines", ["HEAD", "src/add.ts:1", "--", "true"], "expected one commit or range, or lines of files"],
    ["a base beside a commit", ["--since", "HEAD", "HEAD"], "--since goes without a commit"],
    ["a base beside lines", ["--since", "HEAD", "src/add.ts:1", "--", "true"], "--since goes without a commit"],
    ["a choice of files beside lines", ["--keep", "src", "src/add.ts:1", "--", "true"], "--source and --keep choose among changed files"],
    ["the lines around lines", ["--around", "src/add.ts:1", "--", "true"], "--around goes with a change, not with lines"],
    ["lines without a command", ["src/add.ts:1"], "name a command that tests src/add.ts:1 after --"],
    ["a --skip without lines", ["--skip", "src/add.ts", "HEAD"], "--skip takes <file>:<lines>, got src/add.ts"],
    ["lines the file does not have", ["src/add.ts:1-2", "--", "true"], "src/add.ts has 1 line(s), not 1-2"],
    ["lines in reverse", ["src/add.ts:1-0", "--", "true"], "src/add.ts has 1 line(s), not 1-0"],
    ["a line before the first", ["src/add.ts:0", "--", "true"], "src/add.ts has 1 line(s), not 0"],
    ["a directory", ["src:1", "--", "true"], "cannot try src"],
    ["a file Git ignores", ["node_modules/vitest/package.json:1", "--", "true"], "cannot try node_modules/vitest/package.json"],
    ["a file that is not there", ["src/no.ts:1", "--", "true"], "cannot try src/no.ts"],
    ["a file outside the repository", ["../no.ts:1", "--", "true"], "cannot try ../no.ts"],
  ])("rejects %s", async (_, args, message) => {
    using repo = new Repo(base);
    const { status, stderr } = await repo.run(["lines", ...args]);
    expect(stderr).toContain(message);
    expect(status).toBe(2);
  });
});
