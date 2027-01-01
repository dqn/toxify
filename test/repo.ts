import { type ChildProcess, execFileSync, spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const project = path.resolve(import.meta.dirname, "..");
const cli = path.join(project, "target/release/karaburi");
/** The installed packages of each repository: this project's, or those of another Vitest to run the tests with. */
const modules = process.env.KARABURI_TEST_MODULES || path.join(project, "node_modules");

export type Result = { status: number | null; stdout: string; stderr: string };

/** A disposable Git repository whose node_modules is `modules`. */
export class Repo {
  readonly #home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "karaburi-test-")));
  readonly dir = path.join(this.#home, "repo");
  /** The temporary directory of the runs. */
  readonly tmp = path.join(this.#home, "tmp");
  /** What the runs keep for later ones. */
  readonly cache = path.join(this.#home, "cache");

  constructor(files: Record<string, string>) {
    fs.mkdirSync(this.dir);
    fs.mkdirSync(this.tmp);
    this.git("init", "-q", "-b", "main");
    this.git("config", "user.name", "test");
    this.git("config", "user.email", "test@example.com");
    fs.symlinkSync(modules, path.join(this.dir, "node_modules"));
    this.commit({ ".gitignore": "node_modules\n", "package.json": '{"type":"module"}\n', ...files });
  }

  git(...args: string[]): string {
    return execFileSync("git", args, { cwd: this.dir, encoding: "utf8" }).trim();
  }

  read(name: string): string {
    return fs.readFileSync(path.join(this.dir, name), "utf8");
  }

  write(files: Record<string, string | null>): void {
    for (const [name, text] of Object.entries(files)) {
      const file = path.join(this.dir, name);
      if (text === null) {
        fs.rmSync(file);
        continue;
      }
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, text);
    }
  }

  commit(files: Record<string, string | null>): void {
    this.write(files);
    this.git("add", "-A");
    this.git("commit", "-q", "-m", "change");
  }

  start(args: string[], cwd = ".", env: Record<string, string> = {}): { child: ChildProcess; result: Promise<Result> } {
    const child = spawn(cli, args, {
      cwd: path.join(this.dir, cwd),
      env: { ...process.env, TMPDIR: this.tmp, KARABURI_CACHE: this.cache, ...env },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (chunk) => (stdout += chunk));
    child.stderr.on("data", (chunk) => (stderr += chunk));
    const result = new Promise<Result>((resolve) => {
      child.on("close", (status) => resolve({ status, stdout, stderr }));
    });
    return { child, result };
  }

  /** Runs to the end. One that prints nothing with --json fails the test with what it wrote to stderr. */
  async run(args: string[], cwd?: string, env?: Record<string, string>): Promise<Result> {
    const result = await this.start(args, cwd, env).result;
    if (args.includes("--json") && result.stdout === "") {
      throw new Error(`karaburi ${args.join(" ")} ended with ${result.status}:\n${result.stderr}`);
    }
    return result;
  }

  /** What the runs leave in their temporary directory, which they delete after they end. */
  async left(): Promise<string[]> {
    for (let tries = 0; tries < 200 && fs.readdirSync(this.tmp).length > 0; tries++) await new Promise((resolve) => setTimeout(resolve, 50));
    return fs.readdirSync(this.tmp);
  }

  /** The running processes whose command line names this repository or a copy of it, apart from the one that deletes a copy. */
  processes(): string[] {
    const { stdout } = spawnSync("ps", ["-axo", "command"], { encoding: "utf8" });
    return stdout.split("\n").filter((line) => line.includes(this.#home) && !/^(\/bin\/sh -c )?rm -rf /.test(line));
  }

  [Symbol.dispose](): void {
    fs.rmSync(this.#home, { recursive: true, force: true, maxRetries: 5 });
  }
}
