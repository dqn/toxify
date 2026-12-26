import type { Report, TestResult } from "./vitest.ts";

/**
 * - `proved`: fails without the change
 * - `unproved`: passes without the change
 * - `type-only`: passes without the change, but has a type error then
 * - `ignored`: one of the last two, with a comment that says why
 * - `inconclusive`: did not run without the change
 * - `broken`: does not pass with the change either
 * - `skipped`: does not run with the change
 */
export type Verdict = "proved" | "unproved" | "type-only" | "ignored" | "inconclusive" | "broken" | "skipped";
export type Judged = { file: string; line: number; name: string; verdict: Verdict; reason: string };

const key = (test: TestResult) => JSON.stringify([test.file, test.line, test.name]);

/** Judge the tests declared on added lines. One that several Vitest projects run is judged once. */
export function judge(addedLines: Map<string, Set<number>>, withChange: Report, without: Report): Judged[] {
  const before = Map.groupBy(without.tests, key);
  const added = withChange.tests.filter((test) => addedLines.get(test.file)?.has(test.line));
  return [...Map.groupBy(added, key)].map(([id, runs]) => {
    const { file, line, name } = runs[0]!;
    const verdict = (verdict: Verdict, reason: string): Judged => ({ file, line, name, verdict, reason });

    const failedWith = runs.find((run) => run.status === "failed");
    if (failedWith) return verdict("broken", failedWith.message);
    if (!runs.some((run) => run.status === "passed")) return verdict("skipped", "");

    const runsBefore = before.get(id) ?? [];
    const failed = runsBefore.find((run) => run.status === "failed");
    if (failed) return verdict("proved", failed.message);
    if (runsBefore.some((run) => run.status === "passed")) return verdict("unproved", "");
    return verdict("inconclusive", without.loadErrors.get(file) ?? "the test did not run");
  });
}
