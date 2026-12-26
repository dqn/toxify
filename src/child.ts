import { type ChildProcess, spawn } from "node:child_process";

export type Output = { status: number | null; output: string };

// pnpm installs before it runs a script when it finds node_modules changed, as it is in the copy.
const NO_INSTALL = { npm_config_verify_deps_before_run: "false", pnpm_config_verify_deps_before_run: "false" };

/** Runs commands one at a time, and stops the running one when this process is told to stop. */
export class Runner {
  #child: ChildProcess | undefined;
  #signal: NodeJS.Signals | undefined;

  constructor() {
    for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"] as const) {
      process.on(signal, () => {
        this.#child?.kill(this.#signal ? "SIGKILL" : signal);
        this.#signal ??= signal;
      });
    }
  }

  get signal(): NodeJS.Signals | undefined {
    return this.#signal;
  }

  async run(command: string, args: string[], cwd: string): Promise<Output> {
    // Lets a signal that arrived during synchronous work reach its handler.
    await new Promise((resolve) => setImmediate(resolve));
    if (this.#signal) throw new Interrupted(this.#signal);
    const child = spawn(command, args, {
      cwd,
      env: { ...process.env, ...NO_INSTALL, PWD: cwd },
      stdio: ["ignore", "pipe", "pipe"],
    });
    this.#child = child;
    const chunks: Buffer[] = [];
    child.stdout.on("data", (chunk) => chunks.push(chunk));
    child.stderr.on("data", (chunk) => chunks.push(chunk));
    const status = await new Promise<number | null>((resolve, reject) => {
      child.on("error", reject);
      child.on("close", resolve);
    });
    this.#child = undefined;
    if (this.#signal) throw new Interrupted(this.#signal);
    return { status, output: Buffer.concat(chunks).toString() };
  }
}

export class Interrupted extends Error {
  readonly signal: NodeJS.Signals;

  constructor(signal: NodeJS.Signals) {
    super(`stopped by ${signal}`);
    this.signal = signal;
  }
}
