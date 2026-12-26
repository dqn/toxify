import { describe, expect, test } from "vitest";
import { linesAround, variants } from "../src/variants.ts";

const changes = (text: string, file = "a.ts", lines = text.split("\n").map((_, index) => index + 1)) =>
  variants(file, text, new Set(lines)).map(({ line, from, to }) => `${line}: ${from} -> ${to}`);

describe("variants", () => {
  test("changes each condition", () => {
    expect(changes("if (a === c && b) {}\nconst e = d ? f : g;\n").sort()).toEqual([
      "1: && -> ||",
      "1: === -> !==",
      "1: a === c && b -> a === c",
      "1: a === c && b -> b",
      "1: a === c && b -> false",
      "1: a === c && b -> true",
      "2: d -> false",
      "2: d -> true",
    ]);
  });

  test("cuts a default value to either side", () => {
    expect(changes("const a = b ?? c;\n")).toEqual(["1: b ?? c -> b", "1: b ?? c -> c"]);
  });

  test("does not make a loop endless", () => {
    expect(changes("while (a && b) {}\nfor (; c; ) {}\n")).toEqual(["1: a && b -> a", "1: a && b -> b", "1: && -> ||"]);
  });

  test("replaces each argument by the next one of its kind", () => {
    expect(changes('f(a, b, {}, c);\nnew G(a, b);\nh(a, a);\ni(a, {});\n')).toEqual([
      "1: a -> b",
      "1: b -> c",
      "1: c -> b",
      "2: a -> b",
      "2: b -> a",
    ]);
  });

  test("replaces a method call by what it is called on", () => {
    expect(changes("const a = b.filter(c).slice(d);\nconst d = e.trim();\n")).toEqual([
      "1: b.filter(c).slice(d) -> b.filter(c)",
      "1: b.filter(c) -> b",
      "2: e.trim() -> e",
    ]);
    expect(changes("d = f(a);\nd = a[b](c);\nd = new a.B(c);\n")).toEqual([]);
  });

  test("leaves a statement that is a line by itself to the removal of the line", () => {
    expect(changes("a.b();\na = b;\nthrow a;\n")).toEqual([]);
    expect(changes("await a.b();\nc?.d();\n")).toEqual(["1: await a.b() -> a.b()", "2: ?. -> ."]);
  });

  test("removes each element of an array, other than one on a line of its own", () => {
    expect(changes("const a = [b, ...c, d];\n")).toEqual(["1: b,  -> ", "1: ...c,  -> ", "1: , d -> "]);
    expect(changes("const a = [\n  b,\n  c, d,\n  e\n];\n")).toEqual(["3: c,  -> ", "3: d,\n   -> "]);
    expect(changes("const a = [b,], [c] = d, e = [, f];\n")).toEqual(["1: b, -> "]);
    expect(changes("const a = [b, c, , d];\n")).toEqual(["1: b,  -> ", "1: , c -> "]);
  });

  test("cuts each part of a regex", () => {
    expect(changes("const a = /^b$/i;\n")).toEqual(["1: /^b$/i -> /b$/i", "1: /^b$/i -> /^b/i", "1: /^b$/i -> /^b$/"]);
  });

  test("removes each property of an object, other than one on a line of its own", () => {
    expect(changes("const a = { b, ...c, d: e };\n")).toEqual(["1: b,  -> ", "1: ...c,  -> ", "1: , d: e -> "]);
    expect(changes("const a = {\n  b,\n  c: d,\n};\nconst { e } = f({ g });\n")).toEqual(["5:  g  -> "]);
  });

  test("removes a statement that shares its line or takes several", () => {
    expect(changes("if (a) b();\n")).toEqual(["1: a -> true", "1: a -> false", "1: b(); -> ;"]);
    expect(changes("a.b(\n);\nthrow a(\n);\n")).toEqual(["1: a.b(\n); -> ;", "3: throw a(\n); -> ;"]);
  });

  test("does not wait for a promise", () => {
    expect(changes("const a = await b;\nc(await d);\n")).toEqual(["1: await b -> b", "2: await d -> d"]);
  });

  test("empties what a function returns", () => {
    expect(changes("function a() { return b.c; }\n")).toEqual(["1: b.c -> undefined"]);
    expect(changes("const a = () => b(c);\nconst d = () => [e];\n")).toEqual(["1: b(c) -> undefined", "2: [e] -> []"]);
    expect(changes("const a = (b) => b.has(c);\n")).toEqual(["1: b.has(c) -> true", "1: b.has(c) -> false", "1: b.has(c) -> b"]);
    expect(changes("const a = (b) => b in c;\n")).toEqual(["1: b in c -> true", "1: b in c -> false"]);
    expect(changes("() => {};\n() => undefined;\n() => null;\nfunction a() { return; }\nconst b = () => ({});\n")).toEqual([]);
  });

  test("changes numbers and booleans", () => {
    expect(changes("const a = 10, b = false, c = 0x1f, d = 0.5;\n")).toEqual(["1: 10 -> 11", "1: false -> true", "1: 0x1f -> 32", "1: 0.5 -> 1.5"]);
    expect(changes("const a = 1n, b = 1e300, c = null;\n")).toEqual([]);
  });

  test("moves the boundary of a comparison", () => {
    expect(changes("const a = b < c;\nconst d = b >= c;\n")).toEqual(["1: < -> <=", "2: >= -> >"]);
  });

  test("changes arithmetic, other than the joining of strings", () => {
    expect(changes("const a = b + c * d;\nlet e = -f;\ne += b;\ne ||= b;\ne++;\n")).toEqual([
      "1: + -> -",
      "1: * -> /",
      "2: -f -> f",
      "3: += -> -=",
      "4: ||= -> =",
      "5: ++ -> --",
    ]);
    expect(changes('const a = "" + b + c, d = b + (`${c}` + e);\n').filter((change) => change.includes("+ ->"))).toEqual([]);
    expect(changes("for (;; a++) {}\n--b;\n")).toEqual(["2: -- -> ++"]);
  });

  test("drops a negation, other than that of a whole condition", () => {
    expect(changes("const a = !b;\nif (!c) {}\n")).toEqual(["1: !b -> b", "2: !c -> true", "2: !c -> false"]);
  });

  test("reads on without a check for null", () => {
    expect(changes("const a = b?.c, d = b?.[c], e = b?.();\n")).toEqual(["1: ?. -> .", "1: ?. -> ", "1: ?. -> "]);
    expect(variants("a.ts", "a = b?.c?.[d];\n", new Set([1])).map(({ text }) => text)).toEqual(["a = b?.c[d];\n", "a = b.c?.[d];\n"]);
  });

  test("swaps a method for its counterpart", () => {
    expect(changes("const a = b.startsWith(c), d = Math.min(e), f = b.some(g);\n")).toEqual([
      "1: startsWith -> endsWith",
      "1: min -> max",
      "1: some -> every",
    ]);
  });

  test("empties strings", () => {
    expect(changes("const a = \"b\", c = `d${e}`, f = '', g = ``;\n")).toEqual(['1: "b" -> ""', "1: `d${e}` -> ``"]);
  });

  test("leaves alone strings that name something, are types, or are for people to read", () => {
    const names = [
      '"use strict";',
      'import a from "b";',
      'export * from "b";',
      'const c = import("b");',
      'let d: "e" | -1 | true;',
      'const f = typeof g === "string";',
      'throw new Error("no such file");',
      'const h = "the name of the file";',
      'const i = `the name of ${j}`;',
      'interface K { "l-m": 1 }',
      'enum N { "o-p" }',
    ];
    expect(changes(`${names.join("\n")}\n`).filter((change) => /-> (""|``)$|-> (2|false)$/.test(change))).toEqual([]);
    expect(changes('const a = { "b-c": d, e: f };\n')).toEqual(['1: "b-c": d,  -> ', "1: , e: f -> "]);
    expect(changes('const a = "for (const b of the) {";\n')).toHaveLength(1);
  });

  test("gives the whole text of each, with only the change in it", () => {
    const text = '/* 空振り 🏏 */ if (a == b) {}\r\nstop();\r\n';
    expect(variants("a.js", text, new Set([1])).map((variant) => variant.text)).toEqual([
      text.replace("a == b", "true"),
      text.replace("a == b", "false"),
      text.replace("==", "!="),
    ]);
  });

  test("swaps the operator, not one in a comment beside it", () => {
    const text = "a /* && */ // &&\n  && b;\n";
    expect(variants("a.ts", text, new Set([2])).map((variant) => variant.text)).toEqual(["a /* && */ // &&\n  || b;\n"]);
  });

  test("keeps to the lines it is given, going by where the change starts", () => {
    const text = "if (\n  a &&\n  b\n) {\n  f(\n    c,\n    d,\n  );\n}\n";
    expect(changes(text, "a.ts", [3, 7])).toEqual(["7: d -> c"]);
    expect(changes(text, "a.ts", [1, 4])).toEqual([]);
  });

  test("leaves out a change that changes nothing, repeats another, or does not parse", () => {
    expect(changes("if (true) {}\n")).toEqual(["1: true -> false"]);
    expect(changes("if (a && a) go();\n").filter((change) => change.endsWith("-> a"))).toHaveLength(1);
    expect(changes("a ?? (b || c);\n")).toContain("1: || -> &&");
    expect(changes("a || function () {};\n")).toEqual(["1: a || function () {} -> a", "1: || -> &&"]);
    expect(changes("f(...a, ...b);\n")).toEqual(["1: ...a -> ...b", "1: ...b -> ...a"]);
  });

  test("reads JSX, and nothing it has no parser for", () => {
    expect(changes("const a = b ? <p>{c}</p> : null;\n", "a.tsx")).toEqual(["1: b -> true", "1: b -> false"]);
    expect(changes("if (a && b) {}\n", "a.go")).toEqual([]);
    expect(changes("if (a && b) {\n", "a.ts")).toEqual([]);
  });
});

describe("linesAround", () => {
  const around = (text: string, line: number, file = "a.ts") => [...linesAround(file, text, new Set([line]))];
  const nested = "const a = () => {\n  b();\n  function c() {\n    d();\n  }\n  e();\n};\nf();\n";

  test("gives the lines of the innermost function", () => {
    expect(around(nested, 4)).toEqual([3, 4, 5]);
    expect(around(nested, 5)).toEqual([3, 4, 5]);
    expect(around(nested, 6)).toEqual([1, 2, 3, 4, 5, 6, 7]);
    expect(around("a(function () {\n  b();\n});\n", 2)).toEqual([1, 2, 3]);
  });

  test("gives none outside a function, in a long one, or in another language", () => {
    expect(around(nested, 8)).toEqual([]);
    const long = (lines: number) => `() => {\n${"a();\n".repeat(lines - 2)}}\n`;
    expect(around(long(60), 2)).toHaveLength(60);
    expect(around(long(61), 2)).toEqual([]);
    expect(around("func a() {\n  b()\n}\n", 2, "a.go")).toEqual([]);
  });
});
