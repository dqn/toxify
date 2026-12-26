import fs from "node:fs";
import path from "node:path";
import { type Batch, split } from "./batch.ts";
import { buildError } from "./build.ts";
import type { Runner } from "./child.ts";
import type { Copy } from "./copy.ts";
import { short, summary } from "./describe.ts";
import { ExitError, log } from "./errors.ts";
import { type Line, runsOf, type Trial } from "./trials.ts";
import { typeErrors } from "./typecheck.ts";
import { findUp, readFailures, reportingTo } from "./vitest.ts";

/** Run the command without each line and with each change, and note what happens. */
export async function tryAll(
  copy: Copy,
  cwd: string,
  { runner, command, reports, timeout, budget, trials, toTry, batch }: {
    runner: Runner;
    command: string[];
    /** A directory for the reports of Vitest. */
    reports: string;
    timeout: number | undefined;
    budget: number | undefined;
    trials: Trial[];
    /** The trials of every batch. */
    toTry: Trial[];
    batch: Batch;
  },
): Promise<void> {
  const bin = findUp(cwd, "node_modules/.bin");
  const env: Record<string, string> = bin ? { PATH: `${bin}${path.delimiter}${process.env.PATH}` } : {};
  const report = path.join(reports, "report.json");
  const [name, ...args] = (reportingTo(report, command) ?? command) as [string, ...string[]];
  const run = (timeoutMs?: number) => {
    fs.rmSync(report, { force: true });
    return runner.run(name, args, cwd, { env, ...(timeoutMs ? { timeoutMs } : {}) });
  };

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
  const judge = async ({ line: { file, line, change }, mutated }: Trial): Promise<Pick<Line, "verdict" | "failed">> => {
    const text = copy.read(file);
    copy.write(file, mutated);
    try {
      const { status, timedOut, output } = await run(timeout ?? first * 2 + 10_000);
      if (timedOut) return { verdict: "timeout" };
      if (status !== 0) {
        const error = buildError(output);
        if (error) broken.push(`${file}:${line}${change ? ` ${summary(change)}` : ""} (${short(error)})`);
        const failed = readFailures(report, copy.dir);
        return error ? { verdict: "skipped" } : { verdict: "killed", ...(failed && { failed }) };
      }
      if (!/\.[cm]?tsx?$/.test(file)) return { verdict: "survived" };
      const errors = await typesIn(file);
      if (errors.length > 0 && !known.has(file)) {
        copy.write(file, text);
        known.set(file, new Set(await typesIn(file)));
      }
      return { verdict: errors.some((error) => !known.get(file)?.has(error)) ? "types" : "survived" };
    } finally {
      copy.write(file, text);
    }
  };

  for (const trial of trials) {
    if (trial.line.verdict !== "skipped") Object.assign(trial.line, await judge(trial));
    // A line reported as a whole needs a test before its parts are worth trying.
    const needed = trial.line.verdict !== "survived";
    for (const variant of trial.variants) Object.assign(variant.line, needed ? await judge(variant) : { verdict: "skipped" });
  }
  if (broken.length > 0) log(`not counted, the code does not build: ${broken.join(", ")}`);
}
