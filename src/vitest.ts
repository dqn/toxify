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
};

type JsonReport = {
  testResults: {
    name: string;
    status: string;
    message?: string;
    assertionResults: {
      fullName: string;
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

/** Run test files, given and reported relative to `root`, with the Vitest nearest `cwd`. */
export async function runVitest(
  runner: Runner,
  { root, cwd, files, args }: { root: string; cwd: string; files: string[]; args: string[] },
): Promise<Report> {
  const bin = findUp(cwd, "node_modules/.bin/vitest");
  if (!bin) throw new ExitError(`no node_modules/.bin/vitest in ${cwd} or above it`);
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "prove-red-report-"));
  try {
    const out = path.join(dir, "report.json");
    const { output } = await runner.run(
      bin,
      [
        "run",
        ...files.map((name) => path.join(root, name)),
        "--reporter=json",
        `--outputFile=${out}`,
        "--includeTaskLocation",
        ...args,
      ],
      cwd,
    );
    if (!fs.existsSync(out)) {
      throw new ExitError(`Vitest wrote no report:\n${output.trim().split("\n").slice(-20).join("\n")}`);
    }
    return parseReport(JSON.parse(fs.readFileSync(out, "utf8")) as JsonReport, root, new Set(files));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

function parseReport(report: JsonReport, root: string, files: Set<string>): Report {
  const tests: TestResult[] = [];
  const loadErrors = new Map<string, string>();
  const firstLine = (text: string | null | undefined) =>
    ((text ?? "").trim().split("\n")[0] ?? "").replaceAll(root + path.sep, "");
  for (const result of report.testResults) {
    const file = path.relative(root, result.name).split(path.sep).join("/");
    if (!files.has(file)) continue;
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
  return { tests, loadErrors };
}
