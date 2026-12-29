import os from "node:os";
import { type Batch, split } from "./batch.ts";
import { Bench, type Command, type Result, type RunOptions, type Shared } from "./bench.ts";
import { type Runner, settled } from "./child.ts";
import type { Copy } from "./copy.ts";
import { ExitError, log } from "./errors.ts";
import { Queue } from "./queue.ts";
import { relatedTests, withoutE2e } from "./related.ts";
import { eachOf, type Line, runsOf, type Trial } from "./trials.ts";
import { Types } from "./types.ts";
import { NO_TYPE_CHECK, reportingTo } from "./vitest.ts";

export type Options = {
  timeout: number | undefined;
  budget: number | undefined;
  jobs: number | undefined;
  isVitest: boolean;
  /** Whether Vitest may stay between the runs. */
  keep: boolean;
  /** Whether to run the other tests after one fails. */
  everyFailure: boolean;
};

export type Scope = {
  /** The files to type-check with one that they import. */
  changed: string[];
  /** The trials of every batch, and the batch that is tried. */
  toTry: Trial[];
  batch: Batch;
};

type Judge = (bench: Bench, trial: Trial) => Promise<Result & Pick<Line, "uncovered">>;

/** As many as Vitest starts by default. */
const WORKERS = Math.max(1, os.availableParallelism() - 1);
/** On 12 cores, two take about half as long as one, and four as long as two. */
const VITEST_JOBS = Math.min(2, WORKERS);

/** How long the runs have to take, in milliseconds, for one more copy to save more than it costs. */
const WORTH_ANOTHER = 8000;

/** About how many of the runs pass, which is more often fewer. */
const PASSING_SHARE = 1 / 3;

/** What each run of Vitest costs besides the tests, in milliseconds. */
const STARTUP = 1500;

/** Whether a command runs Vitest, as it does when there is none. */
export const runsVitest = (command: string[]): boolean => command.length === 0 || reportingTo("", command) !== undefined;

/** How many copies the runs of a command, or of the tests it finds without one, are to have. */
export const copiesFor = (command: string[], jobs: number | undefined): number => jobs ?? (runsVitest(command) ? VITEST_JOBS : 1);

/** Tries lines and changes in copies of the checkout, and notes in each trial what happens. */
export class Attempts {
  readonly #runner: Runner;
  readonly #options: Options;
  readonly #shared: Shared;
  readonly #benches: Promise<Bench>[];
  readonly #started = Date.now();
  readonly #broken: string[] = [];
  readonly #worse = new Map<Trial, Promise<boolean>>();
  #types: Types | undefined;
  #jobs: number;

  /** `directory` is where to run, relative to the root of a copy. It removes the copies in the end. */
  constructor(runner: Runner, copies: Promise<Copy>[], directory: string, options: Options) {
    this.#runner = runner;
    this.#options = options;
    this.#jobs = copies.length;
    this.#shared = { runner, directory, isVitest: options.isVitest, keeps: options.keep, sure: new Set(), passing: new Set(), afresh: new Set() };
    this.#benches = copies.map(async (copy) => new Bench(await copy, this.#shared));
    for (const bench of this.#benches) bench.catch(() => {});
  }

  /** Start what most runs need, before it is known what there is to try. Without words, for the tests it finds. */
  prepare(words?: Command["words"]): void {
    const command = words ? { words } : this.#vitest();
    for (const bench of this.#benches) bench.then((one) => one.prepare(command, this.#share())).catch(() => {});
  }

  /** End what still runs, and remove the copies. */
  async close(): Promise<void> {
    const benches = await Promise.allSettled(this.#benches);
    const types = this.#types?.close();
    await Promise.all(benches.map(async (bench) => {
      if (bench.status === "rejected") return;
      await bench.value.close();
      // The type check reads the files of the first.
      await types;
      await bench.value.copy.remove();
    }));
  }

  /** Try them with a command of the user. */
  async withCommand(words: Command["words"], trials: Trial[], scope: Scope): Promise<void> {
    await this.#begin(trials, scope);
    await this.#with({ words }, trials, scope);
  }

  /** Get the type check ready while the tests run for the first time. */
  async #begin(trials: Trial[], { changed }: Scope): Promise<void> {
    const { copy } = await this.#benches[0]!;
    this.#types = new Types(this.#runner, copy, changed);
    for (const file of new Set(trials.filter((trial) => runsOf(trial) > 0).map(({ line }) => line.file))) this.#types.prepare(file);
  }

  async #with(command: Command, trials: Trial[], { toTry, batch }: Scope): Promise<void> {
    const { timeout, budget } = this.#options;
    const runs = trials.reduce((sum, trial) => sum + runsOf(trial), 0);
    let benches = await this.#open(Math.min(this.#jobs, runs));
    const beforeAll = () => settled(benches.map((bench) => bench.before(command, this.#share())));
    let before = await beforeAll();
    let failure = before.find(({ status }) => status !== 0);
    if (failure && benches.length > 1) {
      benches = benches.slice(0, 1);
      this.#jobs = 1;
      before = await beforeAll();
      failure = before.find(({ status }) => status !== 0);
      if (!failure) log("the command fails in several copies at once, so one at a time");
    }
    if (failure) {
      const end = failure.output.trim().split("\n").slice(-20).join("\n");
      throw new ExitError(`the command fails with every line in place:\n${end}`);
    }
    if (!command.tests && before.some(({ ran }) => ran === 0)) {
      const words = command.words(benches[0]!.copy);
      const isByName = words.some((word) => /^(-t|--testNamePattern)/.test(word));
      throw new ExitError(`the command runs no test${isByName ? '; -t takes the names of a test with " > " between them since Vitest 5' : ""}`);
    }

    const isKept = before.some(({ kept }) => kept);
    const again = isKept ? benches[0]!.again(command, eachOf(trials), this.#share()) : undefined;
    again?.catch(() => {});
    const first = Math.max(...before.map(({ took }) => took));
    const estimate = (took: number) => {
      const isSure = trials.every(({ line }) => this.#shared.sure.has(line.file));
      // What passes in a Vitest that stays runs again in a new one, unless that is sure to pass too.
      return ((took + (isKept && !isSure ? PASSING_SHARE * STARTUP : 0)) * runs) / benches.length;
    };
    let took = first;
    if (budget !== undefined && first + estimate(first) > budget) {
      // The first run in a new directory can build what later ones find in a cache, as Go's does.
      took = Math.min(first, isKept ? ((await again) ?? first) : Math.max(...(await beforeAll()).map((run) => run.took)));
    }
    if (budget !== undefined && first + estimate(took) > budget) {
      // Leaves room for runs that take longer than the first one.
      const most = Math.floor((0.8 * budget * runs) / estimate(took)) - 1;
      const batches = split(toTry, runsOf, batch, most);
      const advice = batches
        ? `run these one after another: ${batches.map((name) => `--batch ${name}`).join(", ")}`
        : "name a command that runs only the tests for these lines, or raise it";
      throw new ExitError(`${count(trials)}, about ${seconds(estimate(took))}, over the budget of ${budget / 1000}s; ${advice}`);
    }
    const options = { ...this.#share(), cost: first, timeoutMs: timeout ?? first * 2 + 10_000 };
    const prepared = (async () => {
      options.cost = took = Math.min(took, (await again) ?? took);
      log(`trying ${count(trials)}, about ${seconds(estimate(took))}${benches.length > 1 ? `, ${benches.length} at a time` : ""}`);
      return benches[0]!;
    })();
    const another = prepared.then(() => {
      const areFew = (benches.length + 1) * this.#shared.passing.size <= WORKERS;
      const isWorth = this.#options.jobs === undefined && isKept && benches.length > 1 && areFew && estimate(took) > WORTH_ANOTHER;
      return isWorth ? this.#another(command) : undefined;
    });
    const joining = [prepared, ...benches.slice(1).map((bench) => Promise.resolve(bench)), another];

    const toJudge = trials.flatMap((trial) => (trial.line.verdict === "skipped" ? trial.variants : [trial]));
    await this.#each(joining, toJudge, (bench, trial) => bench.judge(trial, command, options), (trial) => trial.variants);
    if (this.#broken.length > 0) log(`not counted, the code does not build: ${this.#broken.join(", ")}`);
  }

  /**
   * Try them with `tests`, and then what those do not notice with every other test that imports the
   * file and runs the line.
   */
  async withTests(tests: string[], trials: Trial[], scope: Scope): Promise<void> {
    await this.#begin(trials, scope);
    if (tests.length > 0) await this.#with(this.#vitest(tests), trials, scope);
    const isOpen = ({ line }: Trial) => line.verdict !== "skipped" && (tests.length === 0 || line.verdict === "survived");
    const each = trials.flatMap((trial) => [trial, ...trial.variants]);
    const open = each.filter(isOpen);
    const files = [...new Set(open.map(({ line }) => line.file))].filter((name) => /\.[cm]?[jt]sx?$/.test(name));
    const other = open.find(({ line }) => !files.includes(line.file));
    if (tests.length === 0 && other) throw cannotTell(other.line.file);
    if (files.length === 0) return;

    const [first] = (await this.#open(1)) as [Bench];
    const known = await first.related(this.#vitest(), files, this.#share());
    const importing = known ?? (await relatedTests(this.#runner, first.copy, first.cwd, files));
    if (!importing) {
      if (tests.length === 0) throw cannotTell(files.join(", "));
      log(`not tried with the other tests: this Vitest does not tell which import ${files.join(", ")}`);
      return;
    }
    const related = withoutE2e(importing);
    const found = related.length === 0 ? undefined : await this.#reached(files, each, related);
    const testsOf = (trial: Trial) => (found ? found.testsOf(trial) : { reached: false, tests: [] });
    const passed = new Set(tests);

    const { budget, timeout } = this.#options;
    const benches = await this.#open(Math.min(this.#jobs, open.length));
    const others = (trial: Trial) => testsOf(trial).tests.filter((name) => !passed.has(name));
    const about = found ? open.reduce((sum, trial) => sum + found.cost(others(trial)), 0) / benches.length : 0;
    if (budget !== undefined && ((!found?.complete && related.length > 0) || this.#elapsed() + about > budget)) {
      const what = `with every test that imports ${files.join(", ")}`;
      const long = `${found?.complete ? `about ${seconds(about)} more, ` : ""}over the budget of ${budget / 1000}s`;
      if (tests.length === 0) throw new ExitError(`${count(trials)} ${what}, ${long}; name a command that tests them after --, or raise it`);
      log(`not tried ${what}, ${long}`);
      return;
    }
    if (found) log(`trying ${open.length} of them ${tests.length > 0 ? "again " : ""}with the tests that run them, about ${seconds(about)}`);

    /** The parts of a line that no test had noticed before, which no test has run with. */
    const untried = new Set<Trial>();
    const judge: Judge = async (bench, trial) => {
      const { reached, tests: reaching } = testsOf(trial);
      const names = untried.has(trial) ? reaching : others(trial);
      if (names.length === 0) return { verdict: "survived", ...(!reached && { uncovered: true }) };
      const cost = found!.cost(names);
      // What one set of tests did not notice, the others seldom do.
      const isLikelyToPass = tests.length > 0 && !untried.has(trial);
      const options = { ...this.#share(), cost, isLikelyToPass, timeoutMs: timeout ?? cost * 3 + 10_000 };
      const result = await bench.judge(trial, this.#vitest(names), options);
      return result.verdict === "survived" && !reached ? { ...result, uncovered: true } : result;
    };
    const toJudge = trials.flatMap((trial) => (isOpen(trial) ? [trial] : trial.variants.filter((part) => tests.length === 0 || isOpen(part))));
    await this.#each(benches.map((bench) => Promise.resolve(bench)), toJudge, judge, (trial) => {
      for (const part of trial.variants) untried.add(part);
      return trial.variants;
    });
  }

  /** Find which of the tests reach each trial, in a run that notes it. */
  async #reached(files: string[], trials: Trial[], related: string[]) {
    log(`running the ${related.length} test file(s) that import ${files.join(", ")}`);
    const { budget } = this.#options;
    const timeoutMs = budget === undefined ? undefined : Math.max(1, budget - this.#elapsed());
    const benches = await this.#open(Math.min(this.#jobs, related.length));
    const inFiles = trials.filter(({ line }) => files.includes(line.file));
    const runs = await settled(benches.map(async (bench, index) => {
      const tests = related.filter((_, at) => at % benches.length === index);
      return { tests, run: await bench.probe(this.#vitest(tests), inFiles, { ...this.#share(), timeoutMs, everyFailure: true }) };
    }));
    const reports = runs.flatMap(({ tests, run }) => (run && run !== "timeout" ? [{ tests, run }] : []));
    const took = new Map(reports.flatMap(({ run }) => Object.entries(run.took)));
    const failing = related.filter((name) => reports.some(({ run }) => run.failing.includes(name)));
    if (failing.length > 0) log(`left out, failing without a change: ${failing.join(", ")}`);
    const startup = this.#shared.keeps ? 0 : STARTUP;
    const { workers = WORKERS } = this.#share();
    const byReport = (names: string[]) => {
      const each = names.map((name) => took.get(name) ?? 0);
      return each.length === 0 ? 0 : startup + Math.max(...each, each.reduce((a, b) => a + b, 0) / workers);
    };
    // The report leaves out some of what it takes to load the test files.
    const scale = Math.max(1, ...reports.map(({ tests, run }) => run.ms / Math.max(1, byReport(tests))));
    const usable = related.filter((name) => took.has(name) && !failing.includes(name));
    const reaching = (trial: Trial) => {
      const each = reports.map(({ run }) => run.reached.get(trial));
      return each.every((names) => names !== undefined) ? new Set(each.flatMap((names) => [...names])) : undefined;
    };
    return {
      /** Whether it finished within the budget. */
      complete: reports.length === runs.length,
      testsOf: (trial: Trial) => {
        const names = reaching(trial);
        return { reached: names?.size !== 0, tests: usable.filter((name) => !names || names.has(name)) };
      },
      /** About how long a run of the tests takes, in milliseconds. */
      cost: (names: string[]) => byReport(names) * scale,
    };
  }

  #vitest(tests?: string[]): Command {
    const bail = this.#options.everyFailure ? [] : ["--bail=1"];
    return { words: () => ["vitest", "run", NO_TYPE_CHECK, ...bail], ...(tests && { tests }) };
  }

  #elapsed = () => Date.now() - this.#started;

  /** The share of the workers for each of the benches. */
  #share = (): Pick<RunOptions, "workers"> => (this.#jobs > 1 ? { workers: Math.max(1, Math.floor(WORKERS / this.#jobs)) } : {});

  #open(jobs: number): Promise<Bench[]> {
    return settled(this.#benches.slice(0, jobs));
  }

  /** One more bench, unless the command fails there. */
  async #another(command: Command): Promise<Bench | undefined> {
    const copy = (await this.#benches[0]!).copy.another();
    const bench = copy.then((one) => new Bench(one, this.#shared));
    this.#benches.push(bench);
    const { status } = await (await bench).before(command, this.#share());
    return status === 0 ? bench : undefined;
  }

  /**
   * Judge the trials, each on the next bench that is free, and then the parts of each that a test
   * needs: a line reported as a whole needs a test before its parts are worth trying. Each bench
   * joins when it is ready.
   */
  async #each(joining: Promise<Bench | undefined>[], trials: Trial[], judge: Judge, partsOf: (trial: Trial) => Trial[]): Promise<void> {
    const next = (trial: Trial) => (trial.line.verdict === "survived" ? skip(trial.variants) : partsOf(trial));
    await this.#pool(joining, trials, judge, next);
    const benches = (await settled(joining)).filter((bench) => bench !== undefined);
    await settled(benches.map((bench) => bench.confirm()));
    const doubtful = [...this.#shared.afresh];
    const isLine = (trial: Trial) => trials.includes(trial);
    await this.#pool(joining, doubtful.filter(isLine), judge, (trial) => (trial.line.verdict === "survived" ? skip(trial.variants) : []));
    await this.#pool(joining, doubtful.filter((trial) => !isLine(trial) && trial.line.verdict !== "skipped"), judge, () => []);
    this.#shared.afresh.clear();
  }

  async #pool(joining: Promise<Bench | undefined>[], trials: Trial[], judge: Judge, next: (trial: Trial) => Trial[]): Promise<void> {
    const queue = new Queue(trials);
    const stopping = (error: unknown): never => {
      queue.stop();
      throw error;
    };
    const checks: Promise<void>[] = [];
    await settled(joining.map(async (joined) => {
      const bench = await joined;
      for (let trial = bench && (await queue.take()); bench && trial; trial = await queue.take()) {
        const one = trial;
        const result = await judge(bench, one);
        // The bench goes on while the type check runs.
        const check = this.#settle(one, result).then(() => queue.done(next(one))).catch(stopping);
        check.catch(() => {});
        checks.push(check);
      }
    }).map((worker) => worker.catch(stopping)));
    await settled(checks);
  }

  async #settle(trial: Trial, { broken, ...result }: Awaited<ReturnType<Judge>>): Promise<void> {
    const { line } = trial;
    const isWorse = result.verdict === "survived" && (await this.#isWorse(trial));
    delete line.failed;
    Object.assign(line, isWorse ? { verdict: "types" } : result);
    if (broken) this.#broken.push(broken);
  }

  /** Whether the type check finds something wrong with it. */
  #isWorse(trial: Trial): Promise<boolean> {
    const isWorse = this.#worse.get(trial) ?? this.#types!.worsens(trial.line.file, trial.mutated);
    this.#worse.set(trial, isWorse);
    return isWorse;
  }
}

const seconds = (ms: number) => `${Math.ceil(ms / 1000)}s`;

const cannotTell = (files: string) => new ExitError(`cannot tell which tests run ${files}; name a command after --`);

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
