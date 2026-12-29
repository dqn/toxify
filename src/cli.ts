#!/usr/bin/env node
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { parseArgs } from "node:util";
import { type Change, committed, readChange, uncommitted } from "./change.ts";
import { Interrupted, Runner } from "./child.ts";
import { Copy } from "./copy.ts";
import { ExitError, log } from "./errors.ts";
import { isE2e } from "./files.ts";
import { forgetHookRepository, Git } from "./git.ts";
import { ignoreReason } from "./ignore.ts";
import { appendLog, loggedTests, type LogRecord } from "./log.ts";
import { type TypeError, typeErrors } from "./typecheck.ts";
import { type Judged, judge, type Verdict } from "./verdict.ts";
import { type Report, runVitest } from "./vitest.ts";

const HELP = `usage: karaburi [options] [<commit> | <base>..<head>] [-- <vitest args>]
       karaburi lines [options] [<commit> | <base>..<head>] [-- <command>]   (see karaburi lines --help)

Runs the tests a change adds twice, with the change and with its source files reverted, and lists
the ones that pass both times. Without a commit or a range, the change is what HEAD adds since its
merge base with the default branch. Run it in the package that has the tests. It works on a
temporary copy of the commit, so it neither edits the checkout nor sees uncommitted changes.

A test that is meant to pass without the change can say why in a comment above it:
  // karaburi-ignore: <reason>

options:
  --source <pathspec>  also revert the changed files it matches (repeatable)
  --keep <pathspec>    do not revert the changed files it matches (repeatable)
  --e2e                also run the added tests in e2e directories, which may act on real services
  --json               print the result as JSON
  --log <file>         append the verdicts and the time the run took to this file, as a line of JSON
  -h, --help           print this help

exit status:
  0  no added test passes without the change, other than the ignored ones
  1  an added test passes without the change
  2  cannot tell: wrong usage, or an added test that fails with the change`;

const TYPE_ASSERTION = /\b(expectTypeOf|assertType)\b|@ts-expect-error/;
const MARKS: Record<Verdict, string> = {
  proved: "✓",
  unproved: "✗",
  "type-only": "~",
  ignored: "=",
  inconclusive: "?",
  broken: "!",
  skipped: "-",
};
const EXPLANATIONS: Record<Verdict, string> = {
  proved: "",
  unproved: "passes without the change",
  "type-only": "passes without the change, with a type error",
  ignored: "ignored",
  inconclusive: "did not run without the change",
  broken: "fails with the change too",
  skipped: "is skipped",
};

const started = Date.now();
let help = HELP;
let logged: { file: string; record: Omit<LogRecord, "exit" | "ms"> } | undefined;

async function main(): Promise<number> {
  if (process.argv[2] === "lines") {
    const lines = await import("./lines.ts");
    help = lines.HELP;
    return lines.judgeLines(process.argv.slice(3));
  }
  const { values, positionals, tokens } = parseArgs({
    allowPositionals: true,
    tokens: true,
    options: {
      source: { type: "string", multiple: true, default: [] },
      keep: { type: "string", multiple: true, default: [] },
      e2e: { type: "boolean", default: false },
      json: { type: "boolean", default: false },
      log: { type: "string" },
      help: { type: "boolean", short: "h", default: false },
    },
  });
  if (values.help) {
    process.stdout.write(`${HELP}\n`);
    return 0;
  }
  const terminator = tokens.find((token) => token.kind === "option-terminator");
  const passed = terminator ? process.argv.slice(2).slice(terminator.index + 1) : [];
  const specs = positionals.slice(0, positionals.length - passed.length);
  if (specs.length > 1) throw new ExitError(`expected one commit or range, got ${specs.join(" ")}`);

  forgetHookRepository();
  const cwd = fs.realpathSync(process.cwd());
  const git = Git.containing(cwd);
  const change = readChange(git, committed(git, specs[0]), values);
  if (values.log) {
    const record = {
      at: new Date(started).toISOString(),
      repository: git.run(["rev-parse", "--path-format=absolute", "--git-common-dir"]).trim(),
      branch: git.try(["symbolic-ref", "--short", "-q", "HEAD"])?.trim() ?? null,
      directory: path.relative(git.root, cwd),
      head: change.head,
      tests: [],
    };
    logged = { file: path.resolve(values.log), record };
  }
  const finish = (message: string, tests: Judged[] = []) => {
    const { label, reverted, kept } = change;
    if (logged) logged.record.tests = loggedTests(tests);
    process.stdout.write(values.json ? `${JSON.stringify({ change: label, reverted, kept, tests }, null, 2)}\n` : `${message}\n`);
  };

  const inCwd = (name: string) => !path.relative(cwd, path.join(git.root, name)).startsWith("..");
  const withAdditions = [...change.addedLines].filter(([, lines]) => lines.size > 0).map(([name]) => name);
  const here = withAdditions.filter(inCwd);
  const files = here.filter((name) => values.e2e || !isE2e(name));
  const e2e = here.filter((name) => !files.includes(name));
  const outside = withAdditions.filter((name) => !inCwd(name));
  if (outside.length > 0) log(`not run, outside the current directory: ${outside.join(", ")}`);
  if (e2e.length > 0) log(`not run without --e2e: ${e2e.join(", ")}`);
  if (change.reverted.length === 0) {
    if (change.helpers.length > 0) log(`taken for test helpers: ${change.helpers.join(", ")}; --source <pathspec> reverts them`);
    finish(`${change.label} changes no source file, so there is nothing to revert`);
    return 0;
  }
  if (files.length === 0) {
    finish(`${change.label} has no added test here`);
    return 0;
  }
  const dirty = uncommitted(git, [...change.reverted, ...files]);
  if (dirty.length > 0) log(`uncommitted changes are left out: ${dirty.join(", ")}`);

  const runner = new Runner();
  const copy = await Copy.create(git, change.head);
  try {
    const directory = path.join(copy.dir, path.relative(git.root, cwd));
    const judged = await judgeIn(copy, directory, { runner, change, files, args: passed });
    if (judged.length === 0) {
      finish(`${change.label} has no added test here`);
      return 0;
    }
    finish(describe(judged), judged);
    if (judged.some((test) => test.verdict === "unproved")) {
      log("if a test is meant to pass without the change, say why above it: // karaburi-ignore: <reason>");
      return 1;
    }
    return judged.some((test) => test.verdict === "broken") ? 2 : 0;
  } finally {
    await copy.remove();
  }
}

async function judgeIn(
  copy: Copy,
  cwd: string,
  { runner, change, files, args }: { runner: Runner; change: Change; files: string[]; args: string[] },
): Promise<Judged[]> {
  const vitest = () => runVitest(runner, { root: copy.dir, cwd, files, args });

  log(`running ${files.length} test file(s) with ${change.label}`);
  const withChange = await vitest();
  if (withChange.loadErrors.size > 0) {
    const lines = [...withChange.loadErrors].map(([file, message]) => `${file} does not load with the change: ${message}`);
    throw new ExitError(lines.join("\n"));
  }
  if (!withChange.tests.some((test) => change.addedLines.get(test.file)?.has(test.line))) return [];

  log(`running them without the change to ${change.reverted.join(", ")}`);
  if (change.kept.length > 0) log(`left as they are: ${change.kept.join(", ")}`);
  copy.setFiles(change.base, change.reverted);
  const judged = judge(change.addedLines, withChange, await vitest());

  const passing = [...new Set(judged.filter((test) => test.verdict === "unproved").map((test) => test.file))];
  const typesWithout = await typeErrors(runner, copy.dir, passing);
  if (typesWithout.length > 0) {
    copy.setFiles(change.head, change.reverted);
    const already = new Set((await typeErrors(runner, copy.dir, passing)).map((error) => JSON.stringify(error)));
    judgeTypes(copy, judged, withChange, typesWithout.filter((error) => !already.has(JSON.stringify(error))));
  }
  applyComments(copy, judged);
  return judged;
}

/**
 * Judge the tests that have a type error only without the change. The error is proof when the test
 * makes a type assertion. Otherwise it can be the point of the test or a side effect of its calls.
 */
function judgeTypes(copy: Copy, judged: Judged[], report: Report, errors: TypeError[]): void {
  for (const test of judged) {
    if (test.verdict !== "unproved") continue;
    const starts = report.tests.filter((other) => other.file === test.file).map((other) => other.line);
    const end = Math.min(...starts.filter((line) => line > test.line), Number.POSITIVE_INFINITY);
    const error = errors.find((error) => error.file === test.file && error.line >= test.line && error.line < end);
    if (!error) continue;
    const lines = copy.read(test.file).split("\n");
    const asserts = TYPE_ASSERTION.test(lines.slice(test.line - 1, end - 1).join("\n"));
    test.verdict = asserts ? "proved" : "type-only";
    test.reason = error.message;
  }
}

function applyComments(copy: Copy, judged: Judged[]): void {
  for (const test of judged) {
    if (test.verdict !== "unproved" && test.verdict !== "type-only") continue;
    const reason = ignoreReason(copy.read(test.file), test.line);
    if (reason) {
      test.verdict = "ignored";
      test.reason = reason;
    } else if (reason === "") {
      test.reason = "karaburi-ignore needs a reason";
    }
  }
}

function describe(judged: Judged[]): string {
  const cause = ({ file, reason }: Judged) => JSON.stringify([file, reason]);
  const notJudged = Map.groupBy(judged.filter((test) => test.verdict === "inconclusive"), cause);
  const lines = judged.flatMap((test) => {
    const alike = test.verdict === "inconclusive" ? notJudged.get(cause(test))! : [test];
    if (alike[0] !== test) return [];
    const what = alike.length > 1 ? `${test.file} ${alike.length} test(s)` : `${test.file}:${test.line} ${test.name}`;
    const detail = [EXPLANATIONS[test.verdict], test.reason].filter(Boolean).join(": ");
    return [` ${MARKS[test.verdict]} ${what}${detail && `\n     ${detail}`}`];
  });
  const count = (verdict: Verdict) => judged.filter((test) => test.verdict === verdict).length;
  const rest = (["type-only", "ignored", "inconclusive", "broken", "skipped"] as const)
    .filter((verdict) => count(verdict) > 0)
    .map((verdict) => `, ${count(verdict)} ${verdict === "inconclusive" ? "not judged" : verdict}`);
  lines.push("", `${judged.length} added: ${count("proved")} fail without the change, ${count("unproved")} pass${rest.join("")}`);
  if (count("inconclusive") > 0) lines.push("Not judged says nothing about a test; karaburi lines tells what it notices.");
  return lines.join("\n");
}

try {
  process.exitCode = await main();
} catch (error) {
  if (error instanceof Interrupted) {
    log(error.message);
    process.exitCode = 128 + os.constants.signals[error.signal];
  } else if (error instanceof ExitError) {
    log(error.message);
    process.exitCode = error.status;
  } else if (error instanceof Error && "code" in error && String(error.code).startsWith("ERR_PARSE_ARGS")) {
    log(`${error.message}\n\n${help}`);
    process.exitCode = 2;
  } else {
    throw error;
  }
}

if (logged) {
  try {
    appendLog(logged.file, { ...logged.record, exit: Number(process.exitCode ?? 0), ms: Date.now() - started });
  } catch (error) {
    log(`could not write the log: ${error instanceof Error ? error.message : error}`);
  }
}
