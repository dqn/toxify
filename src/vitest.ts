import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { Runner } from "./child.ts";
import { ExitError } from "./errors.ts";

export type TestResult = { file: string; line: number; name: string; status: string; message: string };
export type Report = {
  tests: TestResult[];
  /** Why each test file that ran no test did not load. */
  loadErrors: Map<string, string>;
  /** The test files in which anything failed. */
  failed: Set<string>;
  /** How long each test file took, in milliseconds. */
  took: Map<string, number>;
};

/** A test that failed, or a test file that did not load, which has no line and no name. */
export type Failure = { file: string; line: number; name: string; message: string };

type JsonReport = {
  testResults: {
    name: string;
    status: string;
    message?: string;
    startTime: number;
    endTime: number;
    assertionResults: {
      fullName: string;
      ancestorTitles?: string[];
      status: string;
      failureMessages?: string[] | null;
      location?: { line: number } | null;
    }[];
  }[];
};

export function findUp(from: string, relative: string): string | undefined {
  for (let dir = from; ; dir = path.dirname(dir)) {
    const found = path.join(dir, relative);
    if (fs.existsSync(found)) return found;
    if (dir === path.dirname(dir)) return undefined;
  }
}

/** `karaburi` checks the types itself, and only where that matters. */
export const NO_TYPE_CHECK = "--typecheck.enabled=false";

type Run = { root: string; cwd: string; files: string[]; args: string[] };

/**
 * Run test files, given and reported relative to `root`, with the Vitest nearest `cwd`. Undefined
 * when it runs out of the time it is given.
 */
export async function runVitest(runner: Runner, run: Run): Promise<Report>;
export async function runVitest(runner: Runner, run: Run & { timeoutMs?: number }): Promise<Report | undefined>;
export async function runVitest(
  runner: Runner,
  { root, cwd, files, args, timeoutMs }: Run & { timeoutMs?: number },
): Promise<Report | undefined> {
  const bin = findUp(cwd, "node_modules/.bin/vitest");
  if (!bin) throw new ExitError(`no node_modules/.bin/vitest in ${cwd} or above it`);
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "karaburi-report-"));
  try {
    const out = path.join(dir, "report.json");
    // Each test counts, also after a failure where the config would stop.
    const defaults = ["--bail=0", NO_TYPE_CHECK].filter((flag) => !args.some((arg) => arg.startsWith(/^--\w+/.exec(flag)![0])));
    const { output, timedOut } = await runner.run(
      bin,
      [
        "run",
        ...files.map((name) => path.join(root, name)),
        "--reporter=json",
        `--outputFile=${out}`,
        "--includeTaskLocation",
        ...defaults,
        ...args,
      ],
      cwd,
      timeoutMs ? { timeoutMs } : {},
    );
    if (timedOut) return undefined;
    if (!fs.existsSync(out)) {
      throw new ExitError(`Vitest wrote no report:\n${output.trim().split("\n").slice(-20).join("\n")}`);
    }
    return parseReport(JSON.parse(fs.readFileSync(out, "utf8")) as JsonReport, root, new Set(files));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/** A command that runs Vitest, made to write its report to a file as well, or undefined for another. */
export function reportingTo(out: string, command: string[]): string[] | undefined {
  const runsVitest = command.slice(0, 4).some((word) => /^vitest(\.mjs)?$/.test(path.basename(word)));
  if (!runsVitest || command.some((word) => word.startsWith("--outputFile"))) return undefined;
  const shown = command.some((word) => word.startsWith("--reporter")) ? [] : ["--reporter=default"];
  return [...command, ...shown, "--reporter=json", `--outputFile.json=${out}`, "--includeTaskLocation"];
}

/** What failed in the run that wrote the report, and how many tests ran. */
export function readRun(out: string, root: string): { failed: Failure[]; ran: number } | undefined {
  if (!fs.existsSync(out)) return undefined;
  const { tests, loadErrors } = parseReport(JSON.parse(fs.readFileSync(out, "utf8")) as JsonReport, root);
  const failed = inOrder([
    ...[...loadErrors].map(([file, message]) => ({ file, line: 0, name: "", message })),
    ...tests.filter(({ status }) => status === "failed").map(({ file, line, name, message }) => ({ file, line, name, message })),
  ]);
  return { failed, ran: tests.filter(({ status }) => status === "passed" || status === "failed").length };
}

/** Test files end in any order. */
export const inOrder = (failures: Failure[]): Failure[] =>
  failures.toSorted((a, b) => (a.file === b.file ? a.line - b.line : a.file < b.file ? -1 : 1));

/** Vitest reports its type check of a test file as a suite that is named after the file. */
const isTypeCheck = ({ name, assertionResults }: JsonReport["testResults"][number]) =>
  assertionResults.length > 0 &&
  assertionResults.every(({ ancestorTitles: [title] = [] }) => title && name.split(path.sep).join("/").endsWith(`/${title}`));

function parseReport(report: JsonReport, root: string, files?: Set<string>): Report {
  const tests: TestResult[] = [];
  const loadErrors = new Map<string, string>();
  const failed = new Set<string>();
  const took = new Map<string, number>();
  const firstLine = (text: string | null | undefined) =>
    ((text ?? "").trim().split("\n")[0] ?? "").replaceAll(root + path.sep, "");
  const run = new Set(report.testResults.filter((result) => !isTypeCheck(result)).map(({ name }) => name));
  for (const result of report.testResults) {
    if (isTypeCheck(result) && run.has(result.name)) continue;
    const file = path.relative(root, result.name).split(path.sep).join("/");
    if (files && !files.has(file)) continue;
    took.set(file, result.endTime - result.startTime);
    if (result.status === "failed") failed.add(file);
    if (result.assertionResults.length === 0 && result.status === "failed") {
      loadErrors.set(file, firstLine(result.message));
    }
    for (const test of result.assertionResults) {
      tests.push({
        file,
        line: test.location?.line ?? 0,
        name: test.fullName,
        status: test.status,
        message: firstLine(test.failureMessages?.[0]),
      });
    }
  }
  return { tests, loadErrors, failed, took };
}
