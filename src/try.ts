import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { type Batch, split } from "./batch.ts";
import { buildError } from "./build.ts";
import type { Runner } from "./child.ts";
import type { Copy } from "./copy.ts";
import { short, summary } from "./describe.ts";
import { ExitError, log } from "./errors.ts";
import { probed } from "./probe.ts";
import { relatedTests } from "./related.ts";
import { imports } from "./syntax.ts";
import { type Line, runsOf, type Trial } from "./trials.ts";
import { typeErrors } from "./typecheck.ts";
import { type Failure, findUp, readFailures, reportingTo, runVitest } from "./vitest.ts";

/** The command to run in a copy. */
type Command = (copy: Copy) => string[];
type Result = Pick<Line, "verdict" | "failed">;

export type Options = {
  timeout: number | undefined;
  budget: number | undefined;
  jobs: number | undefined;
  /** Whether to run the other tests after one fails. */
  everyFailure: boolean;
  /** The files to type-check with one that they import. */
  changed: string[];
  /** The trials of every batch, and the batch that is tried. */
  toTry: Trial[];
  batch: Batch;
};

const TYPED = /\.[cm]?tsx?$/;

/** As many as Vitest starts by default. */
const WORKERS = Math.max(1, os.availableParallelism() - 1);
/** On 12 cores, two take about half as long as one, and four as long as two. */
const VITEST_JOBS = Math.min(2, WORKERS);

/** What each run of Vitest costs besides the tests, in milliseconds. */
const STARTUP = 1500;

/** Tries lines and changes in copies of the checkout, and notes in each trial what happens. */
export class Attempts {
  readonly #runner: Runner;
  readonly #options: Options;
  readonly #benches: Bench[];
  readonly #started = Date.now();
  readonly #broken: string[] = [];
  #jobs: number | undefined;

  /** `directory` is where to run, relative to the root of the copy. */
  constructor(runner: Runner, copy: Copy, directory: string, options: Options) {
    this.#runner = runner;
    this.#options = options;
    this.#jobs = options.jobs;
    const importers = new Map<string, string[]>();
    const typed = options.changed.filter((name) => TYPED.test(name) && copy.hasFile(name));
    const withImporters = (file: string) => {
      if (!importers.has(file)) importers.set(file, typed.filter((name) => name !== file && imports(name, copy.read(name), file)));
      return [file, ...importers.get(file)!];
    };
    this.#benches = [new Bench(runner, copy, directory, withImporters)];
  }

  /** Remove the copies, apart from the one it was given. */
  remove(): void {
    for (const { copy } of this.#benches.slice(1)) copy.remove();
  }

  /** Try them with a command of the user. */
  async withCommand(command: Command, trials: Trial[]): Promise<void> {
    const { timeout, budget, toTry, batch } = this.#options;
    const runs = trials.reduce((sum, trial) => sum + runsOf(trial), 0);
    const forVitest = reportingTo("", command(this.#benches[0]!.copy)) !== undefined;
    let jobs = this.#open(Math.min(this.#jobs ?? (forVitest ? VITEST_JOBS : 1), runs));

    let first = Date.now();
    const before = await settled(this.#benches.slice(0, jobs).map((bench) => bench.run(command, { jobs })));
    let failure = before.find(({ status }) => status !== 0);
    first = Date.now() - first;
    if (failure && jobs > 1) {
      first = Date.now();
      const alone = await this.#benches[0]!.run(command);
      first = Date.now() - first;
      failure = alone.status === 0 ? undefined : alone;
      jobs = this.#jobs = 1;
      if (!failure) log("the command fails in several copies at once, so one at a time");
    }
    if (failure) {
      const end = failure.output.trim().split("\n").slice(-20).join("\n");
      throw new ExitError(`the command fails with every line in place:\n${end}`);
    }

    let took = first;
    if (budget !== undefined && first * (1 + runs / jobs) > budget) {
      // The first run in a new directory can build what later ones find in a cache, as Go's does.
      const again = Date.now();
      await settled(this.#benches.slice(0, jobs).map((bench) => bench.run(command, { jobs })));
      took = Math.min(first, Date.now() - again);
    }
    const estimate = (took * runs) / jobs;
    const about = `${count(trials)}, about ${Math.ceil(estimate / 1000)}s`;
    if (budget !== undefined && first + estimate > budget) {
      // Leaves room for runs that take longer than the first one.
      const batches = split(toTry, runsOf, batch, Math.floor((0.8 * budget * jobs) / took) - 1);
      const advice = batches
        ? `run these one after another: ${batches.map((name) => `--batch ${name}`).join(", ")}`
        : "name a command that runs only the tests for these lines, or raise it";
      throw new ExitError(`${about}, over the budget of ${budget / 1000}s; ${advice}`);
    }
    log(`trying ${about}${jobs > 1 ? `, ${jobs} at a time` : ""}`);

    const options = { jobs, timeoutMs: timeout ?? first * 2 + 10_000 };
    await this.#each(trials.filter(({ line }) => line.verdict !== "skipped"), jobs, (bench, trial) => bench.judge(trial, command, options));
    // A line reported as a whole needs a test before its parts are worth trying.
    const parts = trials.flatMap((trial) => (trial.line.verdict === "survived" ? skip(trial.variants) : trial.variants));
    await this.#each(parts, jobs, (bench, trial) => bench.judge(trial, command, options));
    if (this.#broken.length > 0) log(`not counted, the code does not build: ${this.#broken.join(", ")}`);
  }

  /**
   * Try them with `tests`, and then what those do not notice with every other test that imports the
   * file and runs the line.
   */
  async withTests(tests: string[], trials: Trial[]): Promise<void> {
    if (tests.length > 0) await this.withCommand(this.#vitest(tests), trials);
    const each = trials.flatMap((trial) => [trial, ...trial.variants]);
    const open = each.filter(({ line }) => line.verdict !== "skipped" && (tests.length === 0 || line.verdict === "survived"));
    const files = [...new Set(open.map(({ line }) => line.file))].filter((name) => /\.[cm]?[jt]sx?$/.test(name));
    const other = open.find(({ line }) => !files.includes(line.file));
    if (tests.length === 0 && other) throw cannotTell(other.line.file);
    if (files.length === 0) return;

    const { copy, cwd } = this.#benches[0]!;
    const related = await relatedTests(this.#runner, copy, cwd, files);
    if (!related) {
      if (tests.length === 0) throw cannotTell(files.join(", "));
      log(`not tried with the other tests: this Vitest does not tell which import ${files.join(", ")}`);
      return;
    }
    const found = related.length === 0 ? undefined : await this.#reached(files, each, related);
    const testsOf = (trial: Trial) => (found ? found.testsOf(trial) : { reached: false, tests: [] });
    const passed = new Set(tests);
    const others = (trial: Trial) => testsOf(trial).tests.filter((name) => !passed.has(name));

    const { budget, timeout } = this.#options;
    const jobs = this.#open(Math.min(this.#jobs ?? VITEST_JOBS, open.length));
    const about = found ? open.reduce((sum, trial) => sum + found.cost(others(trial), jobs), 0) / jobs : 0;
    if (budget !== undefined && (!found?.complete && related.length > 0 || this.#elapsed() + about > budget)) {
      const what = `with every test that imports ${files.join(", ")}`;
      const long = `${found?.complete ? `about ${Math.ceil(about / 1000)}s more, ` : ""}over the budget of ${budget / 1000}s`;
      if (tests.length === 0) throw new ExitError(`${count(trials)} ${what}, ${long}; name a command that tests them after --, or raise it`);
      log(`not tried ${what}, ${long}`);
      return;
    }
    if (found) log(`trying ${open.length} of them ${tests.length > 0 ? "again " : ""}with the tests that run them, about ${Math.ceil(about / 1000)}s`);

    const judge = async (bench: Bench, trial: Trial, names: string[]): Promise<Result & Pick<Line, "uncovered">> => {
      const uncovered = !testsOf(trial).reached && { uncovered: true as const };
      const timeoutMs = timeout ?? (found?.cost(names, jobs) ?? 0) * 3 + 10_000;
      const result = await bench.judge(trial, names.length > 0 ? this.#vitest(names) : undefined, { jobs, timeoutMs });
      return result.verdict === "survived" ? { ...result, ...uncovered } : result;
    };
    const lines = open.filter((trial) => trials.includes(trial));
    await this.#each(lines, jobs, (bench, trial) => judge(bench, trial, others(trial)));
    const parts = trials.flatMap((trial) => {
      if (trial.line.verdict === "survived") return skip(trial.variants);
      const untried = tests.length === 0 || lines.includes(trial);
      return trial.variants.filter((part) => untried || part.line.verdict === "survived").map((part) => ({ part, names: untried ? testsOf(part).tests : others(part) }));
    });
    await this.#each(parts.map(({ part }) => part), jobs, (bench, part) => judge(bench, part, parts.find((one) => one.part === part)!.names));
  }

  /** Find which of the tests reach each trial, in a run that notes it. */
  async #reached(files: string[], trials: Trial[], related: string[]) {
    const { copy, cwd } = this.#benches[0]!;
    const out = path.join(copy.dir, ".git/karaburi-reached");
    const reached = new Map<Trial, Set<string> | undefined>();
    const texts = new Map(files.map((name) => [name, copy.read(name)]));
    const probes = files.map((name) => {
      const inFile = trials.filter(({ line }) => line.file === name);
      return { name, inFile, probe: probed(name, texts.get(name)!, inFile.map(({ at }) => at), out) };
    });
    log(`running the ${related.length} test file(s) that import ${files.join(", ")}`);
    const { budget } = this.#options;
    try {
      for (const { name, probe } of probes) if (probe) copy.write(name, probe.text);
      const timeoutMs = budget === undefined ? undefined : Math.max(1, budget - this.#elapsed());
      const started = Date.now();
      const report = await runVitest(this.#runner, { root: copy.dir, cwd, files: related, args: [], ...(timeoutMs && { timeoutMs }) });
      const wall = Date.now() - started;
      for (const { inFile, probe } of probes) {
        const byTrial = probe?.reached();
        inFile.forEach((trial, index) => {
          const names = byTrial?.[index];
          reached.set(trial, names && new Set([...names].map((name) => path.relative(copy.dir, name).split(path.sep).join("/"))));
        });
      }
      const failing = related.filter((name) => report?.failed.has(name));
      if (failing.length > 0) log(`left out, failing without a change: ${failing.join(", ")}`);
      const byReport = (names: string[], jobs: number) => {
        const each = names.map((name) => report?.took.get(name) ?? 0);
        return each.length === 0 ? 0 : STARTUP + Math.max(...each, each.reduce((a, b) => a + b, 0) / workersFor(jobs));
      };
      // The report leaves out what it takes to load the test files.
      const scale = Math.max(1, wall / byReport(related, 1));
      const usable = related.filter((name) => report?.took.has(name) && !failing.includes(name));
      return {
        /** Whether it finished within the budget. */
        complete: report !== undefined,
        testsOf: (trial: Trial) => {
          const names = reached.get(trial);
          return { reached: names?.size !== 0, tests: usable.filter((name) => !names || names.has(name)) };
        },
        /** About how long a run of the tests takes, in milliseconds. */
        cost: (names: string[], jobs: number) => byReport(names, jobs) * scale,
      };
    } finally {
      for (const [name, text] of texts) copy.write(name, text);
      fs.rmSync(out, { force: true });
    }
  }

  #vitest(tests: string[]): Command {
    const bail = this.#options.everyFailure ? [] : ["--bail=1"];
    return (copy) => ["vitest", "run", ...bail, ...tests.map((name) => path.join(copy.dir, name))];
  }

  #elapsed = () => Date.now() - this.#started;

  /** Make as many copies as there are jobs, and return their number. */
  #open(jobs: number): number {
    while (this.#benches.length < jobs) this.#benches.push(this.#benches[0]!.another());
    return jobs;
  }

  async #each(trials: Trial[], jobs: number, judge: (bench: Bench, trial: Trial) => Promise<Result & { broken?: string }>): Promise<void> {
    const queue = [...trials];
    await settled(this.#benches.slice(0, jobs).map(async (bench) => {
      for (let trial = queue.shift(); trial; trial = queue.shift()) {
        try {
          const { broken, ...result } = await judge(bench, trial);
          delete trial.line.failed;
          Object.assign(trial.line, result);
          if (broken) this.#broken.push(broken);
        } catch (error) {
          queue.length = 0;
          throw error;
        }
      }
    }));
  }
}

const cannotTell = (files: string) => new ExitError(`cannot tell which tests run ${files}; name a command after --`);

const workersFor = (jobs: number) => Math.max(1, Math.floor(WORKERS / jobs));

function skip(trials: Trial[]): never[] {
  for (const { line } of trials) line.verdict = "skipped";
  return [];
}

/** All of them, once each has ended, so that nothing runs on after the first one that fails. */
async function settled<T>(promises: Promise<T>[]): Promise<T[]> {
  const results = await Promise.allSettled(promises);
  return results.map((result) => {
    if (result.status === "rejected") throw result.reason;
    return result.value;
  });
}

function count(trials: Trial[]): string {
  const tried = trials.filter((trial) => trial.line.verdict !== "skipped");
  const lines = tried.filter((trial) => !trial.line.change).length;
  const variants = trials.reduce((sum, trial) => sum + trial.variants.length, 0);
  return [
    lines > 0 ? `${lines} line(s)` : "",
    variants > 0 ? `up to ${variants} change(s)` : "",
    tried.length > lines ? `${tried.length - lines} change(s)` : "",
  ].filter(Boolean).join(" and ");
}

type RunOptions = { timeoutMs?: number; jobs?: number };
type Run = { status: number | null; output: string; timedOut: boolean; failed: Failure[] | undefined };

/** A copy to try things in, one at a time. */
class Bench {
  readonly copy: Copy;
  readonly cwd: string;
  readonly #runner: Runner;
  readonly #directory: string;
  /** The file and those to type-check with it. */
  readonly #typedWith: (file: string) => string[];
  readonly #env: Record<string, string>;
  /** The type errors of each file as it is. */
  readonly #known = new Map<string, Set<string>>();

  constructor(runner: Runner, copy: Copy, directory: string, typedWith: (file: string) => string[]) {
    this.copy = copy;
    this.cwd = path.join(copy.dir, directory);
    this.#runner = runner;
    this.#directory = directory;
    this.#typedWith = typedWith;
    const bin = findUp(this.cwd, "node_modules/.bin");
    this.#env = bin ? { PATH: `${bin}${path.delimiter}${process.env.PATH}` } : {};
  }

  another(): Bench {
    return new Bench(this.#runner, this.copy.another(), this.#directory, this.#typedWith);
  }

  /** Run the command, with a share of the workers when Vitest runs in several copies. */
  async run(command: Command, { timeoutMs, jobs = 1 }: RunOptions = {}): Promise<Run> {
    const report = path.join(this.copy.dir, ".git/karaburi-report.json");
    fs.rmSync(report, { force: true });
    const words = command(this.copy);
    const reporting = reportingTo(report, words);
    const share = reporting && jobs > 1 && !words.some((word) => word.startsWith("--maxWorkers")) ? [`--maxWorkers=${workersFor(jobs)}`] : [];
    const [name, ...args] = [...(reporting ?? words), ...share] as [string, ...string[]];
    const result = await this.#runner.run(name, args, this.cwd, { env: this.#env, ...(timeoutMs && { timeoutMs }) });
    return { ...result, failed: reporting && readFailures(report, this.copy.dir) };
  }

  /** What happens with the trial. Without a command, only the type check can tell. */
  async judge({ line: { file, line, change }, mutated }: Trial, command: Command | undefined, options: RunOptions): Promise<Result & { broken?: string }> {
    const text = this.copy.read(file);
    this.copy.write(file, mutated);
    try {
      let result = command && await this.run(command, options);
      // A test under load can run out of time once.
      if (command && result?.failed?.length && result.failed.every(({ message }) => /timed out in \d+ms/.test(message))) {
        result = await this.run(command, options);
      }
      if (result?.timedOut) return { verdict: "timeout" };
      if (result && result.status !== 0) {
        const error = buildError(result.output);
        if (error) return { verdict: "skipped", broken: `${file}:${line}${change ? ` ${summary(change)}` : ""} (${short(error)})` };
        return { verdict: "killed", ...(result.failed && { failed: result.failed }) };
      }
      if (!TYPED.test(file)) return { verdict: "survived" };
      const errors = await this.#types(file);
      if (errors.length > 0 && !this.#known.has(file)) {
        this.copy.write(file, text);
        this.#known.set(file, new Set(await this.#types(file)));
      }
      return { verdict: errors.some((error) => !this.#known.get(file)?.has(error)) ? "types" : "survived" };
    } finally {
      this.copy.write(file, text);
    }
  }

  async #types(file: string): Promise<string[]> {
    const errors = await typeErrors(this.#runner, this.copy.dir, this.#typedWith(file));
    return errors.map((error) => JSON.stringify(error));
  }
}
