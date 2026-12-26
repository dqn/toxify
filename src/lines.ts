import fs from "node:fs";
import path from "node:path";
import { parseArgs } from "node:util";
import { addedLines, readChange } from "./change.ts";
import { Runner } from "./child.ts";
import { Copy } from "./copy.ts";
import { ExitError } from "./errors.ts";
import { isE2e } from "./files.ts";
import { forgetHookRepository, Git } from "./git.ts";
import { emptyLines, parses } from "./syntax.ts";
import { typeErrors } from "./typecheck.ts";
import { variants } from "./variants.ts";
import { findUp } from "./vitest.ts";

const HELP = `usage: karaburi lines [options] [<commit> | <base>..<head>] [-- <command>]

Removes each line a change adds to a source file, one at a time, runs the command each time, and
lists the lines it still passes without. In JavaScript and TypeScript it then changes each condition
and argument on the lines the command needs, and lists the changes it still passes with. Without a
command, it runs the tests the change adds or edits with Vitest. Without a commit or a range, the
change is what HEAD adds since its merge base with the default branch. It works on a temporary copy
of the commit, for the files in the current directory. The command must read those files, not a
build of them.

options:
  --source <pathspec>  also try the changed files it matches, such as .github (repeatable)
  --keep <pathspec>    do not try the changed files it matches (repeatable)
  --whole-lines        only remove lines
  --timeout <seconds>  stop a run after this long, and count it as one that fails
                       (default: twice the time the command takes, plus 10)
  --json               print the result as JSON
  -h, --help           print this help

exit status:
  0  the command fails without each line and with each change
  1  it passes without a line or with a change
  2  cannot tell: wrong usage, or a command that fails with every line in place`;

/**
 * What happens without the line, or with the change:
 * - `killed`: the command fails
 * - `types`: only the type check fails
 * - `timeout`: the command does not finish
 * - `survived`: the command passes
 * - `skipped`: not tried, for a comment or a line the file does not parse without
 */
type Verdict = "killed" | "types" | "timeout" | "survived" | "skipped";
type Line = { file: string; line: number; text: string; change?: { from: string; to: string }; verdict: Verdict };
type Trial = { line: Line; mutated: string; variants: Trial[] };

const log = (message: string) => process.stderr.write(`karaburi: ${message}\n`);

export async function judgeLines(argv: string[]): Promise<number> {
  const separator = argv.indexOf("--");
  const own = separator === -1 ? argv : argv.slice(0, separator);
  const given = separator === -1 ? [] : argv.slice(separator + 1);
  const { values, positionals } = parseArgs({
    args: own,
    allowPositionals: true,
    options: {
      source: { type: "string", multiple: true, default: [] },
      keep: { type: "string", multiple: true, default: [] },
      "whole-lines": { type: "boolean", default: false },
      timeout: { type: "string" },
      json: { type: "boolean", default: false },
      help: { type: "boolean", short: "h", default: false },
    },
  });
  if (values.help) {
    process.stdout.write(`${HELP}\n`);
    return 0;
  }
  if (positionals.length > 1) throw new ExitError(`expected one commit or range, got ${positionals.join(" ")}`);
  if (separator !== -1 && given.length === 0) throw new ExitError("expected a command after --");
  const timeout = values.timeout === undefined ? undefined : Number(values.timeout) * 1000;
  if (timeout !== undefined && !(timeout > 0)) throw new ExitError(`--timeout takes seconds, got ${values.timeout}`);

  forgetHookRepository();
  const cwd = fs.realpathSync(process.cwd());
  const git = Git.containing(cwd);
  const change = readChange(git, positionals[0], values);
  const inCwd = (name: string) => !path.relative(cwd, path.join(git.root, name)).startsWith("..");
  const outside = change.reverted.filter((name) => !inCwd(name));
  if (outside.length > 0) log(`not tried, outside the current directory: ${outside.join(", ")}`);

  const runner = new Runner();
  const copy = new Copy(git, change.head);
  try {
    const trials: Trial[] = [];
    for (const file of change.reverted.filter(inCwd)) {
      const added = addedLines(git, change.base, change.head, file);
      if (added.size === 0) continue;
      const text = copy.read(file);
      if (!text.includes("\0")) trials.push(...trialsIn(file, text, added, !values["whole-lines"]));
    }
    if (trials.some((trial) => trial.line.verdict !== "skipped" || trial.variants.length > 0)) {
      const tests = [...change.addedLines.keys()].filter((name) => inCwd(name) && !isE2e(name));
      if (given.length === 0 && tests.length === 0) {
        throw new ExitError(`${change.label} changes no test here; name a command that tests it after --`);
      }
      const command = given.length > 0 ? given : ["vitest", "run", "--bail=1", ...tests.map((name) => path.join(copy.dir, name))];
      await tryAll(copy, path.join(copy.dir, path.relative(git.root, cwd)), { runner, command, timeout, trials });
    }
    const lines = trials.flatMap((trial) => [
      trial.line,
      ...trial.variants.map((variant) => variant.line).filter((line) => line.verdict !== "skipped"),
    ]);
    process.stdout.write(values.json ? `${JSON.stringify({ change: change.label, lines }, null, 2)}\n` : describe(change.label, lines));
    return lines.some((line) => line.verdict === "survived") ? 1 : 0;
  } finally {
    copy.remove();
  }
}

/** The added lines that are not blank. The verdict of each that is not skipped is still to come. */
function trialsIn(file: string, text: string, added: Set<number>, withVariants: boolean): Trial[] {
  const all = text.split("\n");
  const empty = emptyLines(file, all);
  const checked = parses(file, text);
  const code = new Set([...added].filter((line) => !empty.has(line - 1)));
  const byLine = Map.groupBy(withVariants ? variants(file, text, code) : [], (variant) => variant.line);
  return [...added]
    .filter((line) => all[line - 1]?.trim())
    .map((line) => {
      const mutated = without(text, line);
      const verdict = code.has(line) && !(checked && !parses(file, mutated)) ? "killed" : "skipped";
      const entry = { file, line, text: all[line - 1]!.trim() };
      return {
        line: { ...entry, verdict },
        mutated,
        variants: (byLine.get(line) ?? []).map(({ from, to, text }) => ({
          line: { ...entry, change: { from, to }, verdict: "killed" },
          mutated: text,
          variants: [],
        })),
      };
    });
}

/** The text with a line left empty, so that the others keep their numbers. */
function without(text: string, line: number): string {
  const lines = text.split("\n");
  lines[line - 1] = lines[line - 1]!.endsWith("\r") ? "\r" : "";
  return lines.join("\n");
}

async function tryAll(
  copy: Copy,
  cwd: string,
  { runner, command, timeout, trials }: { runner: Runner; command: string[]; timeout: number | undefined; trials: Trial[] },
): Promise<void> {
  const [name, ...args] = command as [string, ...string[]];
  const bin = findUp(cwd, "node_modules/.bin");
  const env: Record<string, string> = bin ? { PATH: `${bin}${path.delimiter}${process.env.PATH}` } : {};
  const run = (timeoutMs?: number) => runner.run(name, args, cwd, { env, ...(timeoutMs ? { timeoutMs } : {}) });

  const started = Date.now();
  const before = await run();
  const took = Date.now() - started;
  if (before.status !== 0) {
    const end = before.output.trim().split("\n").slice(-20).join("\n");
    throw new ExitError(`the command fails with every line in place:\n${end}`);
  }
  const whole = trials.filter((trial) => trial.line.verdict !== "skipped").length;
  const changed = trials.reduce((sum, trial) => sum + trial.variants.length, 0);
  const what = `${whole} line(s)${changed > 0 ? ` and up to ${changed} change(s)` : ""}`;
  log(`trying ${what}, about ${Math.ceil((took * (whole + changed)) / 1000)}s`);

  const known = new Map<string, Set<string>>();
  const typesIn = async (file: string) => (await typeErrors(runner, copy.dir, [file])).map((error) => JSON.stringify(error));
  const judge = async ({ line: { file }, mutated }: Trial): Promise<Verdict> => {
    const text = copy.read(file);
    copy.write(file, mutated);
    try {
      const { status, timedOut } = await run(timeout ?? took * 2 + 10_000);
      if (timedOut) return "timeout";
      if (status !== 0) return "killed";
      if (!/\.[cm]?tsx?$/.test(file)) return "survived";
      const errors = await typesIn(file);
      if (errors.length > 0 && !known.has(file)) {
        copy.write(file, text);
        known.set(file, new Set(await typesIn(file)));
      }
      return errors.some((error) => !known.get(file)?.has(error)) ? "types" : "survived";
    } finally {
      copy.write(file, text);
    }
  };

  for (const trial of trials) {
    if (trial.line.verdict !== "skipped") trial.line.verdict = await judge(trial);
    // A line reported as a whole needs a test before its parts are worth trying.
    const needed = trial.line.verdict !== "survived";
    for (const variant of trial.variants) variant.line.verdict = needed ? await judge(variant) : "skipped";
  }
}

function describe(label: string, lines: Line[]): string {
  const tried = lines.filter((line) => line.verdict !== "skipped");
  if (tried.length === 0) return `${label} adds no line to try here\n`;
  const survived = tried.filter((line) => line.verdict === "survived");
  const listed = [...Map.groupBy(survived, (line) => `${line.file}:${line.line} ${line.text}`)].flatMap(([line, found]) => [
    ` ✗ ${line}`,
    ...found.flatMap(({ change }) => (change ? [`     with \`${short(change.from)}\` replaced by \`${short(change.to)}\``] : [])),
  ]);
  const sum = (of: Line[], what: string, noticed: string, not: string) => {
    if (of.length === 0) return [];
    const count = (verdict: Verdict) => of.filter((line) => line.verdict === verdict).length;
    const rest = [
      [count("types"), "only by the type check"],
      [count("timeout"), "by a run that did not finish"],
    ].filter(([n]) => n).map(([n, how]) => `, ${n} ${how}`);
    return [`${of.length} ${what}: ${of.length - count("survived")} ${noticed}${rest.join("")}, ${count("survived")} ${not}`];
  };
  return [
    ...listed,
    ...(listed.length > 0 ? [""] : []),
    ...sum(tried.filter((line) => !line.change), "added line(s) tried", "needed", "not needed for the command to pass"),
    ...sum(tried.filter((line) => line.change), "change(s) to conditions and arguments", "noticed", "not noticed"),
    "",
  ].join("\n");
}

function short(code: string): string {
  const line = code.replace(/\s+/g, " ");
  return line.length > 80 ? `${line.slice(0, 79)}…` : line;
}
