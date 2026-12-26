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
import { findUp } from "./vitest.ts";

const HELP = `usage: prove-red lines [options] [<commit> | <base>..<head>] [-- <command>]

Removes each line a change adds to a source file, one at a time, runs the command each time, and
lists the lines it still passes without. Without a command, it runs the tests the change adds or
edits with Vitest. Without a commit or a range, the change is what HEAD adds since its merge base
with the default branch. It works on a temporary copy of the commit, for the files in the current
directory. The command must read those files, not a build of them.

options:
  --source <pathspec>  also try the changed files it matches, such as .github (repeatable)
  --keep <pathspec>    do not try the changed files it matches (repeatable)
  --timeout <seconds>  stop a run after this long, and count the line as needed
                       (default: twice the time the command takes, plus 10)
  --json               print the result as JSON
  -h, --help           print this help

exit status:
  0  the command fails without each line
  1  it passes without a line
  2  cannot tell: wrong usage, or a command that fails with every line in place`;

/**
 * - `killed`: the command fails without the line
 * - `types`: only the type check fails without it
 * - `timeout`: the command does not finish without it
 * - `survived`: the command passes without it
 * - `skipped`: blank, a comment, or a line the file does not parse without
 */
type Verdict = "killed" | "types" | "timeout" | "survived" | "skipped";
type Line = { file: string; line: number; text: string; verdict: Verdict };

const log = (message: string) => process.stderr.write(`prove-red: ${message}\n`);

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
    const lines: Line[] = [];
    for (const file of change.reverted.filter(inCwd)) {
      const added = addedLines(git, change.base, change.head, file);
      if (added.size === 0) continue;
      const text = copy.read(file);
      if (!text.includes("\0")) lines.push(...addedIn(file, text, added));
    }
    const tried = lines.filter((line) => line.verdict !== "skipped");
    if (tried.length > 0) {
      const tests = [...change.addedLines.keys()].filter((name) => inCwd(name) && !isE2e(name));
      if (given.length === 0 && tests.length === 0) {
        throw new ExitError(`${change.label} changes no test here; name a command that tests it after --`);
      }
      const command = given.length > 0 ? given : ["vitest", "run", "--bail=1", ...tests.map((name) => path.join(copy.dir, name))];
      await tryLines(copy, path.join(copy.dir, path.relative(git.root, cwd)), { runner, command, timeout, tried });
    }
    process.stdout.write(values.json ? `${JSON.stringify({ change: change.label, lines }, null, 2)}\n` : describe(change.label, lines));
    return lines.some((line) => line.verdict === "survived") ? 1 : 0;
  } finally {
    copy.remove();
  }
}

function addedIn(file: string, text: string, added: Set<number>): Line[] {
  const all = text.split("\n");
  const empty = emptyLines(file, all);
  const checked = parses(file, text);
  return [...added]
    .filter((line) => all[line - 1]?.trim())
    .map((line) => {
      const skipped = empty.has(line - 1) || (checked && !parses(file, without(text, line)));
      return { file, line, text: all[line - 1]!.trim(), verdict: skipped ? "skipped" : "killed" };
    });
}

/** The text with a line left empty, so that the others keep their numbers. */
function without(text: string, line: number): string {
  const lines = text.split("\n");
  lines[line - 1] = lines[line - 1]!.endsWith("\r") ? "\r" : "";
  return lines.join("\n");
}

async function tryLines(
  copy: Copy,
  cwd: string,
  { runner, command, timeout, tried }: { runner: Runner; command: string[]; timeout: number | undefined; tried: Line[] },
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
  log(`trying ${tried.length} line(s), about ${Math.ceil((took * tried.length) / 1000)}s`);

  const known = new Map<string, Set<string>>();
  for (const line of tried) {
    const text = copy.read(line.file);
    copy.write(line.file, without(text, line.line));
    const { status, timedOut } = await run(timeout ?? took * 2 + 10_000);
    line.verdict = timedOut ? "timeout" : status === 0 ? "survived" : "killed";
    if (line.verdict === "survived" && /\.[cm]?tsx?$/.test(line.file)) {
      const errors = (await typeErrors(runner, copy.dir, [line.file])).map((error) => JSON.stringify(error));
      if (errors.length > 0 && !known.has(line.file)) {
        copy.write(line.file, text);
        known.set(line.file, new Set((await typeErrors(runner, copy.dir, [line.file])).map((error) => JSON.stringify(error))));
      }
      if (errors.some((error) => !known.get(line.file)?.has(error))) line.verdict = "types";
    }
    copy.write(line.file, text);
  }
}

function describe(label: string, lines: Line[]): string {
  const count = (verdict: Verdict) => lines.filter((line) => line.verdict === verdict).length;
  if (lines.length === count("skipped")) return `${label} adds no line to try here\n`;
  const survived = lines.filter((line) => line.verdict === "survived").map((line) => ` ✗ ${line.file}:${line.line} ${line.text}`);
  const rest = [
    [count("types"), "only by the type check"],
    [count("timeout"), "by a run that did not finish"],
  ].filter(([n]) => n).map(([n, how]) => `, ${n} ${how}`);
  const needed = lines.length - count("skipped") - survived.length;
  return [
    ...survived,
    ...(survived.length > 0 ? [""] : []),
    `${lines.length - count("skipped")} added line(s) tried: ${needed} needed${rest.join("")}, ${survived.length} not needed for the command to pass`,
    "",
  ].join("\n");
}
