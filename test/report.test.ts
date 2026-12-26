import { expect, test } from "vitest";
import { report } from "../scripts/report.ts";
import type { LogRecord } from "../src/log.ts";

let minute = 0;
function run(branch: string, tests: Record<string, string>, more: Partial<LogRecord> = {}): LogRecord {
  const unproved = Object.values(tests).includes("unproved");
  return {
    at: new Date(Date.UTC(2026, 0, 1, 0, minute++)).toISOString(),
    repository: "/repo/.git",
    branch,
    directory: "",
    head: `head-${minute}`,
    exit: unproved ? 1 : 0,
    ms: 4000,
    tests: Object.entries(tests).map(([name, verdict]) => ({
      file: "a.test.ts",
      name,
      verdict: verdict.split(":")[0] as LogRecord["tests"][number]["verdict"],
      ...(verdict.includes(":") ? { reason: verdict.split(":")[1] } : {}),
    })),
    ...more,
  };
}

const never = () => false;

test("follows each test through the runs of its branch", () => {
  const result = report(
    [
      run("a", { fixed: "unproved", allowed: "unproved", dropped: "unproved", fine: "proved" }),
      run("a", { fixed: "proved", allowed: "ignored:keeps order", fine: "proved" }),
      run("a", { fixed: "proved", allowed: "ignored:keeps order", fine: "proved" }),
      run("b", { fixed: "unproved" }),
    ],
    never,
  );
  const names = (tests: { branch: string | null; name: string }[]) => tests.map((test) => `${test.branch} ${test.name}`);
  expect(result.judged).toBe(5);
  expect(names(result.fixed)).toEqual(["a fixed"]);
  expect(names(result.dropped)).toEqual(["a dropped"]);
  expect(names(result.ignored)).toEqual(["a allowed"]);
  expect(result.ignored[0]?.reason).toBe("keeps order");
  expect(names(result.open)).toEqual(["b fixed"]);
});

test("does not call a test dropped for a run elsewhere, or for one that judged nothing", () => {
  const result = report(
    [
      run("a", { left: "unproved" }, { directory: "x" }),
      run("a", { other: "proved" }, { directory: "y" }),
      run("a", {}, { directory: "x", exit: 143 }),
    ],
    never,
  );
  expect(result.open.map((test) => test.name)).toEqual(["left"]);
  expect(result.dropped).toEqual([]);
});

test("marks an open test whose commit was pushed anyway", () => {
  const runs = [run("a", { left: "unproved" }, { head: "pushed" }), run("b", { left: "unproved" }, { head: "local" })];
  const result = report(runs, (_repository, head) => head === "pushed");
  expect(result.open.map((test) => [test.branch, test.pushed])).toEqual([["a", true], ["b", false]]);
});

test("sums up the time runs took and how they ended", () => {
  const result = report(
    [
      run("a", { one: "proved" }, { ms: 1000 }),
      run("a", { one: "proved" }, { ms: 9000 }),
      run("a", { one: "proved" }, { ms: 2000 }),
      run("a", {}, { ms: 60_000, exit: 143 }),
      run("a", {}, { ms: 3000, exit: 2 }),
      run("a", {}, { ms: 50 }),
    ],
    never,
  );
  expect(result.time).toEqual({ runs: 5, medianMs: 3000, maxMs: 60_000, totalMs: 75_000, blocked: 0, stopped: 1, unclear: 1 });
});
