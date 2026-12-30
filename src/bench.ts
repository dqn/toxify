import fs from "node:fs";
import path from "node:path";
import { buildError } from "./build.ts";
import type { Runner } from "./child.ts";
import type { Copy } from "./copy.ts";
import { short, summary } from "./describe.ts";
import { log } from "./errors.ts";
import { KeptVitest, vitestArguments } from "./kept-vitest.ts";
import { probed } from "./probe.ts";
import type { Line, Trial } from "./trials.ts";
import type { Reply, RunRequest } from "./vitest-process.ts";
import { type Failure, findUp, readRun, reportingTo, runVitest } from "./vitest.ts";

/** The words of a command in a copy, and test files to run with it, relative to the root. */
export type Command = { words: (copy: Copy) => string[]; tests?: string[] };
export type Result = Pick<Line, "verdict" | "failed"> & { broken?: string };
export type RunOptions = {
  timeoutMs?: number | undefined;
  /** How many share the machine. */
  workers?: number | undefined;
  /** About how long a run takes without a change, in milliseconds, once it is known. */
  cost?: number;
  /** Whether it is likely to pass, and so to run twice where a Vitest that stays cannot tell for sure. */
  isLikelyToPass?: boolean;
  everyFailure?: boolean;
};
/** What failed, and how many tests ran, are undefined where the command does not tell. */
type Run = { status: number | null; output: string; timedOut: boolean; failed: Failure[] | undefined; ran: number | undefined };
type Report = Reply & { ms: number };
export type Before = Run & { took: number; kept: boolean };
/** Which test files reach each trial, or undefined where that cannot be told. */
export type Reached = Map<Trial, Set<string> | undefined>;

/** What the benches of a run have in common. */
export type Shared = {
  runner: Runner;
  /** Where to run, relative to the root of the copy. */
  directory: string;
  isVitest: boolean;
  /** Whether a Vitest that stays gives the same results as a new one, as far as is known. */
  keeps: boolean;
  /** The files whose changes a Vitest that stays has shown to see, and which nothing but the tests loads. */
  sure: Set<string>;
  /** The test files that pass in a Vitest that stays, without a change. */
  passing: Set<string>;
  /** The trials to run in a new Vitest, since nothing shows that their tests still passed in the one that noticed them. */
  afresh: Set<Trial>;
};

/**
 * How long a run may take, in milliseconds, to be tried in a Vitest that stays when what passes there
 * has to run again in a new one. That saves about half a second a run.
 */
const WORTH_KEEPING = 3000;

const ranOutOfTime = (failed: Failure[] | undefined) =>
  failed !== undefined && failed.length > 0 && failed.every(({ message }) => /timed out in \d+ms/.test(message));

/** A copy to try things in, one at a time. */
export class Bench {
  readonly copy: Copy;
  readonly cwd: string;
  readonly #shared: Shared;
  readonly #env: Record<string, string>;
  #kept: { key: string; vitest: KeptVitest } | undefined;
  /** The files written since the Vitest that stays ran last. */
  readonly #written = new Set<string>();
  /** What the Vitest that stays noticed, and with which test files, unless those passed in it later. */
  #noticed: { trial: Trial; tests: string[]; command: Command; options: RunOptions }[] = [];

  constructor(copy: Copy, shared: Shared) {
    this.copy = copy;
    // Another command can need what it built before to be fast.
    if (shared.isVitest) copy.record();
    this.cwd = path.join(copy.dir, shared.directory);
    this.#shared = shared;
    const bin = findUp(this.cwd, "node_modules/.bin");
    this.#env = bin ? { PATH: `${bin}${path.delimiter}${process.env.PATH}` } : {};
  }

  #write(name: string, text: string): void {
    this.copy.write(name, text, { keepTime: this.#shared.isVitest });
    this.#written.add(name);
  }

  /** Undo what the tests did to the files, so that each run starts with the same ones. */
  async #restore(): Promise<void> {
    for (const name of await this.copy.restore()) this.#written.add(name);
  }

  async close(): Promise<void> {
    const kept = this.#kept;
    this.#kept = undefined;
    await kept?.vitest.close();
  }

  /** Start the Vitest that stays, if the command can run in one, before there is something to run. */
  async prepare(command: Command, options: RunOptions): Promise<void> {
    await this.#open(command, options);
  }

  /** Run the command without a change, and tell how long that takes, and whether it was in a Vitest that stays. */
  async before(command: Command, options: RunOptions): Promise<Before> {
    const kept = await this.#runKept(command, options);
    if (kept && kept !== "timeout" && kept.passed) {
      for (const name in kept.took) this.#shared.passing.add(name);
      return { status: 0, output: "", timedOut: false, failed: [], ran: kept.ran, took: kept.ms, kept: true };
    }
    const started = Date.now();
    const run = await this.#run(command, options);
    if (kept && run.status === 0) await this.#keepNoMore();
    return { ...run, took: Date.now() - started, kept: false };
  }

  /**
   * Run it once more in the Vitest that stays, which shows whether it can stay, and whether it sees
   * changes to the files of the trials. Returns how long that took.
   */
  async again(command: Command, trials: Trial[], options: RunOptions): Promise<number | undefined> {
    const probe = await this.probe(command, trials, options);
    if (probe && probe !== "timeout" && probe.passed) return probe.ms;
    const plain = await this.#runKept(command, options);
    if (plain && plain !== "timeout" && plain.passed) return plain.ms;
    await this.#keepNoMore();
    return undefined;
  }

  /** The test files that import any of the files, or undefined when this Vitest cannot tell. */
  async related(command: Command, files: string[], options: RunOptions): Promise<string[] | undefined> {
    return (await this.#open(command, options))?.related(files);
  }

  /**
   * Run the command without a change, apart from calls in the files of the trials that note which
   * tests reach them. Undefined when it names no test files and cannot run in a Vitest that stays.
   */
  async probe(command: Command, trials: Trial[], options: RunOptions): Promise<(Report & { reached: Reached }) | "timeout" | undefined> {
    const out = path.join(this.copy.dir, ".git/karaburi-reached");
    const byFile = [...Map.groupBy(trials, ({ line }) => line.file)].map(([name, inFile]) => {
      const text = this.copy.read(name);
      return { name, inFile, text, probe: probed(name, text, inFile.map(({ at }) => at), out) };
    });
    try {
      for (const { name, probe } of byFile) if (probe) this.#write(name, probe.text);
      const run = (await this.#runKept(command, options)) ?? (await this.#report(command, options));
      if (!run || run === "timeout") return run;
      for (const name in run.took) if (run.repeats && !run.failing.includes(name)) this.#shared.passing.add(name);
      const reached: Reached = new Map();
      for (const { name, inFile, probe } of byFile) {
        const byTrial = probe?.reached();
        if (probe?.loaded() && run.repeats) this.#shared.sure.add(name);
        inFile.forEach((trial, index) => {
          const names = byTrial?.[index];
          reached.set(trial, names && new Set([...names].map((test) => path.relative(this.copy.dir, test).split(path.sep).join("/"))));
        });
      }
      return { ...run, reached };
    } finally {
      for (const { name, text } of byFile) this.#write(name, text);
      fs.rmSync(out, { force: true });
    }
  }

  /** What the tests say of the trial. */
  async judge(trial: Trial, command: Command, options: RunOptions): Promise<Result> {
    const { line: { file, line, change }, mutated } = trial;
    const { sure, afresh } = this.#shared;
    const text = this.copy.read(file);
    this.#write(file, mutated);
    try {
      const isWorth = sure.has(file) || (!options.isLikelyToPass && (options.cost ?? 0) < WORTH_KEEPING);
      const kept = !afresh.delete(trial) && isWorth ? await this.#runKept(command, options) : undefined;
      if (kept === "timeout") return { verdict: "timeout" };
      // Otherwise a new Vitest can notice more, such as a change to what the config loads.
      if (kept?.passed && kept.repeats && sure.has(file)) return { verdict: "survived" };
      const isTimeOut = ranOutOfTime(kept?.failed);
      if (kept && !kept.passed && !isTimeOut && await this.#passes(kept.failing, trial, text, command, options)) {
        this.#noticed.push({ trial, tests: kept.failing, command, options });
        if (kept.repeats) sure.add(file);
        return { verdict: "killed", failed: kept.failed };
      }
      let result = await this.#run(command, options);
      // A test under load can run out of time once.
      if (!isTimeOut && ranOutOfTime(result.failed)) result = await this.#run(command, options);
      if (result.timedOut) return { verdict: "timeout" };
      if (result.status === 0) return { verdict: "survived" };
      const error = buildError(result.output);
      if (error) return { verdict: "skipped", broken: `${file}:${line}${change ? ` ${summary(change)}` : ""} (${short(error)})` };
      return { verdict: "killed", ...(result.failed && { failed: result.failed }) };
    } finally {
      this.#write(file, text);
    }
  }

  /**
   * Make sure that what the Vitest that stays noticed is not due to an earlier run in it: its tests
   * still pass without a change. Otherwise, those trials are to be judged again, without it.
   */
  async confirm(): Promise<void> {
    const last = this.#noticed.at(-1);
    if (!last) return;
    const tests = [...new Set(this.#noticed.flatMap((one) => one.tests))];
    const kept = await this.#runKept({ ...last.command, tests }, last.options);
    if (!kept || kept === "timeout" || !kept.passed) await this.#keepNoMore();
  }

  #doubtNoticed(): void {
    for (const { trial } of this.#noticed) this.#shared.afresh.add(trial);
    this.#noticed = [];
  }

  /** Whether the test files pass in the Vitest that stays without the change, which it puts back. */
  async #passes(tests: string[], { line: { file }, mutated }: Trial, text: string, command: Command, options: RunOptions): Promise<boolean> {
    if (tests.length === 0) return false;
    const unknown = tests.filter((name) => !this.#shared.passing.has(name));
    if (unknown.length === 0) return true;
    this.#write(file, text);
    const kept = await this.#runKept({ ...command, tests: unknown }, options);
    if (kept && kept !== "timeout" && kept.passed) {
      for (const name of unknown) this.#shared.passing.add(name);
      return true;
    }
    if (kept && kept !== "timeout") await this.#keepNoMore();
    this.#write(file, mutated);
    return false;
  }

  async #keepNoMore(): Promise<void> {
    if (this.#shared.keeps) log("starting Vitest for each run, since the tests fail in one that keeps running");
    this.#shared.keeps = false;
    this.#doubtNoticed();
    await this.close();
  }

  /** Undefined when the command cannot run in a Vitest that stays. */
  async #open(command: Command, { workers }: RunOptions): Promise<KeptVitest | undefined> {
    const args = this.#shared.keeps ? vitestArguments(this.#words(command, workers)) : undefined;
    if (!args) return undefined;
    const key = JSON.stringify(args);
    if (this.#kept && this.#kept.key !== key) await this.close();
    if (!this.#kept) {
      this.#written.clear();
      this.#kept = { key, vitest: new KeptVitest(this.#shared.runner, { root: this.copy.dir, cwd: this.cwd, env: this.#env, args }) };
    }
    return this.#kept.vitest;
  }

  async #report({ tests }: Command, { workers, timeoutMs }: RunOptions): Promise<Report | "timeout" | undefined> {
    if (!tests) return undefined;
    const started = Date.now();
    const args = workers === undefined ? [] : [`--maxWorkers=${workers}`];
    const report = await runVitest(this.#shared.runner, { root: this.copy.dir, cwd: this.cwd, files: tests, args, ...(timeoutMs && { timeoutMs }) });
    const ms = Date.now() - started;
    await this.#restore();
    if (!report) return "timeout";
    const { failed, took, tests: { length: ran } } = report;
    return { passed: failed.size === 0, took: Object.fromEntries(took), failing: [...failed], failed: [], ran, repeats: false, ms };
  }

  async #runKept(command: Command, options: RunOptions): Promise<Report | "timeout" | undefined> {
    const vitest = await this.#open(command, options);
    if (!vitest) return undefined;
    const request: RunRequest = { changed: [...this.#written], ...(command.tests && { tests: command.tests }), everyFailure: options.everyFailure ?? false };
    this.#written.clear();
    const started = Date.now();
    const result = await vitest.run(request, { timeoutMs: options.timeoutMs, cpuMs: this.#cpuLimit(command, options) });
    const ms = Date.now() - started;
    await this.#restore();
    if (typeof result === "string") {
      this.#kept = undefined;
      this.#doubtNoticed();
      if (result === "ended") this.#shared.keeps = false;
      return result === "ended" ? undefined : result;
    }
    if (result.passed) {
      this.#noticed = this.#noticed.filter(({ tests }) => !tests.every((name) => name in result.took));
    }
    return { ...result, ms };
  }

  /** What is far over what the test files compute without a change, which a loop without an end soon is. */
  #cpuLimit({ tests }: Command, { cost, workers = Number.POSITIVE_INFINITY }: RunOptions): number | undefined {
    if (cost === undefined) return undefined;
    return 3000 + 3 * cost * Math.min(workers, tests?.length ?? this.#shared.passing.size);
  }

  /** The words of the command, with a share of the workers for Vitest. */
  #words(command: Command, workers: number | undefined): string[] {
    const words = command.words(this.copy);
    const isShared = workers !== undefined && reportingTo("", words) && !words.some((word) => word.startsWith("--maxWorkers"));
    return isShared ? [...words, `--maxWorkers=${workers}`] : words;
  }

  async #run(command: Command, { timeoutMs, workers }: RunOptions): Promise<Run> {
    const report = path.join(this.copy.dir, ".git/karaburi-report.json");
    fs.rmSync(report, { force: true });
    const words = [...this.#words(command, workers), ...(command.tests ?? []).map((name) => path.join(this.copy.dir, name))];
    const reporting = reportingTo(report, words);
    const [name, ...args] = (reporting ?? words) as [string, ...string[]];
    const result = await this.#shared.runner.run(name, args, this.cwd, { env: this.#env, ...(timeoutMs && { timeoutMs }) });
    await this.#restore();
    const read = reporting && readRun(report, this.copy.dir);
    return { ...result, failed: read?.failed, ran: read?.ran };
  }
}
