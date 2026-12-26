import path from "node:path";
import type { Limits, Runner, Started } from "./child.ts";
import type { RelatedRequest, Reply, Request, RunRequest } from "./vitest-process.ts";
import { type Failure, inOrder, reportingTo } from "./vitest.ts";

const PROCESS = path.join(import.meta.dirname, `vitest-process${path.extname(import.meta.filename)}`);

/** Subcommands that do something other than run tests once. */
const OTHER = /^(watch|dev|bench|list|init|doctor)$/;

/** How long it may take to end what the global setup of the tests started. */
const CLOSING = 10_000;

/** The arguments a command gives to the Vitest of the current directory, or undefined for another command. */
export function vitestArguments(command: string[]): string[] | undefined {
  const at = command.findIndex((word) => /^vitest(\.mjs)?$/.test(path.basename(word)));
  if (at === -1 || !reportingTo("", command)) return undefined;
  if (!/^(|node|npx|yarn|pnpm|pnpm exec)$/.test(command.slice(0, at).join(" "))) return undefined;
  const args = command.slice(at + 1);
  return OTHER.test(args[0] ?? "") ? undefined : args;
}

/**
 * A Vitest that stays between runs, which saves the start of one for each. It runs the test files in
 * new processes or threads each time, so what stays is the config, the global setup, and the
 * transformed files that did not change. File names, given and returned, are relative to the root.
 */
export class KeptVitest {
  readonly #process: Started;
  readonly #root: string;

  constructor(runner: Runner, { root, cwd, env, args }: { root: string; cwd: string; env: Record<string, string>; args: string[] }) {
    this.#root = root;
    this.#process = runner.start(process.execPath, [PROCESS, ...args], cwd, env);
  }

  #absolute = (names: string[]) => names.map((name) => path.join(this.#root, name));
  #relative = (names: string[]) => names.map((name) => path.relative(this.#root, name).split(path.sep).join("/"));

  /** Run the tests. "ended" is for one that cannot run them. */
  async run(request: RunRequest, limits: Limits): Promise<Reply | "timeout" | "ended"> {
    const { changed, tests } = request;
    const absolute: Request = { ...request, changed: this.#absolute(changed), ...(tests && { tests: this.#absolute(tests) }) };
    const reply = await this.#process.ask<Request, Reply>(absolute, limits);
    if (typeof reply === "string") return reply;
    const failed = reply.failed.map(({ file, line, name, message }): Failure => ({
      file: this.#relative([file])[0]!,
      line,
      name,
      message: (message.trim().split("\n")[0] ?? "").replaceAll(this.#root + path.sep, ""),
    }));
    const took = Object.fromEntries(Object.entries(reply.took).map(([name, ms]) => [this.#relative([name])[0]!, ms]));
    return { ...reply, took, failing: this.#relative(reply.failing), failed: inOrder(failed) };
  }

  /** The test files that import any of the files, themselves or through others. */
  async related(files: string[]): Promise<string[] | undefined> {
    const reply = await this.#process.ask<RelatedRequest, string[]>({ related: this.#absolute(files) });
    return typeof reply === "string" ? undefined : this.#relative(reply);
  }

  async close(): Promise<void> {
    await this.#process.end("close" satisfies Request, CLOSING);
  }
}
