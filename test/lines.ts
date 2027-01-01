import os from "node:os";

/** How many workers the program has on this machine: one less than the cores, as `WORKERS` in `src/vitest.rs`. */
export const WORKERS = Math.max(os.availableParallelism() - 1, 1);

export const TSCONFIG =
  '{"compilerOptions":{"strict":true,"module":"nodenext","allowImportingTsExtensions":true,"noEmit":true,"types":["node"],"skipLibCheck":true}}\n';

export const base = {
  "src/add.ts": "export const add = (a: number, b: number) => a + b;\n",
  "src/add.test.ts": `import { expect, test } from "vitest";\nimport { add } from "./add.ts";\ntest("adds", () => {\n  expect(add(1, 2)).toBe(3);\n});\n`,
};
export const GUARDED = `export const add = (a: number, b: number) => {
  // Too large to be exact.
  if (a > 1e15) throw new Error("too large");

  return a + b;
};
`;
export const CLAMPS = `test("adds more", () => {\n  expect(add(2, 2)).toBe(4);\n});\n`;

type Json = { lines: { file: string; line: number; change?: { from: string; to: string }; verdict: string }[] };
export const verdicts = (stdout: string) =>
  Object.fromEntries((JSON.parse(stdout) as Json).lines.filter((l) => !l.change).map((l) => [`${l.file}:${l.line}`, l.verdict]));
export const changes = (stdout: string) =>
  Object.fromEntries(
    (JSON.parse(stdout) as Json).lines.flatMap((l) => (l.change ? [[`${l.line}: ${l.change.from} -> ${l.change.to}`, l.verdict]] : [])),
  );

