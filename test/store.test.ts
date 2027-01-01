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
