import fs from "node:fs";
import path from "node:path";
import { buildError } from "./build.ts";
import { type Runner, settled } from "./child.ts";
import type { Copy } from "./copy.ts";
import { short, summary } from "./describe.ts";
import { log } from "./errors.ts";
import { KeptVitest, vitestArguments } from "./kept-vitest.ts";
import type { Line, Trial } from "./trials.ts";
import { typeErrors } from "./typecheck.ts";
import { type Failure, findUp, readFailures, reportingTo } from "./vitest.ts";

/** The words of a command in a copy, and test files to run with it, relative to the root. */
export type Command = { words: (copy: Copy) => string[]; tests?: string[] };
export type Result = Pick<Line, "verdict" | "failed"> & { broken?: string };
export type RunOptions = {
  timeoutMs?: number;
  /** How many share the machine. */
  workers?: number | undefined;
  /** Whether to run it in a Vitest that stays, where that is possible. */
  keep?: boolean;
};
type Run = { status: number | null; output: string; timedOut: boolean; failed: Failure[] | undefined };

/** What the benches of a run have in common. */
export type Shared = {
  runner: Runner;
  /** Where to run, relative to the root of the copy. */
  directory: string;
  /** The file and those to type-check with it. */
  typedWith: (file: string) => string[];
  /** Whether a Vitest that stays gives the same results as a new one, as far as is known. */
  keeps: boolean;
};

export const TYPED = /\.[cm]?tsx?$/;

const ranOutOfTime = (failed: Failure[] | undefined) =>
  failed !== undefined && failed.length > 0 && failed.every(({ message }) => /timed out in \d+ms/.test(message));

/**
 * How long a run may take, in milliseconds, to be tried in a Vitest that stays. That saves about half a
 * second a run, and what passes runs again in a new one.
 */
export const WORTH_KEEPING = 3000;

/** A copy to try things in, one at a time. */
export class Bench {
  readonly copy: Copy;
  readonly cwd: string;
  readonly #shared: Shared;
  readonly #env: Record<string, string>;
  /** The type errors of each file as it is. */
  readonly #known = new Map<string, Set<string>>();
  #kept: { key: string; vitest: KeptVitest } | undefined;
  /** The files written since the Vitest that stays ran last. */
  readonly #written = new Set<string>();
  /** The test files that pass in a Vitest that stays, without a change. */
  readonly #passing = new Set<string>();
  /** What the Vitest that stays noticed, and with which test files, unless those passed in it later. */
  #noticed: { trial: Trial; tests: string[]; command: Command; options: RunOptions }[] = [];
  /** Those to try in a new Vitest, since nothing shows that their tests still passed in the one that noticed them. */
  readonly #afresh = new Set<Trial>();

  constructor(copy: Copy, shared: Shared) {
    this.copy = copy;
    this.cwd = path.join(copy.dir, shared.directory);
    this.#shared = shared;
    const bin = findUp(this.cwd, "node_modules/.bin");
    this.#env = bin ? { PATH: `${bin}${path.delimiter}${process.env.PATH}` } : {};
  }

  another(): Bench {
    return new Bench(this.copy.another(), this.#shared);
  }

  write(name: string, text: string): void {
    this.copy.write(name, text);
    this.#written.add(name);
  }

  async close(): Promise<void> {
    const kept = this.#kept;
    this.#kept = undefined;
    await kept?.vitest.close();
  }

  /** Run the command without a change, and tell how long a later run of it takes, and whether in a Vitest that stays. */
  async before(command: Command, options: RunOptions): Promise<Run & { took: number; kept: boolean }> {
    const started = Date.now();
    const kept = await this.#runKept(command, options);
    if (kept && kept !== "timeout" && kept.passed) {
      const again = Date.now();
      if (again - started > WORTH_KEEPING) {
        this.#shared.keeps = false;
        await this.close();
        return { status: 0, output: "", timedOut: false, failed: [], took: again - started, kept: false };
      }
      const second = await this.#runKept(command, options);
      if (second && second !== "timeout" && second.passed) {
        for (const name of kept.ran) this.#passing.add(name);
        return { status: 0, output: "", timedOut: false, failed: [], took: Date.now() - again, kept: true };
      }
    }
    const start = kept ? Date.now() : started;
    const run = await this.#run(command, options);
    const took = Date.now() - start;
    if (kept && run.status === 0) await this.#keepNoMore();
    return { ...run, took, kept: false };
  }

  /** What happens with the trial. Without a command, only the type check can tell. */
  async judge(trial: Trial, command: Command | undefined, options: RunOptions): Promise<Result> {
    const { line: { file, line, change }, mutated } = trial;
    const text = this.copy.read(file);
    this.write(file, mutated);
    try {
      const kept = command && !this.#afresh.delete(trial) ? await this.#runKept(command, options) : undefined;
      if (kept === "timeout") return { verdict: "timeout" };
      if (command && kept && !kept.passed && !ranOutOfTime(kept.failed) && await this.#passes(kept.failing, trial, text, command, options)) {
        this.#noticed.push({ trial, tests: kept.failing, command, options });
        return { verdict: "killed", failed: kept.failed };
      }
      // A new Vitest can notice more, such as a change to what the config loads.
      const [result, errors] = await settled([
        command && this.#runTwice(command, options),
        kept?.passed ? this.#typeErrors(file) : undefined,
      ]);
      if (result?.timedOut) return { verdict: "timeout" };
      if (result && result.status !== 0) {
        const error = buildError(result.output);
        if (error) return { verdict: "skipped", broken: `${file}:${line}${change ? ` ${summary(change)}` : ""} (${short(error)})` };
        return { verdict: "killed", ...(result.failed && { failed: result.failed }) };
      }
      return { verdict: await this.#isNew(errors ?? await this.#typeErrors(file), file, text) ? "types" : "survived" };
    } finally {
      this.write(file, text);
    }
  }

  /**
   * Make sure that what the Vitest that stays noticed is not due to an earlier run in it: its tests
   * still pass without a change. Otherwise, it gives the trials to judge again, without it.
   */
  async doubtful(): Promise<Trial[]> {
    const last = this.#noticed.at(-1);
    if (last) {
      const tests = [...new Set(this.#noticed.flatMap((one) => one.tests))];
      const kept = await this.#runKept({ ...last.command, tests }, last.options);
      if (!kept || kept === "timeout" || !kept.passed) await this.#keepNoMore();
    }
    return [...this.#afresh];
  }

  #doubtNoticed(): void {
    for (const { trial } of this.#noticed) this.#afresh.add(trial);
    this.#noticed = [];
  }

  /** Whether the test files pass in the Vitest that stays without the change, which it puts back. */
  async #passes(tests: string[], { line: { file }, mutated }: Trial, text: string, command: Command, options: RunOptions): Promise<boolean> {
    if (tests.length === 0) return false;
    const unknown = tests.filter((name) => !this.#passing.has(name));
    if (unknown.length === 0) return true;
    this.write(file, text);
    const kept = await this.#runKept({ ...command, tests: unknown }, options);
    if (kept && kept !== "timeout" && kept.passed) {
      for (const name of unknown) this.#passing.add(name);
      return true;
    }
    if (kept && kept !== "timeout") await this.#keepNoMore();
    this.write(file, mutated);
    return false;
  }

  async #keepNoMore(): Promise<void> {
    if (this.#shared.keeps) log("starting Vitest for each run, since the tests fail in one that keeps running");
    this.#shared.keeps = false;
    this.#doubtNoticed();
    await this.close();
  }

  /** Undefined when the command cannot run in a Vitest that stays. */
  async #runKept(command: Command, { timeoutMs, workers, keep }: RunOptions) {
    if (!keep || !this.#shared.keeps) return undefined;
    const args = vitestArguments(this.#words(command, workers));
    if (!args) return undefined;
    const key = JSON.stringify(args);
    if (this.#kept?.key !== key) {
      await this.close();
      this.#written.clear();
      this.#kept = { key, vitest: new KeptVitest(this.#shared.runner, { root: this.copy.dir, cwd: this.cwd, env: this.#env, args }) };
    }
    const changed = [...this.#written];
    this.#written.clear();
    const result = await this.#kept.vitest.run({ changed, tests: command.tests }, timeoutMs);
    if (typeof result === "string") {
      this.#kept = undefined;
      this.#doubtNoticed();
    } else if (result.passed) {
      const passed = new Set(result.ran);
      this.#noticed = this.#noticed.filter(({ tests }) => !tests.every((name) => passed.has(name)));
    }
    if (result === "ended") this.#shared.keeps = false;
    return result === "ended" ? undefined : result;
  }

  /** The words of the command, with a share of the workers for Vitest. */
  #words(command: Command, workers: number | undefined): string[] {
    const words = command.words(this.copy);
    const isShared = workers !== undefined && reportingTo("", words) && !words.some((word) => word.startsWith("--maxWorkers"));
    return isShared ? [...words, `--maxWorkers=${workers}`] : words;
  }

  /** A test under load can run out of time once. */
  async #runTwice(command: Command, options: RunOptions): Promise<Run> {
    const run = await this.#run(command, options);
    return ranOutOfTime(run.failed) ? this.#run(command, options) : run;
  }

  async #run(command: Command, { timeoutMs, workers }: RunOptions): Promise<Run> {
    const report = path.join(this.copy.dir, ".git/karaburi-report.json");
    fs.rmSync(report, { force: true });
    const words = [...this.#words(command, workers), ...(command.tests ?? []).map((name) => path.join(this.copy.dir, name))];
    const reporting = reportingTo(report, words);
    const [name, ...args] = (reporting ?? words) as [string, ...string[]];
    const result = await this.#shared.runner.run(name, args, this.cwd, { env: this.#env, ...(timeoutMs && { timeoutMs }) });
    return { ...result, failed: reporting && readFailures(report, this.copy.dir) };
  }

  /** The type errors of the file as it is in the copy. */
  async #typeErrors(file: string): Promise<string[]> {
    if (!TYPED.test(file)) return [];
    const errors = await typeErrors(this.#shared.runner, this.copy.dir, this.#shared.typedWith(file));
    return errors.map((error) => JSON.stringify(error));
  }

  /** Whether any of the type errors is not one of the file with `text`, which it leaves there. */
  async #isNew(errors: string[], file: string, text: string): Promise<boolean> {
    if (errors.length === 0) return false;
    if (!this.#known.has(file)) {
      this.write(file, text);
      this.#known.set(file, new Set(await this.#typeErrors(file)));
    }
    return errors.some((error) => !this.#known.get(file)!.has(error));
  }
}
