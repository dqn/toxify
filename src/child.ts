import { type ChildProcess, execFile, spawn } from "node:child_process";
import { ExitError } from "./errors.ts";

export type Output = { status: number | null; output: string; timedOut: boolean };

// pnpm installs before it runs a script when it finds node_modules changed, as it is in the copy.
const NO_INSTALL = { npm_config_verify_deps_before_run: "false", pnpm_config_verify_deps_before_run: "false" };

/** Runs commands, and stops the running ones when this process is told to stop. */
export class Runner {
  readonly #children = new Set<ChildProcess>();
  #signal: NodeJS.Signals | undefined;

  constructor() {
    for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"] as const) {
      process.on(signal, () => {
        for (const child of this.#children) kill(child, this.#signal ? "SIGKILL" : signal);
        this.#signal ??= signal;
      });
    }
  }

  get signal(): NodeJS.Signals | undefined {
    return this.#signal;
  }

  readonly #throwIfStopped = (): void => {
    if (this.#signal) throw new Interrupted(this.#signal);
  };

  /** Start a program that stays, to exchange messages with. */
  start(command: string, args: string[], cwd: string, env: Record<string, string>): Started {
    this.#throwIfStopped();
    const child = spawn(command, args, {
      cwd,
      env: { ...process.env, ...NO_INSTALL, ...env, PWD: cwd },
      detached: true,
      stdio: ["ignore", "ignore", "ignore", "ipc"],
    });
    this.#children.add(child);
    child.on("exit", () => {
      kill(child, "SIGKILL");
      this.#children.delete(child);
    });
    return new Started(child, this.#throwIfStopped);
  }

  async run(
    command: string,
    args: string[],
    cwd: string,
    options: { env?: Record<string, string>; timeoutMs?: number } = {},
  ): Promise<Output> {
    // Lets a signal that arrived during synchronous work reach its handler.
    await new Promise((resolve) => setImmediate(resolve));
    this.#throwIfStopped();
    const child = spawn(command, args, {
      cwd,
      env: { ...process.env, ...NO_INSTALL, ...options.env, PWD: cwd },
      detached: true,
      stdio: ["ignore", "pipe", "pipe"],
    });
    this.#children.add(child);
    const chunks: Buffer[] = [];
    child.stdout.on("data", (chunk) => chunks.push(chunk));
    child.stderr.on("data", (chunk) => chunks.push(chunk));
    let timedOut = false;
    const timer = options.timeoutMs && setTimeout(() => {
      timedOut = true;
      kill(child, "SIGKILL");
    }, options.timeoutMs);
    const status = await new Promise<number | null>((resolve, reject) => {
      child.on("error", (error) => reject(new ExitError(`could not run ${command}: ${error.message}`)));
      // What it leaves running can keep its output open, which would hold back the close event.
      child.on("exit", () => kill(child, "SIGKILL"));
      child.on("close", resolve);
    }).finally(() => {
      clearTimeout(timer || undefined);
      this.#children.delete(child);
    });
    this.#throwIfStopped();
    return { status, output: Buffer.concat(chunks).toString(), timedOut };
  }
}

/** All of them, once each has ended, so that nothing runs on after the first one that fails. */
export async function settled<T extends readonly unknown[]>(promises: T): Promise<{ -readonly [K in keyof T]: Awaited<T[K]> }> {
  const results = await Promise.allSettled(promises);
  return results.map((result) => {
    if (result.status === "rejected") throw result.reason;
    return result.value;
  }) as { -readonly [K in keyof T]: Awaited<T[K]> };
}

/** How long an answer may take, in milliseconds, and how long all processes of the program may compute for it. */
export type Limits = { timeoutMs?: number | undefined; cpuMs?: number | undefined };

/** How often to look at how long a program that does not answer has computed. */
const LOOK = 500;

/** How long the processes of a group have computed, in milliseconds, or undefined when ps does not tell. */
async function computed(group: number): Promise<number | undefined> {
  const output = await new Promise<string>((resolve) => {
    execFile("ps", ["-A", "-o", "pgid=,time="], (error, stdout) => resolve(error ? "" : stdout));
  });
  const times = [...output.matchAll(/^\s*(\d+)\s+(?:(\d+)-)?([\d:.]+)\s*$/gm)].filter(([, id]) => Number(id) === group);
  if (times.length === 0) return undefined;
  const seconds = times.map(([, , days = "0", time]) => Number(days) * 86_400 + time!.split(":").reduce((sum, part) => sum * 60 + Number(part), 0));
  return seconds.reduce((a, b) => a + b, 0) * 1000;
}

/** A program that stays, and answers one message at a time. */
export class Started {
  readonly #child: ChildProcess;
  readonly #ended: Promise<"ended">;
  readonly #interrupted: () => void;

  /** `interrupted` throws when this process is told to stop. */
  constructor(child: ChildProcess, interrupted: () => void) {
    this.#child = child;
    this.#interrupted = interrupted;
    this.#ended = new Promise((resolve) => {
      child.on("error", () => resolve("ended"));
      child.on("exit", () => resolve("ended"));
    });
  }

  /** The answer, or what happens instead. It ends the program when there is no answer within the limits. */
  async ask<Request extends object | string, Reply>(message: Request, limits: Limits = {}): Promise<Reply | "timeout" | "ended"> {
    await new Promise((resolve) => setImmediate(resolve));
    this.#interrupted();
    const reply = await this.#exchange<Request, Reply>(message, limits);
    this.#interrupted();
    return reply;
  }

  async stop(): Promise<void> {
    kill(this.#child, "SIGKILL");
    await this.#ended;
  }

  /** Have it end itself after a last message, also when this process is told to stop. */
  async end(message: object | string, timeoutMs: number): Promise<void> {
    await this.#exchange(message, { timeoutMs });
  }

  async #exchange<Request extends object | string, Reply>(message: Request, { timeoutMs, cpuMs }: Limits): Promise<Reply | "timeout" | "ended"> {
    let timer: NodeJS.Timeout | undefined;
    let looking: NodeJS.Timeout | undefined;
    let answered: ((reply: Reply) => void) | undefined;
    const reply = await Promise.race([
      this.#ended,
      new Promise<Reply>((resolve) => {
        answered = resolve;
        this.#child.on("message", answered);
        // It ends when the program does before it reads the message.
        if (this.#child.connected) this.#child.send(message, () => {});
      }),
      new Promise<"timeout">((resolve) => {
        if (timeoutMs !== undefined) timer = setTimeout(resolve, timeoutMs, "timeout");
      }),
      new Promise<"timeout">((resolve) => {
        if (cpuMs === undefined) return;
        let before: number | undefined;
        looking = setInterval(async () => {
          const now = await computed(this.#child.pid!);
          before ??= now;
          if (now !== undefined && now - before! > cpuMs) resolve("timeout");
        }, LOOK);
      }),
    ]);
    clearTimeout(timer);
    clearInterval(looking);
    this.#child.off("message", answered!);
    if (reply === "timeout") {
      kill(this.#child, "SIGKILL");
      await this.#ended;
    }
    return reply;
  }
}

/** Signals a command and what it started, which share a process group. */
function kill({ pid }: ChildProcess, signal: NodeJS.Signals): void {
  if (!pid) return;
  try {
    process.kill(-pid, signal);
  } catch (error) {
    // macOS answers EPERM for a group in which every process has already ended.
    if (!["ESRCH", "EPERM"].includes((error as NodeJS.ErrnoException).code ?? "")) throw error;
  }
}

export class Interrupted extends Error {
  readonly signal: NodeJS.Signals;

  constructor(signal: NodeJS.Signals) {
    super(`stopped by ${signal}`);
    this.signal = signal;
  }
}
