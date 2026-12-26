import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { expect, test } from "vitest";
import { probed } from "../src/probe.ts";

/** Which of the offsets marked with `|` a run of the module reaches, by number. */
const reached = (marked: string, use?: string) => run(marked, use).flatMap((files, index) => (files?.has("t.test.ts") ? [index] : []));

function run(marked: string, use = "", worker = '{ filepath: "t.test.ts" }'): (Set<string> | undefined)[] {
  const offsets = [...marked.matchAll(/\|/g)].map((match, index) => match.index - index);
  const text = marked.replaceAll("|", "");
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "karaburi-probe-"));
  try {
    const out = path.join(dir, "hits");
    const probe = probed("a.ts", text, offsets, out);
    expect(probe!.text.split("\n").slice(0, text.split("\n").length - 1).length).toBe(text.split("\n").length - 1);
    fs.writeFileSync(path.join(dir, "a.ts"), probe!.text);
    fs.writeFileSync(path.join(dir, "b.mjs"), `globalThis.__vitest_worker__ = ${worker};\nconst m = await import("./a.ts");\n${use}`);
    execFileSync(process.execPath, ["b.mjs"], { cwd: dir });
    return probe!.reached();
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

test("tells which statements run", () => {
  const code = `#!/usr/bin/env node
"use strict";
import fs from "node:fs";
const |top = 1;
export function f(a: number, b = |2) {
  |if (a) {
    return |b;
  }
  switch (a) {
    case 0:
      |return top;
  }
}
function s() { "use strict"; return 1; }
export const g = (a: number) => |({ a });
export const h = (a: number) => a.|x;
export class C { m() { |return fs; } static { |0; } }
`;
  expect(reached(code)).toEqual([0, 1, 8]);
  expect(reached(code, "m.f(1);")).toEqual([0, 1, 2, 3, 8]);
  expect(reached(code, "m.f(0); m.g(1);")).toEqual([0, 1, 2, 4, 5, 8]);
  expect(reached(code, "new m.C().m();")).toEqual([0, 1, 7, 8]);
});

test("counts a function that is called before its declaration", () => {
  expect(reached("export const g = () => { return f(); function f(a = |1) { |return a; } };\n", "m.g();")).toEqual([0, 1]);
});

test("cannot tell for a process that is not a test's, or for a module that test files share", () => {
  const code = "const a = |1;\nexport const f = () => |a;\n";
  const file = new Set(["t.test.ts"]);
  expect(run(code, "m.f();")).toEqual([file, file]);
  expect(run(code, "", "undefined")).toEqual([undefined, new Set()]);
  expect(run(code, "m.f();", '{ filepath: "t.test.ts", config: { isolate: false } }')).toEqual([undefined, file]);
});

test("gives nothing for a file it cannot parse", () => {
  expect(probed("a.ts", "const = ;", [0], "out")).toBeUndefined();
  expect(probed("a.py", "a = 1", [0], "out")).toBeUndefined();
});
