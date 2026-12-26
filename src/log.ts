import fs from "node:fs";
import path from "node:path";
import type { Judged, Verdict } from "./verdict.ts";

/** One run, as a line of the file `--log` names. */
export type LogRecord = {
  /** When the run started. */
  at: string;
  /** The Git directory, which linked worktrees share. */
  repository: string;
  branch: string | null;
  /** Where it ran, relative to the root of the checkout. */
  directory: string;
  head: string;
  exit: number;
  ms: number;
  tests: { file: string; name: string; verdict: Verdict; reason?: string }[];
};

/** Leaves out why a test fails, since the message can hold any value the test uses. */
export function loggedTests(judged: Judged[]): LogRecord["tests"] {
  return judged.map(({ file, name, verdict, reason }) => ({
    file,
    name,
    verdict,
    ...(verdict === "ignored" ? { reason } : {}),
  }));
}

export function appendLog(file: string, record: LogRecord): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.appendFileSync(file, `${JSON.stringify(record)}\n`);
}
