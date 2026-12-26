import { spawnSync } from "node:child_process";
import { ExitError } from "./errors.ts";

export class Git {
  /** Where its commands run: the root of a work tree. */
  readonly root: string;
  readonly #env: Record<string, string>;

  constructor(root: string, env: Record<string, string> = {}) {
    this.root = root;
    this.#env = env;
  }

  static containing(directory: string): Git {
    return new Git(new Git(directory).run(["rev-parse", "--show-toplevel"]).trim());
  }

  #spawn(args: string[], input?: string) {
    return spawnSync("git", args, { cwd: this.root, env: { ...process.env, ...this.#env }, encoding: "utf8", input, maxBuffer: 1024 ** 3 });
  }

  try(args: string[]): string | undefined {
    const result = this.#spawn(args);
    return result.status === 0 ? result.stdout : undefined;
  }

  run(args: string[], input?: string): string {
    const result = this.#spawn(args, input);
    if (result.status !== 0) {
      throw new ExitError(`git ${args[0]} failed: ${(result.stderr || String(result.error)).trim()}`);
    }
    return result.stdout;
  }

  /** The names a command prints with `-z`. */
  names(args: string[]): string[] {
    return this.run(args).split("\0").filter(Boolean);
  }
}

/** Forget the repository Git names to the hooks it runs, which every Git command would act on. */
export function forgetHookRepository(): void {
  const { stdout } = spawnSync("git", ["rev-parse", "--local-env-vars"], { encoding: "utf8" });
  for (const name of (stdout ?? "").split("\n").filter(Boolean)) delete process.env[name];
}
