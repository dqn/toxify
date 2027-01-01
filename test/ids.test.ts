import fs from "node:fs";
import path from "node:path";
import { describe, test } from "vitest";
import { base, CLAMPS, GUARDED } from "./lines.ts";
import { Repo } from "./repo.ts";

describe.concurrent("karaburi lines by ID", () => {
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

  test("keeps the ID of a change over several lines when the indentation changes", async ({ expect }) => {
    const code = "export const twice = (list) => {\n  const more = [\n    1, 2,\n    3, // the last\n  ];\n  return list\n    .filter((n) => n)\n    .map(\n      (n) => n * 2,\n    )\n    .concat(more);\n};\n";
    using repo = new Repo({ "a.js": code });
    const first = tried((await repo.run(["lines", "--list", "--json", "a.js:1-12"])).stdout);
    expect(first.filter(({ change }) => change && (change.from + change.to).includes("\n"))).toHaveLength(6);
    repo.write({ "a.js": `// Moved.\n${code.replace(/^(?=.)/gm, "\t\t")}`.replaceAll("\n", "\r\n") });
    const indented = tried((await repo.run(["lines", "--list", "--json", "a.js:2-13"])).stdout);
    expect(indented.map(({ id }) => id)).toEqual(first.map(({ id }) => id));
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

  test("tries again what an earlier run noticed, and shows what is lost", async ({ expect }) => {
    using repo = new Repo({ ...base, "src/add.ts": GUARDED, "src/add.test.ts": base["src/add.test.ts"] + 'test("throws", () => {\n  expect(() => add(2e15, 1)).toThrow();\n});\n' });
    const command = ["src/add.ts:1-6", "--", "vitest", "run", "src/add.test.ts"];
    const before = await repo.run(["lines", "--json", ...command]);
    const kept = path.join(repo.tmp, "../before.json");
    fs.writeFileSync(kept, before.stdout);
    const noticed = tried(before.stdout).filter(({ verdict }) => verdict === "killed").map(({ id }) => id);
    const same = await repo.run(["lines", "--json", "--again", kept, ...command]);
    expect(tried(same.stdout).map(({ id, verdict }) => [id, verdict])).toEqual(noticed.map((id) => [id, "killed"]));
    expect(same.status).toBe(0);

    repo.write({ "src/add.test.ts": base["src/add.test.ts"], "src/add.ts": GUARDED.replace("a + b", "b + a") });
    const less = await repo.run(["lines", "--again", kept, ...command]);
    expect(less.stdout).toContain(' ✗ src/add.ts:3 if (a > 1e15) throw new Error("too large");');
    expect(less.stdout).not.toContain("✓");
    expect(less.stderr).toMatch(/\d+ of the \d+ that .*before\.json noticed are not in src\/add\.ts:1-6 any more/);
    expect(less.status).toBe(1);

    const wrong = await repo.run(["lines", "--again", path.join(repo.dir, "package.json"), ...command]);
    expect(wrong.stderr).toContain("is not a result of karaburi lines --json");
    expect(wrong.status).toBe(2);
  });
});
