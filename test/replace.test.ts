import { describe, expect, test } from "vitest";
import { readReplacements, replaced } from "../src/replace.ts";

type Option = [name: "sub" | "sub-literal" | "to", value: string];
const read = (...options: Option[]) => readReplacements(options.map(([name, value]) => ({ name, value })));
const all = (text: string) => new Set(text.split("\n").map((_, index) => index + 1));
const changes = (text: string, options: Option[], lines = all(text)) =>
  read(...options).flatMap((replacement) => replaced(text, lines, replacement)).map(({ line, from, to }) => [line, from, to]);
const texts = (text: string, ...options: Option[]) =>
  read(...options).flatMap((replacement) => replaced(text, all(text), replacement)).map((change) => change.text);

describe("replaced", () => {
  test("removes each match, one at a time", () => {
    expect(texts("a -s b -s\n", ["sub", " -s"])).toEqual(["a b -s\n", "a -s b\n"]);
  });

  test("puts the text of --to in place of the --sub before it", () => {
    expect(changes("a b c", [["sub", "a"], ["to", "x"], ["sub", "b"], ["sub", "c"], ["to", ""]])).toEqual([
      [1, "a", "x"],
      [1, "b", ""],
      [1, "c", ""],
    ]);
  });

  test("fills in the groups", () => {
    expect(texts("f(a, b)", ["sub", String.raw`(\w), (?<last>\w)`], ["to", "$<last>, $1"])).toEqual(["f(b, a)"]);
    expect(texts("a", ["sub", "(a)|(b)"], ["to", "[$&$2$$]${1}"])).toEqual(["[a$]${1}"]);
  });

  test("takes --sub-literal and its --to as plain text", () => {
    expect(texts("/^a|b$/ $1", ["sub-literal", "^a|b$"], ["to", String.raw`$1\1`])).toEqual([String.raw`/$1\1/ $1`]);
  });

  test("matches across lines, and keeps the numbers of the lines after them", () => {
    expect(texts("if (a) {\n  b();\n}\nc();\n", ["sub", String.raw`if \(a\) \{\n\s*(.*)\n\}`], ["to", "$1"])).toEqual([
      "b();\n\n\nc();\n",
    ]);
    expect(texts("a\nb\n", ["sub", "^b$"], ["to", "x\ny"])).toEqual(["a\nx\ny\n"]);
  });

  test("keeps to the given lines", () => {
    const text = "a\na\nb\na\nb\n";
    expect(changes(text, [["sub", "a"]], new Set([2, 4]))).toEqual([[2, "a", ""], [4, "a", ""]]);
    expect(changes(text, [["sub", String.raw`a\nb`]], new Set([2, 4, 5]))).toEqual([[4, "a\nb", ""]]);
    expect(changes(text, [["sub", "^"], ["to", "x"]])).toEqual([]);
    expect(changes(text, [["sub", "a"], ["to", "a"]])).toEqual([]);
  });
});

describe("readReplacements", () => {
  test.each<[string, Option[], string]>([
    ["a --to without a --sub", [["to", "x"]], "--to goes right after a --sub or a --sub-literal"],
    ["a second --to", [["sub", "a"], ["to", "x"], ["to", "y"]], "--to goes right after"],
    ["a broken regex", [["sub", "("]], "--sub ("],
    ["a group the regex does not have", [["sub", "(a)"], ["to", "$2"]], "--to $2 names a group that --sub (a) does not have"],
    ["a name the regex does not have", [["sub", "(?<x>a)"], ["to", "$<y>"]], "names a group"],
    ["a group written as in sed", [["sub", "(a)"], ["to", String.raw`\1`]], String.raw`write $1, not \1`],
    ["the same without a group", [["sub", "a"], ["to", String.raw`\1`]], String.raw`write $1, not \1`],
  ])("rejects %s", (_, options, message) => {
    expect(() => read(...options)).toThrow(message);
  });
});
