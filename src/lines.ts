import fs from "node:fs";
import path from "node:path";
import { parseArgs } from "node:util";
import { type Batch, batchOf } from "./batch.ts";
import { addedLines, committed, inCheckout, movedLines, type Range, readChange, uncommitted } from "./change.ts";
import { Runner } from "./child.ts";
import { Copy } from "./copy.ts";
import { describe, list, untried } from "./describe.ts";
import { ExitError, log } from "./errors.ts";
import { isE2e } from "./files.ts";
import { forgetHookRepository, Git } from "./git.ts";
import { readReplacements } from "./replace.ts";
import { chosen, eachOf, type Line, replacementsIn, runsOf, type Trial, trialsIn } from "./trials.ts";
import { Attempts, copiesFor, runsVitest } from "./try.ts";
import { linesAround } from "./variants.ts";

export const HELP = `usage: karaburi lines [options] [<commit> | <base>..<head>] [-- <command>]
       karaburi lines [options] <file>:<lines>... [-- <command>]

Removes each line a change adds to a source file, one at a time, runs the command each time, and
lists the lines it still passes without. In JavaScript and TypeScript it then changes the parts of
the lines the command needs, such as a condition, an argument, or an await, one at a time, and lists
the changes it still passes with.

Without a command, it runs Vitest: first the tests the change adds or edits, and then, for what those
do not notice, the other tests that import the file and run the line. It never runs a test in an e2e
directory by itself.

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
  --list               show what it would try, and the ID of each, without a run
  --only <id>          try only this one, whatever the rest of its line does, and show the tests that
                       fail (repeatable; the start of the ID is enough)
  --again <file>       try only what an earlier run, whose --json output the file holds, says that the
                       command notices, such as one from before a change to the tests
  --timeout <seconds>  stop a run after this long, and count it as one that fails
                       (default: twice the time the command takes, plus 10)
  --budget <seconds>   stop before the runs when they would take longer, and name the batches
                       that would not
  --batch <k>/<n>      only try the k-th of n parts of the lines
  --jobs <n>           try this many at once, each in a copy of its own (default: 2 with Vitest, or 3
                       for a long run of a few test files, and otherwise 1)
  --fresh              start Vitest anew for each run, instead of keeping one running in each copy
  --json               print the result as JSON
  -h, --help           print this help

exit status:
  0  the command fails without each line and with each change
  1  it passes without a line or with a change
  2  cannot tell: wrong usage, or a command that fails with every line in place`;

/** The lines to try by file, and the tests to run when no command is given. */
type Scope = { label: string; files: Map<string, Set<number>>; tests: string[]; moved?: Map<string, Set<number>> };
const TARGET = /^(.+):(\d+(?:-\d+)?(?:,\d+(?:-\d+)?)*)$/;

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
      list: { type: "boolean", default: false },
      only: { type: "string", multiple: true, default: [] },
      again: { type: "string" },
      timeout: { type: "string" },
      budget: { type: "string" },
      batch: { type: "string" },
      jobs: { type: "string" },
      fresh: { type: "boolean", default: false },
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
  const timeout = milliseconds("--timeout", values.timeout);
  const budget = milliseconds("--budget", values.budget);
  const jobs = values.jobs === undefined ? undefined : Number(values.jobs);
  if (jobs !== undefined && !(Number.isInteger(jobs) && jobs > 0)) throw new ExitError(`--jobs takes a whole number from 1, got ${values.jobs}`);
  const again = values.again === undefined ? undefined : noticedIn(values.again);
  if (again && values.only.length > 0) throw new ExitError("--again goes without --only");
  const batch = readBatch(values.batch ?? "1/1");

  forgetHookRepository();
  const cwd = fs.realpathSync(process.cwd());
  const git = Git.containing(cwd);
  const commits = targets.length === 0 && positionals[0] ? committed(git, positionals[0]) : undefined;

  const runner = new Runner();
  const copies = Copy.several(git, commits?.head, values.list ? 1 : copiesFor(given, jobs));
  const options = { timeout, budget, jobs, isVitest: runsVitest(given), keep: !values.fresh, everyFailure: values.only.length > 0 };
  const attempts = new Attempts(runner, copies, path.relative(git.root, cwd), options);
  try {
    const words = given.length > 0 ? ({ dir }: Copy) => given.map((word) => inCopy(word, git.root, dir)) : undefined;
    if (!values.list) attempts.prepare(words);
    const copy = await copies[0]!;
    log(`tree ${copy.git.run(["rev-parse", `${copy.commit}^{tree}`]).trim()}`);
    const scope = targets.length > 0
      ? givenLines(copy, git, cwd, targets)
      : changedLines(copy, git, cwd, commits ?? inCheckout(git, values.since), values);
    const dirty = commits ? uncommitted(git, [...scope.files.keys(), ...scope.tests]) : [];
    if (dirty.length > 0) log(`uncommitted changes are left out: ${dirty.join(", ")}`);
    const skip = givenLines(copy, git, cwd, values.skip).files;
    const found = [...scope.files].flatMap(([file, wanted]) => {
      const text = copy.read(file);
      if (text.includes("\0")) return [];
      const kept = (lines: Iterable<number>) => new Set([...lines].filter((line) => !skip.get(file)?.has(line)));
      const lines = kept(wanted);
      const around = kept(values.around ? [...linesAround(file, text, wanted)].filter((line) => !wanted.has(line)) : []);
      if (replacements.length > 0) return replacementsIn(file, text, new Set([...lines, ...around]), replacements);
      return trialsIn(file, text, { lines, around, moved: scope.moved?.get(file), withVariants: !values["whole-lines"] });
    });
    const all = values.only.length > 0 ? chosen(found, values.only, scope.label) : again ? stillThere(found, again, values.again!, scope.label) : found;
    for (const { given } of replacements.filter(({ given }) => !all.some((trial) => trial.given === given))) {
      log(`nothing to change for ${given}`);
    }
    const toTry = all.filter((trial) => runsOf(trial) > 0);
    const trials = values.batch ? batchOf(toTry, runsOf, batch) : all;
    if (toTry.length > 0 && trials.length === 0) throw new ExitError(`batch ${values.batch} holds no line of ${scope.label}`);
    if (values.list) {
      const listed = trials.filter((trial) => runsOf(trial) > 0);
      process.stdout.write(values.json ? `${JSON.stringify({ change: scope.label, lines: listed.flatMap(untried) }, null, 2)}\n` : list(listed));
      return 0;
    }
    if (toTry.length > 0) {
      const all = { changed: [...scope.files.keys(), ...scope.tests], toTry, batch };
      if (words) await attempts.withCommand(words, trials, all);
      else await attempts.withTests(scope.tests, trials, all);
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
        : describe(lines, values.only.length > 0, {
            whole: targets.length > 0 || values.around ? "line(s) tried" : "added line(s) tried",
            changed: replacements.length > 0 ? "change(s) tried" : "change(s) inside a line",
          }) || `${scope.label} adds no line to try here\n`,
    );
    return lines.some((line) => line.verdict === "survived") ? 1 : 0;
  } finally {
    await attempts.close();
  }
}

function milliseconds(option: string, seconds: string | undefined): number | undefined {
  if (seconds === undefined) return undefined;
  if (!(Number(seconds) > 0)) throw new ExitError(`${option} takes seconds, got ${seconds}`);
  return Number(seconds) * 1000;
}

/** The IDs of what an earlier run says that the command notices. */
function noticedIn(file: string): Set<string> {
  let lines: Line[] | undefined;
  try {
    lines = (JSON.parse(fs.readFileSync(file, "utf8")) as { lines?: Line[] }).lines;
  } catch (error) {
    throw new ExitError(`cannot read ${file}: ${(error as Error).message}`);
  }
  if (!Array.isArray(lines)) throw new ExitError(`${file} is not a result of karaburi lines --json`);
  return new Set(lines.filter(({ verdict }) => !["survived", "skipped"].includes(verdict)).map(({ id }) => id));
}

function stillThere(trials: Trial[], ids: Set<string>, file: string, label: string): Trial[] {
  const found = eachOf(trials).filter((trial) => ids.has(trial.line.id));
  if (found.length < ids.size) log(`${ids.size - found.length} of the ${ids.size} that ${file} noticed are not in ${label} any more`);
  if (found.length === 0) throw new ExitError(`nothing that ${file} noticed is in ${label}`);
  return found;
}

function readBatch(given: string): Batch {
  const [, k = 0, n = 0] = (/^(\d+)\/(\d+)$/.exec(given) ?? []).map(Number);
  if (k < 1 || k > n) throw new ExitError(`--batch takes <k>/<n>, got ${given}`);
  return { k, n };
}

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
  const helpers = change.helpers.filter(inCwd);
  if (helpers.length > 0) log(`not tried, taken for test helpers: ${helpers.join(", ")}; --source <pathspec> tries them`);
  const tests = [...change.addedLines.keys()].filter((name) => inCwd(name) && !isE2e(name));
  const files = copy.filesAmong(change.reverted.filter(inCwd));
  return {
    label,
    tests,
    files: new Map(files.map((name) => [name, addedLines(copy.git, base, copy.commit, name)])),
    moved: movedLines(copy.git, base, copy.commit),
  };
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

/** `word` of a command, with the full path of the checkout replaced by that of its copy. */
function inCopy(word: string, root: string, copy: string): string {
  return word.split(root).reduce((before, after) => before + (/^[\w.-]/.test(after) ? root : copy) + after);
}
