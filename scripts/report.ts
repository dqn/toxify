import { spawnSync } from "node:child_process";
import fs from "node:fs";
import type { LogRecord } from "../src/log.ts";

type Followed = { repository: string; branch: string | null; file: string; name: string; reason?: string };
type Summary = {
  judged: number;
  /** Passed without the change once, and fails without it now. */
  fixed: Followed[];
  /** Passed without the change once, and is no longer added. */
  dropped: Followed[];
  ignored: Followed[];
  /** Passed without the change in the last run that judged it. */
  open: (Followed & { pushed: boolean })[];
  time: { runs: number; medianMs: number; maxMs: number; totalMs: number; blocked: number; stopped: number; unclear: number };
};

const key = (...parts: unknown[]) => JSON.stringify(parts);

export function report(records: LogRecord[], isPushed: (repository: string, head: string) => boolean): Summary {
  const ordered = records.toSorted((a, b) => a.at.localeCompare(b.at));
  const lastFinished = new Map<string, LogRecord>();
  const histories = new Map<string, { record: LogRecord; test: LogRecord["tests"][number] }[]>();
  for (const record of ordered) {
    const { repository, branch, directory } = record;
    if (record.tests.length > 0 || record.exit === 0) lastFinished.set(key(repository, branch, directory), record);
    for (const test of record.tests) {
      const id = key(repository, branch, test.file, test.name);
      histories.set(id, [...(histories.get(id) ?? []), { record, test }]);
    }
  }

  const summary: Omit<Summary, "time"> = { judged: histories.size, fixed: [], dropped: [], ignored: [], open: [] };
  for (const history of histories.values()) {
    const { record, test } = history.at(-1)!;
    const { repository, branch, directory, head } = record;
    const followed = { repository, branch, file: test.file, name: test.name };
    if (test.verdict === "ignored") summary.ignored.push({ ...followed, reason: test.reason ?? "" });
    else if (!history.some((run) => run.test.verdict === "unproved")) continue;
    else if (test.verdict === "proved" || test.verdict === "type-only") summary.fixed.push(followed);
    else if (lastFinished.get(key(repository, branch, directory)) !== record) summary.dropped.push(followed);
    else summary.open.push({ ...followed, pushed: isPushed(repository, head) });
  }

  const runs = ordered.filter((record) => record.tests.length > 0 || record.exit !== 0);
  const times = runs.map((record) => record.ms).sort((a, b) => a - b);
  return {
    ...summary,
    time: {
      runs: runs.length,
      medianMs: times[Math.floor(times.length / 2)] ?? 0,
      maxMs: times.at(-1) ?? 0,
      totalMs: times.reduce((sum, ms) => sum + ms, 0),
      blocked: runs.filter((record) => record.exit === 1).length,
      stopped: runs.filter((record) => record.exit > 128).length,
      unclear: runs.filter((record) => record.exit === 2).length,
    },
  };
}

function isPushed(repository: string, head: string): boolean {
  const { stdout } = spawnSync("git", ["--git-dir", repository, "branch", "-r", "--contains", head], { encoding: "utf8" });
  return Boolean(stdout?.trim());
}

function describe({ judged, fixed, dropped, ignored, open, time }: Summary): string {
  const seconds = (ms: number) => `${(ms / 1000).toFixed(1)}s`;
  const list = (title: string, tests: Followed[], note = (_: number) => "") => [
    `${title}: ${tests.length}`,
    ...tests.map((test, i) => `  ${test.branch ?? "(no branch)"}  ${test.file}  ${test.name}${note(i)}`),
  ];
  return [
    `${judged} added test(s) judged`,
    "",
    ...list("Allowed with prove-red-ignore", ignored, (i) => `\n    ${ignored[i]!.reason}`),
    ...list("Passed without the change, then changed to fail without it", fixed),
    ...list("Passed without the change, then removed or renamed", dropped),
    ...list("Still pass without the change", open, (i) => (open[i]!.pushed ? "  (pushed anyway)" : "")),
    "",
    `${time.runs} run(s) that judged a test: median ${seconds(time.medianMs)}, longest ${seconds(time.maxMs)}, total ${seconds(time.totalMs)}`,
    `  ${time.blocked} found a test that passes without the change, ${time.unclear} could not tell, ${time.stopped} were stopped`,
  ].join("\n");
}

if (process.argv[1] && fs.realpathSync(process.argv[1]) === import.meta.filename) {
  const file = process.argv[2];
  if (!file) {
    console.error("usage: node scripts/report.ts <log>");
    process.exit(2);
  }
  const lines = fs.readFileSync(file, "utf8").split("\n").filter(Boolean);
  console.log(describe(report(lines.map((line) => JSON.parse(line)), isPushed)));
}
