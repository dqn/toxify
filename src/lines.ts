import fs from "node:fs";
import path from "node:path";
import { parseArgs } from "node:util";
import { type Batch, batchOf, split } from "./batch.ts";
import { buildError } from "./build.ts";
import { addedLines, committed, inCheckout, type Range, readChange, uncommitted } from "./change.ts";
import { Runner } from "./child.ts";
import { Copy } from "./copy.ts";
import { ExitError } from "./errors.ts";
import { isE2e } from "./files.ts";
import { forgetHookRepository, Git } from "./git.ts";
import { type Replacement, readReplacements, replaced } from "./replace.ts";
import { emptyLines, parses } from "./syntax.ts";
import { typeErrors } from "./typecheck.ts";
import { linesAround, variants } from "./variants.ts";
import { findUp } from "./vitest.ts";

export const HELP = `usage: karaburi lines [options] [<commit> | <base>..<head>] [-- <command>]
       karaburi lines [options] <file>:<lines>... -- <command>

Removes each line a change adds to a source file, one at a time, runs the command each time, and
lists the lines it still passes without. In JavaScript and TypeScript it then changes each condition,
argument, method call, array element, and regex on the lines the command needs, and lists the
changes it still passes with. Without a command, it runs the tests the change adds or edits with
Vitest.

Without a commit or a range, the change is what the files in the checkout, committed or not, add
since the merge base with the default branch. With <file>:<lines>, such as src/a.ts:3,10-20, it
tries those lines of the file in the checkout, changed or not.

It works on a temporary copy, and tries the changed files in the current directory. The command runs
in the copy, also where it names the checkout by its full path, and must read those files, not a
build of them. It first prints the Git tree of the files in the copy to stderr, which tells what the
result is for.

options:
  --since <commit>     take the merge base with this commit, not with the default branch
  --source <pathspec>  also try the changed files it matches, such as .github (repeatable)
  --keep <pathspec>    do not try the changed files it matches (repeatable)
  --skip <file>:<lines>
                       do not try these lines (repeatable)
  --around             in JavaScript and TypeScript, also try the other lines of each function of at
                       most 60 lines that the change adds to
  --whole-lines        only remove lines
  --sub <regex>        only try the lines without each match of this (repeatable)
  --sub-literal <text> the same, for plain text
  --to <text>          put this in place of the matches of the --sub before it; after a --sub,
                       $1 and $<name> stand for its groups
  --timeout <seconds>  stop a run after this long, and count it as one that fails
                       (default: twice the time the command takes, plus 10)
  --budget <seconds>   stop before the runs when they would take longer, and name the batches
                       that would not
  --batch <k>/<n>      only try the k-th of n parts of the lines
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
 * - `skipped`: it tells nothing, for a comment or a line the code does not parse or build without
 */
type Verdict = "killed" | "types" | "timeout" | "survived" | "skipped";
type Line = { file: string; line: number; text: string; unchanged?: true; change?: { from: string; to: string }; verdict: Verdict };
/** The lines to try by file, and the tests to run when no command is given. */
type Scope = { label: string; files: Map<string, Set<number>>; tests: string[] };
/** `given` is the option that asks for it. */
type Trial = { line: Line; mutated: string; variants: Trial[]; given?: string };

const TARGET = /^(.+):(\d+(?:-\d+)?(?:,\d+(?:-\d+)?)*)$/;

const log = (message: string) => process.stderr.write(`karaburi: ${message}\n`);

export async function judgeLines(argv: string[]): Promise<number> {
  const separator = argv.indexOf("--");
  const own = separator === -1 ? argv : argv.slice(0, separator);
  const given = separator === -1 ? [] : argv.slice(separator + 1);
  const { values, positionals, tokens } = parseArgs({
    args: own,
    tokens: true,
    allowPositionals: true,
    options: {
      since: { type: "string" },
      source: { type: "string", multiple: true, default: [] },
      keep: { type: "string", multiple: true, default: [] },
      skip: { type: "string", multiple: true, default: [] },
      around: { type: "boolean", default: false },
      "whole-lines": { type: "boolean", default: false },
      sub: { type: "string", multiple: true },
      "sub-literal": { type: "string", multiple: true },
      to: { type: "string", multiple: true },
      timeout: { type: "string" },
      budget: { type: "string" },
      batch: { type: "string" },
      json: { type: "boolean", default: false },
      help: { type: "boolean", short: "h", default: false },
    },
  });
  if (values.help) {
    process.stdout.write(`${HELP}\n`);
    return 0;
  }
  const replacements = readReplacements(
    tokens.filter((token) => token.kind === "option").filter(({ name }) => name === "to" || name.startsWith("sub")),
  );
  if (values["whole-lines"] && replacements.length > 0) throw new ExitError("--whole-lines goes without --sub");
  const targets = positionals.filter((name) => TARGET.test(name));
  if (positionals.length > (targets.length || 1)) {
    throw new ExitError(`expected one commit or range, or lines of files, got ${positionals.join(" ")}`);
  }
  if (values.since !== undefined && positionals.length > 0) throw new ExitError("--since goes without a commit, a range, or lines");
  if (targets.length > 0 && values.source.length + values.keep.length > 0) {
    throw new ExitError("--source and --keep choose among changed files, not lines");
  }
  const noLines = values.skip.find((name) => !TARGET.test(name));
  if (noLines !== undefined) throw new ExitError(`--skip takes <file>:<lines>, got ${noLines}`);
  if (targets.length > 0 && values.around) throw new ExitError("--around goes with a change, not with lines");
  if (separator !== -1 && given.length === 0) throw new ExitError("expected a command after --");
  if (targets.length > 0 && given.length === 0) throw new ExitError(`name a command that tests ${targets.join(" ")} after --`);
  const timeout = milliseconds("--timeout", values.timeout);
  const budget = milliseconds("--budget", values.budget);
  const batch = readBatch(values.batch ?? "1/1");

  forgetHookRepository();
  const cwd = fs.realpathSync(process.cwd());
  const git = Git.containing(cwd);
  const commits = targets.length === 0 && positionals[0] ? committed(git, positionals[0]) : undefined;

  const runner = new Runner();
  const copy = new Copy(git, commits?.head);
  try {
    log(`tree ${copy.git.run(["rev-parse", `${copy.commit}^{tree}`]).trim()}`);
    const scope = targets.length > 0
      ? givenLines(copy, git, cwd, targets)
      : changedLines(copy, git, cwd, commits ?? inCheckout(git, values.since), values);
    const dirty = commits ? uncommitted(git, [...scope.files.keys(), ...scope.tests]) : [];
    if (dirty.length > 0) log(`uncommitted changes are left out: ${dirty.join(", ")}`);
    const skip = givenLines(copy, git, cwd, values.skip).files;
    const all = [...scope.files].flatMap(([file, wanted]) => {
      const text = copy.read(file);
      if (text.includes("\0")) return [];
      const kept = (lines: Iterable<number>) => new Set([...lines].filter((line) => !skip.get(file)?.has(line)));
      const lines = kept(wanted);
      const around = kept(values.around ? [...linesAround(file, text, wanted)].filter((line) => !wanted.has(line)) : []);
      if (replacements.length > 0) return replacementsIn(file, text, new Set([...lines, ...around]), replacements);
      return trialsIn(file, text, lines, around, !values["whole-lines"]);
    });
    for (const { given } of replacements.filter(({ given }) => !all.some((trial) => trial.given === given))) {
      log(`nothing to change for ${given}`);
    }
    const toTry = all.filter((trial) => runsOf(trial) > 0);
    const trials = values.batch ? batchOf(toTry, runsOf, batch) : all;
    if (toTry.length > 0 && trials.length === 0) throw new ExitError(`batch ${values.batch} holds no line of ${scope.label}`);
    if (toTry.length > 0) {
      if (given.length === 0 && scope.tests.length === 0) {
        throw new ExitError(`${scope.label} changes no test here; name a command that tests it after --`);
      }
      const command = given.length > 0 ? given.map((word) => inCopy(word, git.root, copy.dir)) : ["vitest", "run", "--bail=1", ...scope.tests.map((name) => path.join(copy.dir, name))];
      await tryAll(copy, path.join(copy.dir, path.relative(git.root, cwd)), { runner, command, timeout, budget, trials, toTry, batch });
    }
    const lines = trials.flatMap((trial) => [
      trial.line,
      ...trial.variants.map((variant) => variant.line).filter((line) => line.verdict !== "skipped"),
    ]);
    if (lines.every((line) => line.verdict === "skipped")) {
      if (replacements.length > 0) throw new ExitError(`nothing to change in ${scope.label}`);
      if (targets.length > 0) {
        throw new ExitError(`no line to try in ${scope.label}: each is blank, a comment, or one the code does not parse or build without`);
      }
    }
    process.stdout.write(
      values.json
        ? `${JSON.stringify({ change: scope.label, lines }, null, 2)}\n`
        : describe(lines, {
            whole: targets.length > 0 || values.around ? "line(s) tried" : "added line(s) tried",
            changed: replacements.length > 0 ? "change(s) tried" : "change(s) to conditions, calls, arrays, and regexes",
          }) || `${scope.label} adds no line to try here\n`,
    );
    return lines.some((line) => line.verdict === "survived") ? 1 : 0;
  } finally {
    copy.remove();
  }
}

function milliseconds(option: string, seconds: string | undefined): number | undefined {
  if (seconds === undefined) return undefined;
  if (!(Number(seconds) > 0)) throw new ExitError(`${option} takes seconds, got ${seconds}`);
  return Number(seconds) * 1000;
}

function readBatch(given: string): Batch {
  const [, k = 0, n = 0] = (/^(\d+)\/(\d+)$/.exec(given) ?? []).map(Number);
  if (k < 1 || k > n) throw new ExitError(`--batch takes <k>/<n>, got ${given}`);
  return { k, n };
}

/** How often a trial runs the command at most. */
const runsOf = ({ line, variants }: Trial): number => (line.verdict === "skipped" ? 0 : 1) + variants.length;

/** The lines the change up to the copy's commit adds to source files in `cwd`. */
function changedLines(
  copy: Copy,
  git: Git,
  cwd: string,
  { label, base }: Omit<Range, "head">,
  options: { source: string[]; keep: string[] },
): Scope {
  const change = readChange(copy.git, { label, base, head: copy.commit }, options);
  const inCwd = (name: string) => !path.relative(cwd, path.join(git.root, name)).startsWith("..");
  const outside = change.reverted.filter((name) => !inCwd(name));
  if (outside.length > 0) log(`not tried, outside the current directory: ${outside.join(", ")}`);
  const tests = [...change.addedLines.keys()].filter((name) => inCwd(name) && !isE2e(name));
  const files = change.reverted.filter((name) => inCwd(name) && copy.hasFile(name));
  return { label, tests, files: new Map(files.map((name) => [name, addedLines(copy.git, base, copy.commit, name)])) };
}

function givenLines(copy: Copy, git: Git, cwd: string, targets: string[]): Scope {
  const files = new Map<string, Set<number>>();
  const label = targets.map((target) => {
    const [, given, ranges] = TARGET.exec(target)!;
    const name = path.relative(git.root, path.resolve(cwd, given!)).split(path.sep).join("/");
    if (name.startsWith("..") || !copy.hasFile(name)) {
      throw new ExitError(`cannot try ${given}: Git ignores it, or it is not a regular file of this repository`);
    }
    const count = copy.read(name).replace(/\n$/, "").split("\n").length;
    const lines = files.get(name) ?? new Set();
    files.set(name, lines);
    for (const range of ranges!.split(",")) {
      const [start = 0, end = start] = range.split("-").map(Number);
      if (start < 1 || end < start || end > count) throw new ExitError(`${name} has ${count} line(s), not ${range}`);
      for (let line = start; line <= end; line++) lines.add(line);
    }
    return `${name}:${ranges}`;
  });
  return { label: label.join(" "), files, tests: [] };
}

/**
 * The lines that are not blank. The verdict of each that is not skipped is still to come. A line
 * around the change has its parts tried only if it cannot be removed.
 */
function trialsIn(file: string, text: string, lines: Set<number>, around: Set<number>, withVariants: boolean): Trial[] {
  const all = text.split("\n");
  const empty = emptyLines(file, all);
  const checked = parses(file, text);
  const code = new Set([...lines, ...around].filter((line) => !empty.has(line - 1)));
  const byLine = Map.groupBy(withVariants ? variants(file, text, code) : [], (variant) => variant.line);
  return [...lines, ...around]
    .filter((line) => all[line - 1]?.trim())
    .sort((a, b) => a - b)
    .map((line) => {
      const mutated = without(text, line);
      const verdict = code.has(line) && !(checked && !parses(file, mutated)) ? "killed" : "skipped";
      const entry = { file, line, text: all[line - 1]!.trim(), ...(around.has(line) && { unchanged: true as const }) };
      const parts = around.has(line) && verdict !== "skipped" ? [] : (byLine.get(line) ?? []);
      return {
        line: { ...entry, verdict },
        mutated,
        variants: parts.map(({ from, to, text }) => ({
          line: { ...entry, change: { from, to }, verdict: "killed" },
          mutated: text,
          variants: [],
        })),
      };
    });
}

/** The changes the replacements make to the lines that hold code. */
function replacementsIn(file: string, text: string, wanted: Set<number>, replacements: Replacement[]): Trial[] {
  const all = text.split("\n");
  const empty = emptyLines(file, all);
  const checked = parses(file, text);
  const found = new Map<string, Trial>();
  for (const replacement of replacements) {
    for (const { line, from, to, text: mutated } of replaced(text, wanted, replacement)) {
      if (empty.has(line - 1) || found.has(mutated)) continue;
      const verdict = checked && !parses(file, mutated) ? "skipped" : "killed";
      const change = { from, to };
      if (verdict === "skipped") log(`not tried, the file does not parse with it: ${file}:${line} ${summary(change)}`);
      const entry = { file, line, text: all[line - 1]!.trim(), change, verdict } as const;
      found.set(mutated, { line: entry, mutated, variants: [], given: replacement.given });
    }
  }
  return [...found.values()].sort((a, b) => a.line.line - b.line.line);
}

/** The text with a line left empty, so that the others keep their numbers. */
function without(text: string, line: number): string {
  const lines = text.split("\n");
  lines[line - 1] = lines[line - 1]!.endsWith("\r") ? "\r" : "";
  return lines.join("\n");
}

/** `word` of a command, with the full path of the checkout replaced by that of its copy. */
function inCopy(word: string, root: string, copy: string): string {
  return word.split(root).reduce((before, after) => before + (/^[\w.-]/.test(after) ? root : copy) + after);
}

async function tryAll(
  copy: Copy,
  cwd: string,
  { runner, command, timeout, budget, trials, toTry, batch }: {
    runner: Runner;
    command: string[];
    timeout: number | undefined;
    budget: number | undefined;
    trials: Trial[];
    /** The trials of every batch. */
    toTry: Trial[];
    batch: Batch;
  },
): Promise<void> {
  const [name, ...args] = command as [string, ...string[]];
  const bin = findUp(cwd, "node_modules/.bin");
  const env: Record<string, string> = bin ? { PATH: `${bin}${path.delimiter}${process.env.PATH}` } : {};
  const run = (timeoutMs?: number) => runner.run(name, args, cwd, { env, ...(timeoutMs ? { timeoutMs } : {}) });

  const started = Date.now();
  const before = await run();
  const first = Date.now() - started;
  if (before.status !== 0) {
    const end = before.output.trim().split("\n").slice(-20).join("\n");
    throw new ExitError(`the command fails with every line in place:\n${end}`);
  }
  const tried = trials.filter((trial) => trial.line.verdict !== "skipped");
  const whole = tried.filter((trial) => !trial.line.change).length;
  const variants = trials.reduce((sum, trial) => sum + trial.variants.length, 0);
  const what = [
    whole > 0 ? `${whole} line(s)` : "",
    variants > 0 ? `up to ${variants} change(s)` : "",
    tried.length > whole ? `${tried.length - whole} change(s)` : "",
  ].filter(Boolean).join(" and ");
  const runs = tried.length + variants;
  let took = first;
  if (budget !== undefined && first * (1 + runs) > budget) {
    // The first run in a new directory can build what later ones find in a cache, as Go's does.
    const again = Date.now();
    await run();
    took = Math.min(first, Date.now() - again);
  }
  const estimate = took * runs;
  const about = `${what}, about ${Math.ceil(estimate / 1000)}s`;
  if (budget !== undefined && first + estimate > budget) {
    // Leaves room for runs that take longer than the first one.
    const batches = split(toTry, runsOf, batch, Math.floor((0.8 * budget) / took) - 1);
    const advice = batches
      ? `run these one after another: ${batches.map((name) => `--batch ${name}`).join(", ")}`
      : "name a command that runs only the tests for these lines, or raise it";
    throw new ExitError(`${about}, over the budget of ${budget / 1000}s; ${advice}`);
  }
  log(`trying ${about}`);

  const known = new Map<string, Set<string>>();
  const typesIn = async (file: string) => (await typeErrors(runner, copy.dir, [file])).map((error) => JSON.stringify(error));
  const broken: string[] = [];
  const judge = async ({ line: { file, line, change }, mutated }: Trial): Promise<Verdict> => {
    const text = copy.read(file);
    copy.write(file, mutated);
    try {
      const { status, timedOut, output } = await run(timeout ?? first * 2 + 10_000);
      if (timedOut) return "timeout";
      if (status !== 0) {
        const error = buildError(output);
        if (error) broken.push(`${file}:${line}${change ? ` ${summary(change)}` : ""} (${short(error)})`);
        return error ? "skipped" : "killed";
      }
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
  if (broken.length > 0) log(`not counted, the code does not build: ${broken.join(", ")}`);
}

/** What was tried, or nothing. */
function describe(lines: Line[], what: { whole: string; changed: string }): string {
  const tried = lines.filter((line) => line.verdict !== "skipped");
  if (tried.length === 0) return "";
  const survived = tried.filter((line) => line.verdict === "survived");
  const listed = [...Map.groupBy(survived, (line) => `${line.file}:${line.line}${line.unchanged ? " (unchanged)" : ""} ${line.text}`)].flatMap(([line, found]) => [
    ` ✗ ${line}`,
    ...found.flatMap(({ change }) => (change ? [`     ${summary(change)}`] : [])),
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
    ...sum(tried.filter((line) => !line.change), what.whole, "needed", "not needed for the command to pass"),
    ...sum(tried.filter((line) => line.change), what.changed, "noticed", "not noticed"),
    "",
  ].join("\n");
}

const summary = ({ from, to }: { from: string; to: string }): string =>
  to === "" ? `without \`${short(from)}\`` : `with \`${short(from)}\` replaced by \`${short(to)}\``;

function short(code: string): string {
  const line = code.replace(/\s+/g, " ");
  return line.length > 80 ? `${line.slice(0, 79)}…` : line;
}
