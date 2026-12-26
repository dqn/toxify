import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { type Batch, split } from "./batch.ts";
import { Bench, type Command, type Result, type RunOptions, type Shared, TYPED, WORTH_KEEPING } from "./bench.ts";
import { type Runner, settled } from "./child.ts";
import type { Copy } from "./copy.ts";
import { ExitError, log } from "./errors.ts";
import { probed } from "./probe.ts";
import { relatedTests } from "./related.ts";
import { imports } from "./syntax.ts";
import { type Line, runsOf, type Trial } from "./trials.ts";
import { reportingTo, runVitest } from "./vitest.ts";

export type Options = {
  timeout: number | undefined;
  budget: number | undefined;
  jobs: number | undefined;
  /** Whether Vitest may stay between the runs. */
  keep: boolean;
  /** Whether to run the other tests after one fails. */
  everyFailure: boolean;
  /** The files to type-check with one that they import. */
  changed: string[];
  /** The trials of every batch, and the batch that is tried. */
  toTry: Trial[];
  batch: Batch;
};

/** As many as Vitest starts by default. */
const WORKERS = Math.max(1, os.availableParallelism() - 1);
/** On 12 cores, two take about half as long as one, and four as long as two. */
const VITEST_JOBS = Math.min(2, WORKERS);

/** With fewer runs for each copy, a Vitest that stays saves less than it costs to start and check. */
const RUNS_WORTH_KEEPING = 3;

/** About how many of the runs pass, which is more often fewer. */
const PASSING_SHARE = 1 / 3;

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
    const shared: Shared = { runner, directory, typedWith: withImporters, keeps: options.keep };
    this.#benches = [new Bench(copy, shared)];
  }

  /** End what still runs, and remove the copies, apart from the one it was given. */
  async close(): Promise<void> {
    await Promise.all(this.#benches.map((bench) => bench.close()));
    for (const { copy } of this.#benches.slice(1)) copy.remove();
  }

  /** Try them with a command of the user. */
  async withCommand(words: Command["words"], trials: Trial[]): Promise<void> {
    await this.#with({ words }, trials);
  }

  async #with(command: Command, trials: Trial[]): Promise<void> {
    const { timeout, budget, toTry, batch } = this.#options;
    const runs = trials.reduce((sum, trial) => sum + runsOf(trial), 0);
    const forVitest = reportingTo("", command.words(this.#benches[0]!.copy)) !== undefined;
    let jobs = this.#open(Math.min(this.#jobs ?? (forVitest ? VITEST_JOBS : 1), runs));

    const keep = runs / jobs >= RUNS_WORTH_KEEPING;
    const beforeAll = () => settled(this.#benches.slice(0, jobs).map((bench) => bench.before(command, { ...share(jobs), keep })));
    let before = await beforeAll();
    let failure = before.find(({ status }) => status !== 0);
    if (failure && jobs > 1) {
      before = [await this.#benches[0]!.before(command, { keep })];
      failure = before.find(({ status }) => status !== 0);
      jobs = this.#jobs = 1;
      if (!failure) log("the command fails in several copies at once, so one at a time");
    }
    if (failure) {
      const end = failure.output.trim().split("\n").slice(-20).join("\n");
      throw new ExitError(`the command fails with every line in place:\n${end}`);
    }

    const first = Math.max(...before.map(({ took }) => took));
    let took = first;
    // What passes in a Vitest that stays runs again in a new one, with the type check.
    const perRun = () => took + (before.some(({ kept }) => kept) ? PASSING_SHARE * STARTUP : 0);
    if (budget !== undefined && first + (perRun() * runs) / jobs > budget) {
      // The first run in a new directory can build what later ones find in a cache, as Go's does.
      took = Math.min(first, ...(await beforeAll()).map((run) => run.took));
    }
    const estimate = (perRun() * runs) / jobs;
    const about = `${count(trials)}, about ${Math.ceil(estimate / 1000)}s`;
    if (budget !== undefined && first + estimate > budget) {
      // Leaves room for runs that take longer than the first one.
      const batches = split(toTry, runsOf, batch, Math.floor((0.8 * budget * jobs) / perRun()) - 1);
      const advice = batches
        ? `run these one after another: ${batches.map((name) => `--batch ${name}`).join(", ")}`
        : "name a command that runs only the tests for these lines, or raise it";
      throw new ExitError(`${about}, over the budget of ${budget / 1000}s; ${advice}`);
    }
    log(`trying ${about}${jobs > 1 ? `, ${jobs} at a time` : ""}`);

    const options = { ...share(jobs), keep, timeoutMs: timeout ?? first * 2 + 10_000 };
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
    if (tests.length > 0) await this.#with(this.#vitest(tests), trials);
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

    const judge = async (bench: Bench, trial: Trial, names: string[], isNew: boolean): Promise<Result & Pick<Line, "uncovered">> => {
      const uncovered = !testsOf(trial).reached && { uncovered: true as const };
      const cost = found?.cost(names, jobs) ?? 0;
      // What one set of tests did not notice, the others seldom do, and what passes runs twice.
      const options: RunOptions = { ...share(jobs), keep: isNew && cost < WORTH_KEEPING, timeoutMs: timeout ?? cost * 3 + 10_000 };
      const result = await bench.judge(trial, names.length > 0 ? this.#vitest(names) : undefined, options);
      return result.verdict === "survived" ? { ...result, ...uncovered } : result;
    };
    const lines = open.filter((trial) => trials.includes(trial));
    await this.#each(lines, jobs, (bench, trial) => judge(bench, trial, others(trial), tests.length === 0));
    const parts = trials.flatMap((trial) => {
      if (trial.line.verdict === "survived") return skip(trial.variants);
      const untried = tests.length === 0 || lines.includes(trial);
      return trial.variants.filter((part) => untried || part.line.verdict === "survived").map((part) => ({ part, untried }));
    });
    await this.#each(parts.map(({ part }) => part), jobs, (bench, trial) => {
      const { untried } = parts.find(({ part }) => part === trial)!;
      return judge(bench, trial, untried ? testsOf(trial).tests : others(trial), untried);
    });
  }

  /** Find which of the tests reach each trial, in a run that notes it. */
  async #reached(files: string[], trials: Trial[], related: string[]) {
    const bench = this.#benches[0]!;
    const { copy, cwd } = bench;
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
      for (const { name, probe } of probes) if (probe) bench.write(name, probe.text);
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
      for (const [name, text] of texts) bench.write(name, text);
      fs.rmSync(out, { force: true });
    }
  }

  #vitest(tests: string[]): Command {
    const bail = this.#options.everyFailure ? [] : ["--bail=1"];
    return { words: () => ["vitest", "run", ...bail], tests };
  }

  #elapsed = () => Date.now() - this.#started;

  /** Make as many copies as there are jobs, and return their number. */
  #open(jobs: number): number {
    while (this.#benches.length < jobs) this.#benches.push(this.#benches[0]!.another());
    return jobs;
  }

  async #each(trials: Trial[], jobs: number, judge: (bench: Bench, trial: Trial) => Promise<Result>): Promise<void> {
    const queue = [...trials];
    const attempt = async (bench: Bench, trial: Trial) => {
      const { broken, ...result } = await judge(bench, trial);
      delete trial.line.failed;
      Object.assign(trial.line, result);
      if (broken) this.#broken.push(broken);
    };
    await settled(this.#benches.slice(0, jobs).map(async (bench) => {
      try {
        for (let trial = queue.shift(); trial; trial = queue.shift()) await attempt(bench, trial);
        for (const trial of await bench.doubtful()) await attempt(bench, trial);
      } catch (error) {
        queue.length = 0;
        throw error;
      }
    }));
  }
}

const cannotTell = (files: string) => new ExitError(`cannot tell which tests run ${files}; name a command after --`);

const share = (jobs: number) => (jobs > 1 ? { workers: workersFor(jobs) } : {});

const workersFor = (jobs: number) => Math.max(1, Math.floor(WORKERS / jobs));

function skip(trials: Trial[]): never[] {
  for (const { line } of trials) line.verdict = "skipped";
  return [];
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
