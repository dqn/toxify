import { execFile } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { promisify } from "node:util";
import { describe, expect, test } from "vitest";
import { base, changes, CLAMPS, GUARDED, TSCONFIG, verdicts } from "./lines.ts";
import { Repo } from "./repo.ts";

const cli = path.resolve(import.meta.dirname, "../target/release/maomao");
const withoutIds = (stdout: string) => stdout.replace(/ \[[0-9a-f]{8}\]$/gm, "");

/** A script that leaves a process running for a time, with the output open. Its command line names the repository. */
const leave = (repo: Repo, options: string, ms: number) => {
  const left = `setTimeout(() => {}, ${ms}); // ${repo.dir}`;
  return `require("node:child_process").spawn(process.execPath, ["-e", ${JSON.stringify(left)}], ${options}).unref();\n`;
};
const OWN_SESSION = `{ stdio: "inherit", detached: true }`;

describe.concurrent("maomao", () => {
  test("names the added lines that the change's tests pass without", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });

    const text = await repo.run(["run", "--commit", "HEAD"]);
    expect(text.stdout).toContain('src/add.ts:3 if (a > 1e15) throw new Error("too large");');
    expect(text.stdout).not.toContain("return a + b");
    expect(text.stderr).not.toContain("Warning");
    expect(text.status).toBe(1);

    const json = await repo.run(["run", "--json", "--commit", "HEAD"]);
    expect(verdicts(json.stdout)).toEqual({
      "src/add.ts:1": "skipped",
      "src/add.ts:2": "skipped",
      "src/add.ts:3": "survived",
      "src/add.ts:5": "killed",
      "src/add.ts:6": "skipped",
    });
    expect(repo.git("status", "--porcelain")).toBe("");
    expect(repo.read("src/add.ts")).toBe(GUARDED);
    expect(await repo.left()).toEqual([]);
  });

  test("tells GitHub where the command does not notice a change", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });
    const whole = await repo.run(["run", "--github", "--whole-lines", "--commit", "HEAD"]);
    expect(whole.stdout.match(/^::.*$/gm)).toEqual(["::notice file=src/add.ts,line=3,title=maomao::the command passes without this line"]);
    expect(whole.stdout).toContain("1 not needed for the command to pass\n");
    expect(whole.status).toBe(1);

    const part = await repo.run(["run", "--github", "src/add.ts:3", "--sub", "a > 1e15", "--to", "false"]);
    expect(part.stdout.match(/^::.*$/gm)).toEqual(["::notice file=src/add.ts,line=3,title=maomao::the command passes with `a > 1e15` replaced by `false`"]);

    const both = await repo.start(["run", "--github", "--json", "--commit", "HEAD"]).result;
    expect(both.stderr).toContain("--github goes without --json");
    expect(both.status).toBe(2);
  });

  test("tries any file with any command", async ({ expect }) => {
    const check = `import fs from "node:fs";\nif (!fs.readFileSync("ci/config.yml", "utf8").includes("retries: 3")) process.exit(1);\n`;
    using repo = new Repo({ "ci/check.mjs": check, "ci/config.yml": "name: ci\nretries: 3\n" });
    repo.commit({ "ci/config.yml": "name: ci\n# Flaky network.\nretries: 3 # three\ncache: true\n" });

    const { stdout, status } = await repo.run(["run", "--json", "--commit", "HEAD", "--", "node", "ci/check.mjs"]);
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
    // Only the tests need line 3, and only the types line 4, so neither depends on which of the two checks comes first.
    const typed = `${wrong}const sizes: { small?: number; large: number } = {\n  small: 1,\n  large: 2,\n};\nexport const add = (a: number, b: number) => a + b + sizes.small! - 1;\n`;
    const unneeded = `Object.freeze(sizes);\n`;
    repo.commit({ "src/add.ts": typed + unneeded, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });

    const { stdout, status } = await repo.run(["run", "--json", "--commit", "HEAD"]);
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

    const { stdout, status } = await repo.run(["run", "--json", "--whole-lines", "--timeout", "2", "--commit", "HEAD", "--", "node", "check.test.mjs"]);
    expect(verdicts(stdout)).toMatchObject({ "count.mjs:4": "timeout", "count.mjs:6": "killed" });
    expect(status).toBe(0);
    expect(repo.processes()).toEqual([]);
  });

  test.each([
    ["", `{ stdio: "inherit" }`],
    [" in a session of its own", OWN_SESSION],
  ])("stops what a command leaves running%s, even with its output open", async (_, options) => {
    using repo = new Repo({ "a.txt": "a\n" });
    repo.commit({ "leave.cjs": leave(repo, options, 20_000) });
    const started = Date.now();
    const { stdout } = await repo.run(["run", "--json", "a.txt:1", "--", "node", "leave.cjs"]);
    expect(verdicts(stdout)).toEqual({ "a.txt:1": "survived" });
    expect(Date.now() - started).toBeLessThan(15_000);
    expect(repo.processes()).toEqual([]);
  });

  test("stops a run that hangs without a line, whatever it left running with its output open", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "1\n2\n" });
    const hangs = `if (!require("node:fs").readFileSync("a.txt", "utf8").includes("2")) setTimeout(() => {}, 30_000);\n`;
    repo.commit({ "check.cjs": leave(repo, OWN_SESSION, 12_000) + hangs });
    const started = Date.now();
    const { stdout } = await repo.run(["run", "--json", "--timeout", "3", "a.txt:2", "--", "node", "check.cjs"]);
    expect(verdicts(stdout)).toEqual({ "a.txt:2": "timeout" });
    expect(Date.now() - started).toBeLessThan(20_000);
    expect(repo.processes()).toEqual([]);
  });

  test("stops at once when it is terminated, whatever the command left running with its output open", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "1\n" });
    const started = path.join(repo.dir, ".git/started");
    const waits = `require("node:fs").writeFileSync(${JSON.stringify(started)}, "");\nsetTimeout(() => {}, 30_000);\n`;
    repo.commit({ "check.cjs": leave(repo, OWN_SESSION, 30_000) + waits });
    const { child, result } = repo.start(["run", "a.txt:1", "--", "node", "check.cjs"]);
    while (!fs.existsSync(started)) {
      expect(child.exitCode).toBeNull();
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
    const stopped = Date.now();
    child.kill("SIGTERM");
    expect((await result).status).toBe(143);
    expect(Date.now() - stopped).toBeLessThan(20_000);
    expect(repo.processes()).toEqual([]);
    expect(await repo.left()).toEqual([]);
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
      const { stdout } = await repo.run(["run", "--json", "a b/x.txt:1-2", "--", ...command]);
      expect(verdicts(stdout), command.join(" ")).toEqual({ "a b/x.txt:1": "survived", "a b/x.txt:2": "killed" });
    }

    // A shell that came through a link names the checkout by another path than the real one.
    const [link, below] = [path.join(repo.dir, "../link"), path.join(repo.dir, "../below")];
    fs.symlinkSync(repo.dir, link);
    fs.symlinkSync(path.join(repo.dir, "a b"), below);
    const linked = path.join(link, "a b/x.txt");
    for (const [from, target, named] of [
      [link, "a b/x.txt", linked],
      [link, "a b/x.txt", file],
      [link, linked, linked],
      [below, "x.txt", path.join(below, "x.txt")],
    ] as const) {
      const command = ["--", "node", "-e", check, named];
      const { stdout } = await repo.run(["run", "--json", `${target}:1-2`, ...command], path.relative(repo.dir, from), { PWD: from });
      expect(verdicts(stdout), `${target} ${named}`).toEqual({ "a b/x.txt:1": "survived", "a b/x.txt:2": "killed" });
    }
  });

  test("tells a command its directory without a slash at the end", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "1\n", "b/c.txt": "1\n" });
    const isThere = ["sh", "-c", 'test "$PWD" = "$(pwd -P)"'];
    const root = await repo.run(["run", "--json", "a.txt:1", "--", ...isThere]);
    expect(verdicts(root.stdout)).toEqual({ "a.txt:1": "survived" });
    const inside = await repo.run(["run", "--json", "c.txt:1", "--", ...isThere], "b");
    expect(verdicts(inside.stdout)).toEqual({ "b/c.txt:1": "survived" });
  });

  test("leaves a path that only starts like the checkout's alone", async ({ expect }) => {
    using repo = new Repo({ "x.txt": "1\n" });
    const beside = `${repo.dir}-beside`;
    fs.writeFileSync(beside, "");
    const { stdout } = await repo.run(["run", "--json", "x.txt:1", "--", "test", "-e", beside]);
    expect(verdicts(stdout)).toEqual({ "x.txt:1": "survived" });
  });

  test.each([
    ["empty", ""],
    ["relative", "."],
  ])("keeps its copy out of the checkout when TMPDIR is %s", async (_, TMPDIR) => {
    using repo = new Repo({ "a.txt": "1\n" });
    const seen = path.join(repo.tmp, "seen");
    const note = 'printf "%s\\n" "$PWD" "$TMPDIR" > "$0"';
    const { stdout } = await repo.run(["run", "--json", "a.txt:1", "--", "sh", "-c", note, seen], ".", { TMPDIR });
    expect(verdicts(stdout)).toEqual({ "a.txt:1": "survived" });
    const places = fs.readFileSync(seen, "utf8").trim().split("\n");
    const tmp = fs.realpathSync("/tmp");
    expect(places.map((dir) => fs.realpathSync(path.dirname(dir)))).toEqual([tmp, tmp]);
    expect(repo.git("status", "--porcelain")).toBe("");
  });

  test("cannot tell when the command runs no test", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });
    for (const option of [[], ["--fresh"]]) {
      const none = await repo.run(["run", ...option, "--commit", "HEAD", "--", "vitest", "run", "src/add.test.ts", "-t", "subtracts"]);
      expect(none.stderr).toContain("runs no test");
      expect(none.status).toBe(2);
      const one = await repo.run(["run", ...option, "--whole-lines", "--commit", "HEAD", "--", "vitest", "run", "src/add.test.ts", "-t", "adds more"]);
      expect(one.stdout).toContain("2 added line(s) tried: 1 needed");
    }
  });

  test("keeps the times of the files for Vitest, and renews them for a command that can go by them", async ({ expect }) => {
    using repo = new Repo({ ...base, ".gitignore": "node_modules\ndist\n" });
    const isNew = `import fs from "node:fs";\ntest("is built", () => {\n  expect(fs.statSync("src/add.ts").mtimeMs, "build first").toBeLessThanOrEqual(fs.statSync("dist/add.js").mtimeMs);\n});\n`;
    const build = `import fs from "node:fs";\nimport path from "node:path";\nconst [from, to] = ["src/add.ts", path.join(process.env.TMPDIR, "../../built.ts")];\nif (!fs.existsSync(to) || fs.statSync(from).mtimeMs > fs.statSync(to).mtimeMs) fs.copyFileSync(from, to);\nprocess.exit((await import(to)).add(1, 2) === 3 ? 0 : 1);\n`;
    repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS + isNew, "build.mjs": build });
    repo.write({ "dist/add.js": "built" });
    const args = ["--json", "--whole-lines", "--exclude", "build.mjs"];
    const expected = { "src/add.ts:3": "survived", "src/add.ts:5": "killed" };
    const each = await Promise.all([[], ["--fresh"]].map((option) => repo.run(["run", ...args, ...option, "--commit", "HEAD"])));
    for (const { stdout } of each) expect(verdicts(stdout)).toMatchObject(expected);
    const { stdout } = await repo.run(["run", ...args, "--commit", "HEAD", "--", "node", "build.mjs"]);
    expect(verdicts(stdout)).toMatchObject(expected);
  });

  test("tries each change with the same files, whatever the tests did to them before", async ({ expect }) => {
    using repo = new Repo({ ".gitignore": "node_modules\nout\n", "src/target.ts": "", "fixture/a.txt": "a", "fixture/b.txt": "b" });
    repo.write({ "out/kept.txt": "kept" });
    const source = `export const target = () => {\n  let name = "bad";\n  name = "ok";\n  return name;\n};\nexport const unused = 1;\n`;
    const spoils = `import fs from "node:fs";
import { expect, test } from "vitest";
import { target } from "./target.ts";
test("starts with the same files", () => {
  const names = ["out", "fixture"].flatMap((dir) => fs.readdirSync(dir).map((name) => dir + "/" + name));
  expect(names.map((name) => [name, fs.readFileSync(name, "utf8")])).toEqual([["out/kept.txt", "kept"], ["fixture/a.txt", "a"], ["fixture/b.txt", "b"]]);
  expect(fs.existsSync("new")).toBe(false);
});
test("is ok", () => {
  if (target() !== "ok") {
    fs.mkdirSync("new/deep", { recursive: true });
    fs.rmSync("out", { recursive: true });
    fs.writeFileSync("fixture/a.txt", "A");
    fs.rmSync("fixture/b.txt");
    fs.writeFileSync("fixture/c.txt", "c");
  }
  expect(target()).toBe("ok");
});
`;
    repo.commit({ "src/target.ts": source, "src/target.test.ts": spoils });
    const args = ["--json", "--whole-lines", "--concurrency", "1", "--commit", "HEAD", "--", "vitest", "run", "src"];
    const each = await Promise.all([args, ["--fresh", ...args]].map((one) => repo.run(["run", ...one])));
    for (const { stdout } of each) expect(verdicts(stdout)).toMatchObject({ "src/target.ts:3": "killed", "src/target.ts:6": "survived" });
  });

  test("cannot tell when the command fails with every line in place", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": GUARDED });

    const failing = await repo.run(["run", "--commit", "HEAD", "--", "node", "-e", "console.log('no luck'); process.exit(3)"]);
    expect(failing.stderr).toContain("no luck");
    expect(failing.status).toBe(2);

    const missing = await repo.run(["run", "--commit", "HEAD", "--", "no-such-command"]);
    expect(missing.stderr).toContain("no-such-command");
    expect(missing.status).toBe(2);

    const late = await repo.run(["run", "--timeout", "1", "--commit", "HEAD", "--", "sleep", "3"]);
    expect(late.stderr).toContain("the command does not finish within the --timeout of 1s with every line in place");
    expect(late.status).toBe(2);
  });

  test("tries the files in the current directory, with its own commands on the PATH", async ({ expect }) => {
    using repo = new Repo({ "a/x.js": "export {};\n", "b/x.js": "export {};\n" });
    repo.commit({ "a/x.js": "export {};\nglobalThis.a = 1;\n", "b/x.js": "export {};\nglobalThis.b = 1;\n" });

    const { stdout, stderr, status } = await repo.run(["run", "--json", "--commit", "HEAD", "--", "vitest", "--version"], "a");
    expect(verdicts(stdout)).toEqual({ "a/x.js:2": "survived" });
    expect(stderr).toContain("outside the current directory: b/x.js");
    expect(status).toBe(1);
  });

  test("takes the commands of the directories above too, as a package manager does", async ({ expect }) => {
    using repo = new Repo(Object.fromEntries(Object.entries(base).map(([name, text]) => [`packages/app/${name}`, text])));
    // The package has commands of its own, and Vitest is only at the root.
    repo.write({ "packages/app/node_modules/.bin/other": "#!/bin/sh\n" });
    repo.commit({ "packages/app/src/add.ts": GUARDED });
    for (const how of [["--fresh", "--commit", "HEAD"], ["--commit", "HEAD", "--", "vitest", "run"]]) {
      const { stdout } = await repo.run(["run", "--json", "--whole-lines", ...how], "packages/app");
      expect(verdicts(stdout)).toMatchObject({ "packages/app/src/add.ts:3": "survived", "packages/app/src/add.ts:5": "killed" });
    }
  });

  test("sums up in text, and leaves out a file the change deletes", async ({ expect }) => {
    using repo = new Repo({ ...base, "src/old.ts": "export {};\n" });
    repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS, "src/old.ts": null });
    const { stdout } = await repo.run(["run", "--whole-lines", "--commit", "HEAD"]);
    expect(stdout.split("\n\n")[1]).toBe("2 added line(s) tried: 1 needed, 1 not needed for the command to pass\n");

    repo.commit({ "src/add.ts": `// Adds.\n${GUARDED}` });
    const comment = await repo.run(["run", "--commit", "HEAD"]);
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

    const { stdout, status } = await repo.run(["run", "--json"]);
    expect(verdicts(stdout)).toMatchObject({ "src/add.ts:3": "survived", "src/add.ts:5": "killed" });
    expect(status).toBe(1);
    expect(state()).toEqual(before);
    for (const [name, text] of Object.entries(draft)) expect(repo.read(name)).toBe(text);
    expect(await repo.left()).toEqual([]);

    const committed = await repo.run(["run", "--commit", "HEAD"]);
    expect(committed.stderr).toContain("uncommitted changes are left out: src/add.ts\n");
    expect(committed.stdout).toContain("1 added line(s) tried: 1 needed");
  });

  test("tries a file that Git tracks although it ignores it", async ({ expect }) => {
    using repo = new Repo({ ".gitignore": "node_modules\n*.log\n" });
    repo.write({ "kept.log": "kept\n" });
    repo.git("add", "-f", "kept.log");
    const { stdout } = await repo.run(["run", "--json", "kept.log:1", "--", "node", "--version"]);
    expect(verdicts(stdout)).toEqual({ "kept.log:1": "survived" });
  });

  test("leaves out a file that is not UTF-8, and names it", async ({ expect }) => {
    using repo = new Repo({ "other.txt": "other\n" });
    fs.writeFileSync(path.join(repo.dir, "legacy.properties"), Buffer.from("caf\xe9 = 1\nname = x\n", "latin1"));
    repo.commit({ "other.txt": "other\nmore\n" });
    const check = `process.exit(require("node:fs").readFileSync("legacy.properties").includes(0xe9) ? 0 : 1)`;
    for (const lines of [["legacy.properties:2", "other.txt:2"], ["--commit", "HEAD"]]) {
      const { stdout, stderr, status } = await repo.run(["run", "--json", ...lines, "--", "node", "-e", check]);
      expect(verdicts(stdout), lines.join(" ")).toEqual({ "other.txt:2": "survived" });
      expect(stderr).toContain("maomao: not tried, not UTF-8: legacy.properties\n");
      expect(status).toBe(1);
    }
  });

  test("tries a file in the root whose name starts with a dash", async ({ expect }) => {
    using repo = new Repo({});
    repo.commit({ "-dash.txt": "1\n" });
    const listed = await repo.run(["list", "--commit", "HEAD"]);
    expect(listed.stderr).not.toContain("failed");
    expect(withoutIds(listed.stdout)).toContain(" - -dash.txt:1 1\n");
    const { stdout } = await repo.run(["run", "--json", "--commit", "HEAD", "--", "node", "--version"]);
    expect(verdicts(stdout)).toEqual({ "-dash.txt:1": "survived" });
  });

  test("tries the changed files it is told to", async ({ expect }) => {
    using repo = new Repo({ "a.mjs": "", "b.mjs": "", ".github/ci.yml": "" });
    repo.commit({ "a.mjs": "export {};\n", "b.mjs": "export {};\n", ".github/ci.yml": "name: ci\n" });
    const { stdout } = await repo.run(["run", "--json", "--source", ".github", "--exclude", "b.mjs", "--commit", "HEAD", "--", "node", "--version"]);
    expect(verdicts(stdout)).toEqual({ ".github/ci.yml:1": "survived", "a.mjs:1": "survived" });
  });

  test("tries what the checkout adds since a commit", async ({ expect }) => {
    using repo = new Repo({ "a.mjs": "const a = 1;\n", "b.mjs": "const b = 1;\n", "c.mjs": "const c = 1;\n" });
    repo.commit({ "a.mjs": "const a = 1;\nexport { a };\n" });
    repo.commit({ "b.mjs": "const b = 1;\nexport { b };\n" });
    repo.write({ "c.mjs": "const c = 1;\nexport { c };\n" });
    const { stdout } = await repo.run(["run", "--json", "--since", "HEAD~1", "--", "node", "--version"]);
    expect(verdicts(stdout)).toEqual({ "b.mjs:2": "survived", "c.mjs:2": "survived" });
  });

  test("tries the given lines, changed or not", async ({ expect }) => {
    using repo = new Repo({ ...base, "src/add.ts": GUARDED, "lib/twice.mjs": "export const twice = (n) => {\n  return n * 2;\n};\n" });
    const command = ["--", "vitest", "run", "add.test.ts"];
    const { stdout, status } = await repo.run(["run", "--json", "add.ts:2,3-5", ...command], "src");
    expect(verdicts(stdout)).toEqual({ "src/add.ts:2": "skipped", "src/add.ts:3": "survived", "src/add.ts:5": "killed" });
    expect(status).toBe(1);

    repo.write({ "src/add.ts": `// Adds.\n${GUARDED}` });
    const several = await repo.run(["run", "--whole-lines", "add.ts:4", "../lib/twice.mjs:2", "add.ts:6", ...command], "src");
    expect(withoutIds(several.stdout)).toBe(
      [
        ' ✗ src/add.ts:4 if (a > 1e15) throw new Error("too large");',
        " ✗ lib/twice.mjs:2 return n * 2;",
        "",
        "3 line(s) tried: 1 needed, 2 not needed for the command to pass",
        "",
      ].join("\n"),
    );

    const nothing = await repo.run(["run", "add.ts:1-3", ...command], "src");
    expect(nothing.stderr).toContain("no line to try in src/add.ts:1-3");
    expect(nothing.status).toBe(2);

    // A result names a file from the root, and that name is taken where it is none from here.
    const fromRoot = await repo.run(["list", "src/add.ts:4", "lib/twice.mjs:2"], "src");
    expect(withoutIds(fromRoot.stdout)).toContain(' - src/add.ts:4 if (a > 1e15) throw new Error("too large");\n');
    expect(withoutIds(fromRoot.stdout)).toContain(" - lib/twice.mjs:2 return n * 2;\n");
    repo.write({ "src/lib/twice.mjs": "export const twice = (n) => {\n  return n + n;\n};\n" });
    const fromHere = await repo.run(["list", "lib/twice.mjs:2"], "src");
    expect(withoutIds(fromHere.stdout)).toContain(" - src/lib/twice.mjs:2 return n + n;\n");
  });

  test("leaves a symbolic link, and the file it points to, alone", async ({ expect }) => {
    using repo = new Repo({});
    const outside = path.join(repo.dir, "../outside.mjs");
    fs.writeFileSync(outside, "export {};\n");
    fs.symlinkSync(outside, path.join(repo.dir, "link.mjs"));
    repo.commit({ "own.mjs": "export {};\n" });
    const check = `const fs = require("node:fs"); if (fs.readFileSync(${JSON.stringify(outside)}, "utf8") !== "export {};\\n") fs.writeFileSync(${JSON.stringify(`${outside}.changed`)}, "");`;

    const { stdout } = await repo.run(["run", "--json", "--commit", "HEAD", "--", "node", "-e", check]);
    expect(fs.existsSync(`${outside}.changed`)).toBe(false);
    expect(verdicts(stdout)).toEqual({ "own.mjs:1": "survived" });

    const named = await repo.run(["run", "link.mjs:1", "--", "node", "-e", check]);
    expect(named.stderr).toContain("cannot try link.mjs");
    expect(named.status).toBe(2);
  });

  test.for(["src/use.ts", "src/size.test-d.ts", "test/use.ts", "e2e/size.test.ts"])(
    "type-checks the changed files that import the line's file as well, such as %s",
    async (name, { expect }) => {
      const use = `import { size } from "../src/size.ts";\nexport const twice: number = size.width * 2;\n`;
      using repo = new Repo({ "tsconfig.json": TSCONFIG, "src/size.ts": "export const size = {};\n" });
      const changed = { "src/size.ts": "export const size = {\n  width: 1,\n};\n" };
      const run = async () => verdicts((await repo.run(["run", "--json", "--whole-lines", "--commit", "HEAD", "--", "node", "--version"])).stdout);
      repo.commit({ ...changed, [name]: use });
      expect(await run()).toMatchObject({ "src/size.ts:2": "types" });
      repo.commit({ "src/size.ts": "export const size = {};\n", [name]: null });
      repo.commit({ ...changed, "src/other.ts": "export const other = 1;\n" });
      expect(await run()).toMatchObject({ "src/size.ts:2": "survived" });
    },
  );

  test("marks the lines that the change only moves", async ({ expect }) => {
    const block = "export const long = (values) => {\n  return values.map((value) => value * 2);\n};\n";
    using repo = new Repo({ "a.js": `${block}export const a = 1;\n`, "b.js": "export const b = 1;\n" });
    repo.commit({ "a.js": "export const a = 1;\n", "b.js": `export const b = 1;\nexport const c = 1;\n${block}` });
    const command = ["--whole-lines", "--commit", "HEAD", "--", "node", "--version"];
    const { stdout } = await repo.run(["run", ...command]);
    expect(withoutIds(stdout)).toContain(" ✗ b.js:2 export const c = 1;\n ✗ b.js:4 (moved) return values.map((value) => value * 2);\n");
    const json = JSON.parse((await repo.run(["run", "--json", ...command])).stdout) as { lines: { line: number; moved?: true }[] };
    expect(json.lines.filter(({ moved }) => moved).map(({ line }) => line)).toEqual([3, 4, 5]);
  });

  test("names the tree of the files it tries", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "a\n" });
    const committed = repo.git("rev-parse", "HEAD^{tree}");
    repo.write({ "a.txt": "a\nb\n", "new.txt": "n\n" });
    const command = ["--", "node", "--version"];
    const [uncommitted, lines, head] = await Promise.all([
      repo.run(["run", "--since", "main", ...command]),
      repo.run(["run", "a.txt:1", ...command]),
      repo.run(["run", "--commit", "HEAD", ...command]),
    ]);
    repo.commit({});
    const now = repo.git("rev-parse", "HEAD^{tree}");
    expect(uncommitted.stderr).toContain(`maomao: tree ${now}\n`);
    expect(lines.stderr).toContain(`maomao: tree ${now}\n`);
    expect(head.stderr).toContain("has no parent");
    const back = await repo.run(["run", "--json", "--commit", "HEAD", ...command]);
    expect(back.stderr).toContain(`maomao: tree ${now}\n`);
    expect(now).not.toBe(committed);
  });

  test("leaves out the lines it is told to skip", async ({ expect }) => {
    using repo = new Repo({ "a/x.txt": "1\n" });
    repo.commit({ "a/x.txt": "1\n2\n3\n4\n", "a/y.txt": "1\n2\n" });
    const run = (...args: string[]) => repo.run(["run", "--json", ...args, "--", "node", "--version"], "a");
    const change = await run("--exclude", "x.txt:1-2,4", "--exclude", "y.txt:1", "--commit", "HEAD");
    expect(verdicts(change.stdout)).toEqual({ "a/x.txt:3": "survived", "a/y.txt:2": "survived" });
    const lines = await run("x.txt:1-3", "--exclude", "x.txt:2");
    expect(verdicts(lines.stdout)).toEqual({ "a/x.txt:1": "survived", "a/x.txt:3": "survived" });
    const part = await run("x.txt:1-3", "--exclude", "x.txt:2", "--sub", "\\d");
    expect(changes(part.stdout)).toEqual({ "1: 1 -> ": "survived", "3: 3 -> ": "survived" });
    const fromRoot = await run("--exclude", "a/x.txt:1-2,4", "--exclude", "a/y.txt:1", "--commit", "HEAD");
    expect(verdicts(fromRoot.stdout)).toEqual(verdicts(change.stdout));
  });

  test("skips lines around a change too", async ({ expect }) => {
    const before = "export const a = () => {\n  one();\n  two();\n  three();\n};\n";
    using repo = new Repo({ "a.js": before });
    repo.commit({ "a.js": before.replace("three", "four") });
    const { stdout } = await repo.run(["run", "--json", "--around", "--exclude", "a.js:2", "--commit", "HEAD", "--", "node", "--version"]);
    expect(verdicts(stdout)).toEqual({ "a.js:1": "skipped", "a.js:3": "survived", "a.js:4": "survived", "a.js:5": "skipped" });
  });

  test("tries only the changes it is given", async ({ expect }) => {
    const check = `import fs from "node:fs";\nif (!/retries: [1-9]/.test(fs.readFileSync("ci.yml", "utf8"))) process.exit(1);\n`;
    using repo = new Repo({ "check.mjs": check, "ci.yml": "# 3 tries\nretries: 3\ncache: true\n" });
    const run = (...args: string[]) => repo.run(["run", "ci.yml:1-3", ...args, "--", "node", "check.mjs"]);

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
    const json = await repo.run(["run", "--json", "a.go:1-3", ...command]);
    expect(verdicts(json.stdout)).toEqual({ "a.go:1": "skipped", "a.go:2": "survived", "a.go:3": "killed" });

    const part = await repo.run(["run", "a.go:1-3", "--sub", "sum := ", "--sub", "log", ...command]);
    expect(part.stderr).toContain("not counted, the code does not build: a.go:1 without `sum := ` (./a.go:3:9: undefined: sum)");
    expect(part.stdout).toContain("1 change(s) tried: 0 noticed, 1 not noticed");

    const nothing = await repo.run(["run", "a.go:1", ...command]);
    expect(nothing.stderr).toContain("not counted, the code does not build: a.go:1 (");
    expect(nothing.stderr).toContain("no line to try in a.go:1");
    expect(nothing.status).toBe(2);
  });

  test("does not take a slow first run, such as one that builds, for the budget", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "1\n2\n3\n" });
    const built = path.join(repo.dir, "../built");
    const command = ["--", "sh", "-c", `[ -e '${built}' ] || { sleep 2; touch '${built}'; }`];
    // Going by the first run, which takes 2 seconds, three more would be over the budget, and about 7s.
    const { status, stderr } = await repo.run(["run", "a.txt:1-3", "--budget", "7.5", ...command]);
    expect(stderr).toMatch(/trying 3 line\(s\), about [1-6]s/);
    expect(status).toBe(1);
  });

  test("stops before a run over the budget, and takes the shards it names", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "1\n2\n\n3\n4\n5\n6\n7\n8\n" });
    const slow = ["--", "node", "-e", "setTimeout(() => {}, 1000)"];
    const over = await repo.run(["run", "a.txt:1-9", "--budget", "5", ...slow]);
    expect(over.stderr).toMatch(/about \d+s in all, over the budget of 5s; run these one after another: --shard 1\/(\d), .*--shard \1\/\1\n/);
    expect(over.stdout).toBe("");
    expect(over.status).toBe(2);

    const hopeless = await repo.run(["run", "a.txt:1-9", "--budget", "1", ...slow]);
    expect(hopeless.stderr).toContain("over the budget of 1s; name a command that runs only the tests for these lines");

    const quick = ["--", "node", "--version"];
    const batch = async (spec: string) => Object.keys(verdicts((await repo.run(["run", "--json", "a.txt:1-9", "--shard", spec, ...quick])).stdout));
    expect([...(await batch("1/2")), ...(await batch("2/2"))]).toEqual([1, 2, 4, 5, 6, 7, 8, 9].map((line) => `a.txt:${line}`));
    expect(await batch("2/4")).toEqual(["a.txt:4", "a.txt:5"]);

    const none = await repo.run(["run", "a.txt:1", "--shard", "2/2", ...quick]);
    expect(none.stderr).toContain("shard 2/2 holds no line of a.txt:1");
    expect(none.status).toBe(2);
  });

  test("says how long it would take in all, and names no shard, when the first run alone is over the budget", async ({ expect }) => {
    using repo = new Repo({ "a.txt": "1\n2\n3\n" });
    const built = path.join(repo.dir, "../built");
    const command = ["--", "sh", "-c", `[ -e '${built}' ] || { sleep 2; touch '${built}'; }`];
    const { status, stderr } = await repo.run(["run", "a.txt:1-3", "--budget", "1.5", ...command]);
    expect(stderr).toMatch(/3 line\(s\), about ([3-9]|\d\d+)s in all, over the budget of 1\.5s; name a command that runs only the tests for these lines, or raise it\n/);
    expect(status).toBe(2);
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

    const plain = await repo.run(["run", "--json", "--commit", "HEAD"]);
    expect(verdicts(plain.stdout)).toEqual({ "src/add.ts:6": "killed" });

    const json = await repo.run(["run", "--json", "--around", "--commit", "HEAD"]);
    expect(verdicts(json.stdout)).toMatchObject({ "src/add.ts:1": "skipped", "src/add.ts:2": "survived", "src/add.ts:6": "killed" });
    expect(Object.keys(verdicts(json.stdout))).not.toContain("src/add.ts:10");
    expect(changes(json.stdout)).toEqual({
      "4: > -> !=": "killed",
      "4: b > 1e15 -> false": "survived",
      "4: > -> >=": "survived",
      "4: 1e15 -> 1000000000000001": "survived",
      '5: throw new Error("too large"); -> ;': "survived",
      "6: + -> -": "killed",
    });

    const text = await repo.run(["run", "--around", "--commit", "HEAD"]);
    expect(withoutIds(text.stdout)).toBe(
      [
        " ✗ 3 line(s) that the change leaves as they are, which --json has in full: src/add.ts:2,4-5",
        "",
        "2 line(s) tried: 1 needed, 1 not needed for the command to pass",
        "6 change(s) inside a line: 2 noticed, 4 not noticed",
        "",
      ].join("\n"),
    );
  });

  test("tries mocks that have tests of their own, and names the helpers it leaves out", async ({ expect }) => {
    const clock = (now: number) => `export const now = () => ${now};\n`;
    const clockTest = `import { expect, test } from "vitest";\nimport { now } from "./clock.ts";\ntest("ticks", () => {\n  expect(now()).toBe(2);\n});\n`;
    using repo = new Repo({ ...base, "src/mocks/clock.ts": clock(1) });
    repo.commit({ "src/mocks/clock.ts": clock(2), "src/mocks/clock.test.ts": clockTest, "test-helpers/limit.ts": "export const limit = 1;\n" });
    const { stdout, stderr } = await repo.run(["run", "--json", "--whole-lines", "--commit", "HEAD"]);
    expect(verdicts(stdout)).toEqual({ "src/mocks/clock.ts:1": "killed" });
    expect(stderr).toContain("taken for test helpers: test-helpers/limit.ts; --source <pathspec> tries them");
  });

  test("names a given change that the file does not parse with", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });
    const { stdout, stderr, status } = await repo.run(["run", "--json", "--commit", "HEAD", "--sub", " \\+ b", "--sub", "\\+"]);
    expect(changes(stdout)).toEqual({ "5:  + b -> ": "killed", "5: + -> ": "skipped" });
    expect(stderr).toContain("not tried, the file does not parse with it: src/add.ts:5 without `+`");
    expect(status).toBe(0);

    const broken = await repo.run(["run", "--commit", "HEAD", "--sub", "\\+"]);
    expect(broken.stderr).toContain("nothing to change in HEAD");
    expect(broken.status).toBe(2);
  });

  test("says that it only removes lines of a file that does not parse", async ({ expect }) => {
    using repo = new Repo({ "a.js": "export const a = (n) => (n > 1 ? 1 : 2;\n", "b.js": "export const b = (n) => n > 1;\n", "c.py": "c = 1 > 2\n" });
    const { stdout, stderr } = await repo.run(["list", "--json", "a.js:1", "b.js:1", "c.py:1"]);
    expect(stderr).toContain("maomao: changes inside a line are not tried, the file does not parse: a.js\n");
    const listed = (JSON.parse(stdout) as { lines: { file: string; change?: object }[] }).lines;
    expect([...new Set(listed.filter(({ change }) => change).map(({ file }) => file))]).toEqual(["b.js"]);

    for (const args of [["b.js:1", "c.py:1"], ["--whole-lines", "a.js:1"], ["a.js:1", "--sub", "1"]]) {
      const other = await repo.run(["list", ...args]);
      expect(other.stderr, args.join(" ")).not.toContain("does not parse");
      expect(other.status).toBe(0);
    }
  });

  test("works from a Git hook of another repository", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });
    using other = new Repo({});
    const { status, stderr } = await repo.run(["run", "--commit", "HEAD"], ".", { GIT_DIR: `${other.dir}/.git`, GIT_WORK_TREE: other.dir });
    expect(stderr).toContain("trying 2 line(s)");
    expect(status).toBe(1);
  });

  test.for([["--commit", "HEAD"], ["src/add.ts:3", "--", "node", "--version"]])(
    "works with variables in the environment that are not UTF-8, given %s",
    async (args, { expect }) => {
      using repo = new Repo(base);
      repo.commit({ "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });
      // Node gives a process no such value, so a shell does.
      const legacy = `LEGACY="$(printf 'caf\\351')" PATH="$(printf '/caf\\351'):$PATH" "$0" run --json --whole-lines "$@" || true`;
      const options = { cwd: repo.dir, env: { ...process.env, TMPDIR: repo.tmp, MAOMAO_CACHE: repo.cache } };
      const { stdout, stderr } = await promisify(execFile)("sh", ["-c", legacy, cli, ...args], options);
      expect(stdout, stderr).not.toBe("");
      expect(verdicts(stdout)).toMatchObject({ "src/add.ts:3": "survived" });
    },
  );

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

    const json = await repo.run(["run", "--json", "--commit", "HEAD"]);
    expect(verdicts(json.stdout)).toMatchObject({ "src/add.ts:2": "skipped", "src/add.ts:5": "survived", "src/add.ts:6": "killed" });
    expect(changes(json.stdout)).toEqual({
      "1: true -> false": "killed",
      "2: > -> !=": "killed",
      "2: strict && a > 1e15 -> strict": "killed",
      "2: strict && a > 1e15 -> a > 1e15": "survived",
      "2: strict && a > 1e15 -> false": "killed",
      "2: > -> >=": "survived",
      "2: 1e15 -> 1000000000000001": "survived",
      "6: Math.max(a + b, -1e15) -> undefined": "killed",
      "6: max -> min": "killed",
      "6: + -> -": "killed",
      "6: -1e15 -> 1e15": "killed",
      "6: 1e15 -> 1000000000000001": "survived",
    });

    const text = await repo.run(["run", "--commit", "HEAD"]);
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
        "12 change(s) inside a line: 8 noticed, 4 not noticed",
        "",
      ].join("\n"),
    );
    expect(text.status).toBe(1);

    const whole = await repo.run(["run", "--json", "--whole-lines", "--commit", "HEAD"]);
    expect(changes(whole.stdout)).toEqual({});
    expect(verdicts(whole.stdout)).toEqual(verdicts(json.stdout));
  });

  test("fails for a change alone", async ({ expect }) => {
    using repo = new Repo({ ...base, "tsconfig.json": TSCONFIG });
    const size = `export const add = (a: number, b: number, unit?: string) => {
  const sum = a + b;
  return unit !== undefined ? sum + unit.length : sum;
};
`;
    repo.commit({ "src/add.ts": size, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });

    const { stdout, status } = await repo.run(["run", "--json", "--commit", "HEAD"]);
    expect(Object.values(verdicts(stdout))).not.toContain("survived");
    expect(changes(stdout)).toEqual({
      "3: unit !== undefined -> true": "killed",
      "3: unit !== undefined -> false": "survived",
      "2: + -> -": "killed",
      "3: + -> -": "survived",
    });
    expect(status).toBe(1);
  });

  test("lists a branch of a `?:` that no test needs, whatever type error the change makes of the other", async ({ expect }) => {
    using repo = new Repo({ ...base, "tsconfig.json": TSCONFIG });
    // With the condition changed, `unit` can be undefined where it is not used. With one side alone, `kind`
    // cannot be the other. The last line is wrong from the start.
    const add = `export const add = (a: number, b: number, unit?: string) => {
  const has = unit !== undefined;
  const text: string =
    has
      ? unit
      : "none";
  const kind = has ? "long" : "short";
  Object.freeze([text, kind === "long", kind === "short"]);
  return a + b;
};
export const wrong: string = 1;
`;
    repo.commit({ "src/add.ts": add, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });

    const { stdout } = await repo.run(["run", "--json", "--commit", "HEAD"]);
    expect(changes(stdout)).toMatchObject({
      "4: has -> true": "types",
      "4: has -> false": "survived",
      "7: has -> true": "survived",
      "7: has -> false": "survived",
    });
  });

  test("lists a change that joins lines above a type error that the file has anyway", async ({ expect }) => {
    using repo = new Repo({ ...base, "tsconfig.json": TSCONFIG });
    const add = `export const add = (a: number, b: number) => {
  const parts = [a, b].filter(
    (n) => n !== 0,
  );
  return parts.reduce((x, y) => x + y, 0);
};
export const wrong: string = 1;
`;
    repo.commit({ "src/add.ts": add, "src/add.test.ts": base["src/add.test.ts"] + CLAMPS });

    const { stdout } = await repo.run(["run", "--json", "--commit", "HEAD"]);
    expect(changes(stdout)).toMatchObject({ "2: [a, b].filter(\n    (n) => n !== 0,\n  ) -> [a, b]": "survived" });
  });

  test.each([
    ["two changes", ["--since", "HEAD", "--commit", "HEAD"], "--since goes without --commit"],
    ["a commit in place of a path", ["HEAD"], "there is no HEAD here; a commit goes after --commit, or after --since for what changed since then"],
    ["a command without what to try", ["--", "true"], "name what to try, as in maomao run src -- true"],
    ["no command after --", ["--commit", "HEAD", "--"], "expected a command"],
    ["a timeout that is no number", ["--timeout", "soon"], "--timeout takes seconds"],
    ["a budget that is no number", ["--budget", "0"], "--budget takes seconds, got 0"],
    ["a shard that is none", ["--shard", "3/2"], "--shard takes <k>/<n>, got 3/2"],
    ["an unknown option, with its own help", ["--nope"], "usage: maomao run [options]"],
    ["whole lines beside a change", ["--whole-lines", "--sub", "a"], "--whole-lines goes without --sub"],
    ["a --to alone", ["--to", "a"], "--to goes right after"],
    ["a choice of files beside lines", ["--source", "src", "src/add.ts:1", "--", "true"], "--source chooses among files, not lines"],
    ["the lines around lines", ["--around", "src/add.ts:1", "--", "true"], "--around goes with --since or --commit"],
    ["no number of copies", ["--concurrency", "0"], "--concurrency takes a whole number from 1, got 0"],
    ["lines the file does not have", ["src/add.ts:1-2", "--", "true"], "src/add.ts has 1 line(s), not 1-2"],
    ["lines in reverse", ["src/add.ts:1-0", "--", "true"], "src/add.ts has 1 line(s), not 1-0"],
    ["a line before the first", ["src/add.ts:0", "--", "true"], "src/add.ts has 1 line(s), not 0"],
    ["a directory", ["src:1", "--", "true"], "cannot try src"],
    ["the current directory", [".:1", "--", "true"], "cannot try .: Git ignores it, or it is not a regular file"],
    ["lines that do not end", ["src/add.ts:1-", "--", "true"], "expected <path>:<lines>, such as src/add.ts:3 or src/add.ts:3,10-20, got src/add.ts:1-"],
    ["what is no file", ["src/no.ts:1-", "--", "true"], "there is no src/no.ts:1- here"],
    ["a file Git ignores", ["node_modules/vitest/package.json:1", "--", "true"], "cannot try node_modules/vitest/package.json"],
    ["a file that is not there", ["src/no.ts:1", "--", "true"], "cannot try src/no.ts"],
    ["a file outside the repository", ["../no.ts:1", "--", "true"], "cannot try ../no.ts"],
  ])("rejects %s", async (_, args, message) => {
    using repo = new Repo(base);
    const { status, stderr } = await repo.run(["run", ...args]);
    expect(stderr).toContain(message);
    expect(status).toBe(2);
  });
});
