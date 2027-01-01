import fs from "node:fs";
import path from "node:path";
import { describe, test } from "vitest";
import { changes } from "./lines.ts";
import { Repo } from "./repo.ts";

describe.concurrent("what a run keeps for the next one", () => {
  const files = {
    "src/size.ts": 'import { limit } from "./limit.ts";\nexport const isLong = (name: string) => {\n  return name.length > limit;\n};\n',
    "src/limit.ts": "export const limit = 3;\n",
    "src/size.test.ts": `import { expect, test } from "vitest";
import { isLong } from "./size.ts";
test("is long", () => {
  expect([isLong("abcde"), isLong("a")]).toEqual([true, false]);
});
`,
  };
  const args = ["lines", "--json", "src/size.ts:3", "--", "vitest", "run"];
  const found = { "3: > -> >=": "survived", "3: > -> !=": "killed", "3: name.length > limit -> false": "killed" };
  const filesIn = (dir: string) => fs.readdirSync(dir, { recursive: true, withFileTypes: true }).filter((one) => one.isFile()).map((one) => path.join(one.parentPath, one.name));

  test("has Vitest make again only of the changed files what it runs", async ({ expect }) => {
    using repo = new Repo(files);
    const log = `${repo.dir}-made`;
    const transform = `(_, id) => void (id.includes("/src/") && fs.appendFileSync(${JSON.stringify(log)}, id.split("/").at(-1) + "\\n"))`;
    repo.commit({ "vitest.config.ts": `import fs from "node:fs";\nexport default { plugins: [{ name: "noting", transform: ${transform} }] };\n` });
    const made = async () => {
      fs.writeFileSync(log, "");
      const { stdout } = await repo.run(args);
      expect(changes(stdout)).toMatchObject(found);
      return new Set(fs.readFileSync(log, "utf8").split("\n").filter(Boolean));
    };
    expect(await made()).toEqual(new Set(["size.ts", "limit.ts", "size.test.ts"]));
    expect(await made()).toEqual(new Set(["size.ts"]));
    expect(filesIn(repo.cache).filter((file) => fs.readFileSync(file, "utf8").includes("__karaburi"))).toEqual([]);
    // What is installed can be another one now.
    repo.commit({ "package.json": '{"type":"module","private":true}\n' });
    expect(await made()).toEqual(new Set(["size.ts", "limit.ts", "size.test.ts"]));
    expect(await made()).toEqual(new Set(["size.ts"]));
    repo.commit({ "vitest.config.ts": repo.read("vitest.config.ts").replace("default {", "default { test: { fsModuleCache: false },") });
    await made();
    expect(await made()).toEqual(new Set(["size.ts", "limit.ts", "size.test.ts"]));
  });

  describe("about the tests that reach a change", () => {
    const noting = (log: string) => `import fs from "node:fs";\nfs.appendFileSync(${JSON.stringify(log)}, import.meta.url.split("/").at(-1) + "\\n");\n`;
    /** What ran the files that note it, since the last call. */
    const notedIn = (log: string) => {
      const noted = fs.existsSync(log) ? fs.readFileSync(log, "utf8").split("\n").filter(Boolean) : [];
      fs.rmSync(log, { force: true });
      return new Set(noted);
    };
    const lines = ["lines", "--json", "src/size.ts:3"];

    test("runs those alone, as long as only test files change", async ({ expect }) => {
      using repo = new Repo(files);
      const log = `${repo.dir}-ran`;
      const other = 'import { test } from "vitest";\nimport { isLong } from "./size.ts";\ntest("other", () => void isLong);\n';
      repo.commit({ "src/size.test.ts": noting(log) + files["src/size.test.ts"], "src/other.test.ts": noting(log) + other });
      const run = async (expected = found) => {
        const { stdout, stderr } = await repo.run(lines);
        expect(changes(stdout)).toMatchObject(expected);
        return { ran: notedIn(log), isLeftOut: stderr.includes("left out 1 test file(s) that reach none of it") };
      };
      const both = new Set(["size.test.ts", "other.test.ts"]);
      expect(await run()).toEqual({ ran: both, isLeftOut: false });
      const stricter = repo.read("src/size.test.ts").replace('isLong("a")]).toEqual([true, false])', 'isLong("a"), isLong("abc")]).toEqual([true, false, false])');
      repo.write({ "src/size.test.ts": stricter });
      expect(await run({ ...found, "3: > -> >=": "killed" })).toEqual({ ran: new Set(["size.test.ts"]), isLeftOut: true });
      repo.write({ "src/other.test.ts": `${repo.read("src/other.test.ts")}// Another one.\n` });
      expect(await run({ ...found, "3: > -> >=": "killed" })).toEqual({ ran: both, isLeftOut: false });
      repo.write({ "src/unrelated.ts": "export {};\n" });
      expect(await run({ ...found, "3: > -> >=": "killed" })).toEqual({ ran: both, isLeftOut: false });
    });

    for (const needs of [false, true]) {
      test(`leaves out the long ones of a file${needs ? ", but not when another test needs them" : ""}`, async ({ expect }) => {
        using repo = new Repo(files);
        const log = `${repo.dir}-ran`;
        const long = `let state = "";
test("prepares", async () => {
  fs.appendFileSync(${JSON.stringify(log)}, "prepares\\n");
  await new Promise((resolve) => setTimeout(resolve, 1500));
  state = "ready";
});
`;
        const test = files["src/size.test.ts"].replace("test(", `${long}test(`).replace("  expect(", needs ? '  expect(state).toBe("ready");\n  expect(' : "  expect(");
        repo.commit({ "src/size.test.ts": noting(log) + test });
        const run = async () => {
          const { stdout } = await repo.run(lines);
          expect(changes(stdout)).toMatchObject(found);
          return notedIn(log).has("prepares");
        };
        expect(await run()).toBe(true);
        expect(await run()).toBe(needs);
      });
    }
  });

  test("gives runs at the same time a place each, and takes that of a run that was killed", async ({ expect }) => {
    using repo = new Repo(files);
    const { child, result } = repo.start(args);
    while (fs.readdirSync(repo.tmp).length === 0) await new Promise((resolve) => setTimeout(resolve, 5));
    const places = fs.readdirSync(repo.tmp);
    child.kill("SIGKILL");
    await result;
    const runs = await Promise.all([repo.run(args), repo.run(args)]);
    for (const { stdout } of runs) expect(changes(stdout)).toMatchObject(found);
    expect(places.every((name) => name.startsWith("karaburi-"))).toBe(true);
    expect(await repo.left()).toEqual([]);
  });
});
