import { expect, test } from "vitest";
import { shorterRegexes } from "../src/regex.ts";

test.each<[string, string[]]>([
  ["/^a$/", ["/a$/", "/^a/"]],
  [String.raw`/\ba\B/`, [String.raw`/a\B/`, String.raw`/\ba/`]],
  ["/a|b|c/", ["/b|c/", "/a|c/", "/a|b/"]],
  ["/x(?:a|b)/", ["/x(?:b)/", "/x(?:a)/"]],
  ["/x(?<n>a|b)/", ["/x(?<n>b)/", "/x(?<n>a)/"]],
  ["/a(?=b)(?<!c)/", ["/a(?<!c)/", "/a(?=b)/"]],
  ["/a/gims", ["/a/gms", "/a/gis", "/a/gim"]],
  [String.raw`/[$^|(]\$\|\^\(/`, []],
  ["/[]|]a/", ["/]a/", "/[]/"]],
  [String.raw`/[\]$]/`, []],
  ["/a+/gu", []],
])("%s is cut to %j", (regex, cut) => {
  expect(shorterRegexes(regex)).toEqual(cut);
});

test("leaves out a cut that is no longer a regex", () => {
  expect(shorterRegexes("/^/")).toEqual([]);
  expect(shorterRegexes(String.raw`/(?<a>x)|(?<b>y)\k<a>/`)).toEqual(["/(?<a>x)/"]);
});
