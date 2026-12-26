import fs from "node:fs";
import path from "node:path";
import { describe, test } from "vitest";
import { Runner } from "../src/child.ts";
import { Copy } from "../src/copy.ts";
import { Git } from "../src/git.ts";
import { Types } from "../src/types.ts";
import { verdicts } from "./lines.ts";
import { Repo } from "./repo.ts";

const modules = path.resolve(import.meta.dirname, "../node_modules");
const OPTIONS = { strict: true, module: "nodenext", allowImportingTsExtensions: true, noEmit: true, types: ["node"], skipLibCheck: true };

const FILES = {
  "tsconfig.json": JSON.stringify({ compilerOptions: OPTIONS }),
  "src/a.ts": `import { size } from "./b.ts";
declare global {
  var karaburi: number;
}
export class Box {
  private readonly mark = 1;
  same = (other: Box) => other.mark === this.mark;
}
export const wrong: string = 1;
export const known: number = size(new Box());
export type Shape = { kind: "square"; side: number } | { kind: "circle"; radius: number };
export const shape: Shape = { kind: "square", side: process.pid };
export const free = 1;
`,
  "src/b.ts": 'import type { Box } from "./a.ts";\nexport const size = (box: Box) => (box ? 1 : 0);\n',
  "src/c.ts": 'import { free, shape } from "./a.ts";\nexport const area = shape.kind === "square" ? shape.side : 0;\nexport const one: number = free;\n',
};

const TEXT = FILES["src/a.ts"];
const CHANGES: [string, string, boolean][] = [
  ["export const free = 1;", "export const free = 2;", false],
  ["export const free = 1;", 'export const free = "1";', true],
  ["  private readonly mark = 1;\n", "\n", true],
  ["new Box()", "1", true],
  ["export const wrong: string = 1;", "export const wrong: string = 2;", false],
  ["export const wrong: string = 1;", "\n", false],
  ["process.pid", "globalThis.karaburi", false],
  ["process.pid", '"4"', true],
  ["side: number", "length: number", true],
  ["export const free = 1;", "export const free = (1;", true],
  ["export const free = 1;", "export const free = 3;", false],
];

/** Has the repository use TypeScript 6, whose tsc adds a line to a file each time it runs. */
function useTypeScript6(repo: Repo): () => number {
  const log = path.join(repo.tmp, "../tsc-runs");
  const own = path.join(repo.dir, "src/node_modules");
  const real = fs.realpathSync(path.join(modules, "typescript6"));
  fs.mkdirSync(path.join(own, ".bin"), { recursive: true });
  fs.symlinkSync(real, path.join(own, "typescript"));
  fs.writeFileSync(path.join(own, ".bin/tsc"), `#!/bin/sh\necho run >> '${log}'\nexec node '${real}/bin/tsc' "$@"\n`, { mode: 0o755 });
  repo.commit({ "tsconfig.json": null, "src/tsconfig.json": FILES["tsconfig.json"] });
  return () => (fs.existsSync(log) ? fs.readFileSync(log, "utf8").trim().split("\n").length : 0);
}

describe.concurrent("the type check of changes", () => {
  for (const [name, isOld] of [["TypeScript 6, which stays", true], ["TypeScript 7, which starts for each", false]] as const) {
    test(`finds what a change makes wrong (${name})`, async ({ expect }) => {
      using repo = new Repo(FILES);
      const ran = isOld ? useTypeScript6(repo) : () => 0;
      const runner = new Runner();
      const copy = await Copy.create(new Git(repo.dir));
      const types = new Types(runner, copy, ["src/a.ts", "src/c.ts"]);
      try {
        // What the copy has on the disk does not matter, as a test can run there at the same time.
        copy.write("src/a.ts", "export {};\n");
        const found = await Promise.all(CHANGES.map(([from, to]) => types.worsens("src/a.ts", TEXT.replace(from, to))));
        expect(found).toEqual(CHANGES.map(([, , worse]) => worse));
        expect(ran()).toBe(0);
      } finally {
        await types.close();
        await copy.remove();
      }
    });
  }

  test("runs tsc for each change when the one that stays ends", async ({ expect }) => {
    using repo = new Repo(FILES);
    const ran = useTypeScript6(repo);
    const main = path.join(repo.dir, "src/node_modules/typescript");
    fs.rmSync(main);
    fs.mkdirSync(main);
    fs.writeFileSync(path.join(main, "package.json"), '{"name":"typescript","version":"6.0.3","main":"index.js"}');
    fs.writeFileSync(path.join(main, "index.js"), "process.exit(1);\n");
    const { stdout } = await repo.run(["lines", "--json", "--whole-lines", "src/a.ts:13-13", "src/c.ts:3-3", "--", "node", "--version"]);
    expect(verdicts(stdout)).toEqual({ "src/a.ts:13": "types", "src/c.ts:3": "survived" });
    expect(ran()).toBeGreaterThan(0);
  });

  test("goes on with other changes while it checks one", async ({ expect }) => {
    using repo = new Repo(FILES);
    const ran = useTypeScript6(repo);
    const { stdout, status } = await repo.run(["lines", "--json", "--whole-lines", "src/a.ts:5-13", "--", "node", "--version"]);
    expect(verdicts(stdout)).toMatchObject({ "src/a.ts:6": "types", "src/a.ts:9": "survived", "src/a.ts:10": "survived", "src/a.ts:13": "survived" });
    expect(status).toBe(1);
    expect(ran()).toBe(0);
  });
});
