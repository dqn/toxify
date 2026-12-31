import fs from "node:fs";
import path from "node:path";
import { describe, test } from "vitest";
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

/** Has the repository use a TypeScript, by default 6, whose tsc adds a line to a file each time it runs. */
function useTypeScript(repo: Repo, installed = "typescript6"): () => number {
  const log = path.join(repo.tmp, "../tsc-runs");
  const own = path.join(repo.dir, "src/node_modules");
  const real = fs.realpathSync(path.join(modules, installed));
  fs.mkdirSync(path.join(own, ".bin"), { recursive: true });
  fs.symlinkSync(real, path.join(own, "typescript"));
  fs.writeFileSync(path.join(own, ".bin/tsc"), `#!/bin/sh\necho run >> '${log}'\nexec node '${real}/bin/tsc' "$@"\n`, { mode: 0o755 });
  repo.commit({ "tsconfig.json": null, "src/tsconfig.json": FILES["tsconfig.json"] });
  return () => (fs.existsSync(log) ? fs.readFileSync(log, "utf8").trim().split("\n").length : 0);
}

describe.concurrent("the type check of added tests", () => {
  const added = (body: string) =>
    `import { expect, test } from "vitest";\nimport { size } from "./b.ts";\ntest("measures", () => {\n  ${body}\n  expect(size).toBeDefined();\n});\n`;
  const changed = 'import type { Box } from "./a.ts";\nexport const size = (box: Box) => (box ? 2 : 0);\n';

  // Before version 7, TypeScript stays in a process of its own.
  test.for([["typescript", 1], ["typescript6", 0]] as const)("runs once when no added test has an error, whatever else has, with %s", async ([installed, runs], { expect }) => {
    using repo = new Repo(FILES);
    const ran = useTypeScript(repo, installed);
    repo.commit({ "src/b.ts": changed, "src/b.test.ts": added("") });
    const { stdout } = await repo.run(["--json", "HEAD"]);
    expect(JSON.parse(stdout).tests).toMatchObject([{ name: "measures", verdict: "unproved" }]);
    expect(ran()).toBe(runs);
  });

  test.for([["typescript", 2], ["typescript6", 0]] as const)("does not count an error that a test has with the change too, with %s", async ([installed, runs], { expect }) => {
    using repo = new Repo(FILES);
    const ran = useTypeScript(repo, installed);
    repo.commit({ "src/b.ts": changed, "src/b.test.ts": added("const text: string = 1;") });
    const { stdout } = await repo.run(["--json", "HEAD"]);
    expect(JSON.parse(stdout).tests).toMatchObject([{ name: "measures", verdict: "unproved" }]);
    expect(ran()).toBe(runs);
  });
});

describe.concurrent("the type check of changes", () => {
  test("runs tsc for each change when the one that stays ends", async ({ expect }) => {
    using repo = new Repo(FILES);
    const ran = useTypeScript(repo);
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
    const ran = useTypeScript(repo);
    const { stdout, status } = await repo.run(["lines", "--json", "--whole-lines", "src/a.ts:5-13", "--", "node", "--version"]);
    expect(verdicts(stdout)).toMatchObject({ "src/a.ts:6": "types", "src/a.ts:9": "survived", "src/a.ts:10": "survived", "src/a.ts:13": "survived" });
    expect(status).toBe(1);
    expect(ran()).toBe(0);
  });
});
