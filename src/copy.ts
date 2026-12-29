import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { Git } from "./git.ts";

/** Four take half as long as one, and more do not help. */
const CHECKOUT_WORKERS = Math.min(4, os.availableParallelism());

/** Entries of node_modules that tools and package managers write to while they run. */
const WRITTEN = /^\.(vite|vitest|cache|experimental|pnpm|modules\.yaml|package-lock\.json|yarn-)/;

type Times = Map<string, number>;

/** What a script that pnpm writes to node_modules/.bin starts, from the directory of the script. */
const STARTED = /\$basedir\w*"?\/'?([^"'\n]+)/g;

/**
 * A temporary checkout of one commit, or of the original's files as they are, in a repository of its
 * own that borrows the original's objects. What Git ignores in the original, such as build output, is
 * linked to, and files keep their times, so that they are not newer than what was built from them.
 */
export class Copy {
  readonly dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "karaburi-")));
  readonly git = new Git(this.dir);
  /** The ID of the commit it has, which only its own repository knows for the original's files. */
  readonly commit: string;
  readonly #original: Git;
  /** What Git ignores in the original, and the scripts of pnpm there that were read so far. */
  readonly #ignored: Promise<string[]>;
  readonly #scripts: Map<string, string>;
  /** When the files that are the same in the original were written there, in seconds. */
  readonly #timesThere: Promise<Times>;
  #times: Times = new Map();

  static create(original: Git, commit?: string): Promise<Copy> {
    return new Copy(original, commit).#fill();
  }

  /** Copies of the same files, made at the same time. */
  static several(original: Git, commit: string | undefined, count: number): Promise<Copy>[] {
    const first = new Copy(original, commit);
    return [first.#fill(), ...Array.from({ length: count - 1 }, () => first.another())];
  }

  /** `known` is a copy whose repository has the commit. */
  private constructor(original: Git, commit?: string, known?: Copy) {
    this.#original = original;
    try {
      const format = original.run(["rev-parse", "--show-object-format"]).trim();
      this.git.run(["init", "-q", "--template=", `--object-format=${format}`]);
      const gitDir = path.join(this.dir, ".git");
      const objects = original.run(["rev-parse", "--git-path", "objects"]).trim();
      fs.mkdirSync(path.join(gitDir, "objects/info"), { recursive: true });
      const alternates = [path.resolve(original.root, objects), ...(known ? [path.join(known.dir, ".git/objects")] : [])];
      fs.writeFileSync(path.join(gitDir, "objects/info/alternates"), `${alternates.join("\n")}\n`);
      fs.appendFileSync(path.join(gitDir, "config"), `[core]\n\thooksPath = /dev/null\n\tfsmonitor = false\n[checkout]\n\tworkers = ${CHECKOUT_WORKERS}\n`);
      this.commit = commit ?? this.#commitOriginal();
      const ignored = ["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z"];
      this.#ignored = known ? known.#ignored : original.wait(ignored).then((names) => names.split("\0").filter(Boolean));
      this.#ignored.catch(() => {});
      this.#scripts = known ? known.#scripts : new Map();
      this.#timesThere = known ? known.#timesThere : this.#readTimes(commit);
      this.#timesThere.catch(() => {});
    } catch (error) {
      fs.rmSync(this.dir, { recursive: true, force: true, maxRetries: 3 });
      throw error;
    }
  }

  async #fill(): Promise<this> {
    try {
      await this.git.wait(["checkout", "-q", "--detach", this.commit]);
      this.#times = await this.#timesThere;
      this.#keepTimes(this.#times.keys());
      this.#linkIgnored(await this.#ignored);
      return this;
    } catch (error) {
      await this.remove();
      throw error;
    }
  }

  /** Another copy of the same files. */
  async another(): Promise<Copy> {
    return new Copy(this.#original, this.commit, this).#fill();
  }

  /** Make `files` what they are in `commit`, deleting the ones it does not have. */
  setFiles(commit: string, files: string[]): void {
    const inCommit = new Set(this.git.names(["ls-tree", "-r", "-z", "--name-only", "--full-tree", commit]));
    const present = files.filter((name) => inCommit.has(name));
    if (present.length > 0) {
      this.git.run(
        ["--literal-pathspecs", "checkout", "-q", commit, "--pathspec-from-file=-", "--pathspec-file-nul"],
        present.join("\0"),
      );
    }
    for (const name of files) {
      if (!inCommit.has(name)) fs.rmSync(path.join(this.dir, name), { force: true });
    }
    this.#keepTimes(present);
  }

  /** Whether the commit has a regular file of this name. Writing to a link would change its target. */
  hasFile(name: string): boolean {
    return this.filesAmong([name]).length > 0;
  }

  /** The names that are ones of regular files in the commit. */
  filesAmong(names: string[]): string[] {
    if (names.length === 0) return [];
    const entries = this.git.names(["--literal-pathspecs", "ls-files", "-s", "-z", "--", ...names]);
    const files = new Set(entries.filter((entry) => entry.startsWith("100")).map((entry) => entry.slice(entry.indexOf("\t") + 1)));
    return names.filter((name) => files.has(name));
  }

  read(name: string): string {
    return fs.readFileSync(path.join(this.dir, name), "utf8");
  }

  /** With `keepTime`, a tool that only builds what is newer than its output does not see the change. */
  write(name: string, text: string, { keepTime = false } = {}): void {
    fs.writeFileSync(path.join(this.dir, name), text);
    if (keepTime) this.#keepTimes([name]);
  }

  async remove(): Promise<void> {
    await fs.promises.rm(this.dir, { recursive: true, force: true, maxRetries: 3 });
  }

  /** `commit` is undefined for the original's files as they are. */
  async #readTimes(commit: string | undefined): Promise<Times> {
    const differing = commit ? await this.#original.wait(["diff", "--no-renames", "--name-only", "-z", commit]) : "";
    const others = new Set(differing.split("\0"));
    const entries = (await this.git.wait(["ls-tree", "-r", "-z", "--full-tree", this.commit])).split("\0");
    const times: Times = new Map();
    for (const entry of entries) {
      const name = entry.slice(entry.indexOf("\t") + 1);
      if (!entry.startsWith("100") || others.has(name)) continue;
      const stat = fs.lstatSync(path.join(this.#original.root, name), { throwIfNoEntry: false });
      if (stat?.isFile()) times.set(name, stat.mtimeMs / 1000);
    }
    return times;
  }

  #keepTimes(names: Iterable<string>): void {
    for (const name of names) {
      const time = this.#times.get(name);
      if (time !== undefined) fs.utimesSync(path.join(this.dir, name), time, time);
    }
  }

  /** Commit the original's files, other than ignored ones, to this repository alone. */
  #commitOriginal(): string {
    const { root } = this.#original;
    const gitDir = path.join(this.dir, ".git");
    const index = path.resolve(root, this.#original.run(["rev-parse", "--git-path", "index"]).trim());
    const ownIndex = path.join(gitDir, "original-index");
    if (fs.existsSync(index)) fs.copyFileSync(index, ownIndex);
    const git = new Git(root, {
      GIT_INDEX_FILE: ownIndex,
      GIT_OBJECT_DIRECTORY: path.join(gitDir, "objects"),
      // A split index would be written in part to the original's directory.
      GIT_CONFIG_COUNT: "1",
      GIT_CONFIG_KEY_0: "core.splitIndex",
      GIT_CONFIG_VALUE_0: "false",
    });
    git.run(["add", "-A"]);
    const tree = git.run(["write-tree"]).trim();
    const head = git.run(["rev-parse", "--verify", "HEAD^{commit}"]).trim();
    const author = ["-c", "user.name=karaburi", "-c", "user.email=karaburi"];
    return this.git.run([...author, "commit-tree", tree, "-p", head, "-m", "The files as they are"]).trim();
  }

  #linkIgnored(ignored: string[]): void {
    const { root } = this.#original;
    for (const entry of ignored) {
      const name = entry.replace(/\/$/, "");
      const from = path.join(root, name);
      const to = path.join(this.dir, name);
      if (fs.existsSync(to) || !fs.existsSync(path.dirname(to))) continue;
      if (path.basename(name) === "node_modules" && fs.lstatSync(from).isDirectory()) this.#linkModules(from, to);
      else fs.symlinkSync(from, to);
    }
  }

  /** Link to each package, or to the copy's own when it is a package of the workspace. */
  #linkModules(from: string, to: string): void {
    fs.mkdirSync(to);
    for (const entry of fs.readdirSync(from, { withFileTypes: true })) {
      if (WRITTEN.test(entry.name)) continue;
      const source = path.join(from, entry.name);
      const target = path.join(to, entry.name);
      if (/^(@.*|\.bin)$/.test(entry.name) && entry.isDirectory()) this.#linkModules(source, target);
      else if (path.basename(from) === ".bin" && entry.isFile() && this.#writeScript(source, target)) continue;
      else if (fs.existsSync(source)) fs.symlinkSync(this.#inWorkspace(source) ?? source, target);
    }
  }

  /**
   * Have a script of pnpm start the copy's own package when it is one of the workspace, and otherwise
   * what it starts in the original: the copy has no node_modules/.pnpm. False for any other file.
   */
  #writeScript(source: string, target: string): boolean {
    const script = this.#scripts.get(source) ?? fs.readFileSync(source, "utf8");
    this.#scripts.set(source, script);
    const started = script.startsWith("#!/bin/sh") && [...script.matchAll(STARTED)].at(-1)?.[1];
    if (!started) return false;
    const program = path.resolve(path.dirname(source), started);
    const ours = fs.existsSync(program) && this.#inWorkspace(program) !== undefined;
    const original = `'${source.replaceAll("'", `'\\''`)}'`;
    fs.writeFileSync(target, ours ? script : `#!/bin/sh\nexec ${original} "$@"\n`, { mode: 0o755 });
    return true;
  }

  #inWorkspace(source: string): string | undefined {
    const relative = path.relative(this.#original.root, fs.realpathSync(source));
    const segments = relative.split(path.sep);
    if (segments[0] === ".." || path.isAbsolute(relative) || segments.includes("node_modules")) return undefined;
    return path.join(this.dir, relative);
  }
}
