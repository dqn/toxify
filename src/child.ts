import { type ChildProcess, spawn } from "node:child_process";
import { ExitError } from "./errors.ts";

export type Output = { status: number | null; output: string; timedOut: boolean };

// pnpm installs before it runs a script when it finds node_modules changed, as it is in the copy.
const NO_INSTALL = { npm_config_verify_deps_before_run: "false", pnpm_config_verify_deps_before_run: "false" };

/** Runs commands one at a time, and stops the running one when this process is told to stop. */
export class Runner {
  #child: ChildProcess | undefined;
  #signal: NodeJS.Signals | undefined;

  constructor() {
    for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"] as const) {
      process.on(signal, () => {
        this.#kill(this.#signal ? "SIGKILL" : signal);
        this.#signal ??= signal;
      });
    }
  }

  get signal(): NodeJS.Signals | undefined {
    return this.#signal;
  }

  /** Signals the running command and what it started, which share a process group. */
  #kill(signal: NodeJS.Signals): void {
    if (!this.#child?.pid) return;
    try {
      process.kill(-this.#child.pid, signal);
    } catch (error) {
      // macOS answers EPERM for a group in which every process has already ended.
      if (!["ESRCH", "EPERM"].includes((error as NodeJS.ErrnoException).code ?? "")) throw error;
    }
  }

  async run(
    command: string,
    args: string[],
    cwd: string,
    options: { env?: Record<string, string>; timeoutMs?: number } = {},
  ): Promise<Output> {
    // Lets a signal that arrived during synchronous work reach its handler.
    await new Promise((resolve) => setImmediate(resolve));
    if (this.#signal) throw new Interrupted(this.#signal);
    const child = spawn(command, args, {
      cwd,
      env: { ...process.env, ...NO_INSTALL, ...options.env, PWD: cwd },
      detached: true,
      stdio: ["ignore", "pipe", "pipe"],
    });
    this.#child = child;
    const chunks: Buffer[] = [];
    child.stdout.on("data", (chunk) => chunks.push(chunk));
    child.stderr.on("data", (chunk) => chunks.push(chunk));
    let timedOut = false;
    const timer = options.timeoutMs && setTimeout(() => {
      timedOut = true;
      this.#kill("SIGKILL");
    }, options.timeoutMs);
    const status = await new Promise<number | null>((resolve, reject) => {
      child.on("error", (error) => reject(new ExitError(`could not run ${command}: ${error.message}`)));
      // What it leaves running can keep its output open, which would hold back the close event.
      child.on("exit", () => this.#kill("SIGKILL"));
      child.on("close", resolve);
    }).finally(() => {
      clearTimeout(timer || undefined);
      this.#child = undefined;
    });
    if (this.#signal) throw new Interrupted(this.#signal);
    return { status, output: Buffer.concat(chunks).toString(), timedOut };
  }
}

export class Interrupted extends Error {
  readonly signal: NodeJS.Signals;

  constructor(signal: NodeJS.Signals) {
    super(`stopped by ${signal}`);
    this.signal = signal;
  }
}
