import { describe, expect, test } from "vitest";
import { variants } from "../src/variants.ts";

const changes = (text: string, file = "a.ts", lines = text.split("\n").map((_, index) => index + 1)) =>
  variants(file, text, new Set(lines)).map(({ line, from, to }) => `${line}: ${from} -> ${to}`);

describe("variants", () => {
  test("changes each condition", () => {
    expect(changes("if (a === 1 && b) go();\nconst c = d ? 1 : 2;\n").sort()).toEqual([
      "1: && -> ||",
      "1: === -> !==",
      "1: a === 1 && b -> a === 1",
      "1: a === 1 && b -> b",
      "1: a === 1 && b -> false",
      "1: a === 1 && b -> true",
      "2: d -> false",
      "2: d -> true",
    ]);
  });

  test("cuts a default value to either side", () => {
    expect(changes("const a = b ?? 1;\n")).toEqual(["1: b ?? 1 -> b", "1: b ?? 1 -> 1"]);
  });

  test("does not make a loop endless", () => {
    expect(changes("while (a && b) go();\nfor (; c; ) go();\n")).toEqual(["1: a && b -> a", "1: a && b -> b", "1: && -> ||"]);
  });

  test("replaces each argument by the next one of its kind", () => {
    expect(changes('f(a, b, "x", c);\nnew G(1, 2);\nh(a, a);\ni(a, "x");\n')).toEqual([
      "1: a -> b",
      "1: b -> c",
      "1: c -> b",
      "2: 1 -> 2",
      "2: 2 -> 1",
    ]);
  });

  test("gives the whole text of each, with only the change in it", () => {
    const text = 'const label = "空振り 🏏"; if (a == b) go();\r\nstop();\r\n';
    expect(variants("a.js", text, new Set([1])).map((variant) => variant.text)).toEqual([
      text.replace("a == b", "true"),
      text.replace("a == b", "false"),
      text.replace("==", "!="),
    ]);
  });

  test("swaps the operator, not one in a comment beside it", () => {
    const text = "a /* && */ && // &&\n  b;\n";
    expect(variants("a.ts", text, new Set([1])).map((variant) => variant.text)).toContain("a /* && */ || // &&\n  b;\n");
  });

  test("keeps to the lines it is given, going by where the change starts", () => {
    const text = "if (\n  a &&\n  b\n) {\n  f(\n    c,\n    d,\n  );\n}\n";
    expect(changes(text, "a.ts", [3, 7])).toEqual(["7: d -> c"]);
    expect(changes(text, "a.ts", [1, 4])).toEqual([]);
  });

  test("leaves out a change that changes nothing, repeats another, or does not parse", () => {
    expect(changes("if (true) go();\n")).toEqual(["1: true -> false"]);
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
