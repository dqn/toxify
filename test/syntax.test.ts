import { expect, test } from "vitest";
import { emptyLines, parses } from "../src/syntax.ts";

const empty = (file: string, text: string) => [...emptyLines(file, text.split("\n"))].map((index) => index + 1);

test("finds the lines that hold only a comment or blanks", () => {
  expect(empty("a.ts", "a(); // one\n// two\n/* three */\n/* four */ b();\n/**\n * six\n */\n  * nine;\n")).toEqual([2, 3, 5, 6, 7, 9]);
  expect(empty("a.sh", "#!/bin/sh\n# two\necho '#'\n")).toEqual([2, 4]);
  expect(empty("a.txt", "# one\n// two\n")).toEqual([3]);
});

test("tells broken syntax from syntax it does not know", () => {
  expect(parses("a.ts", "const a: number = 1;")).toBe(true);
  expect(parses("a.ts", "enum A { B }")).toBe(true);
  expect(parses("a.ts", "const a = {")).toBe(false);
  expect(parses("a.tsx", "const a = <p>{b}</p>;")).toBe(true);
  expect(parses("a.tsx", "const a = {")).toBe(false);
  expect(parses("a.yml", "a: [")).toBeUndefined();
});
