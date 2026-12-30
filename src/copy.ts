import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { log } from "./errors.ts";
import { Git } from "./git.ts";

/** Four take half as long as one, and more do not help. */
const CHECKOUT_WORKERS = Math.min(4, os.availableParallelism());

/** Entries of node_modules that tools and package managers write to while they run. */
const WRITTEN = /^\.(vite|vitest|cache|experimental|pnpm|modules\.yaml|package-lock\.json|yarn-)/;

/** An ignored directory with more than either is linked to: it can hold whole checkouts, or a cache. */
const MOST_ENTRIES = 2000;
const MOST_BYTES = 200_000_000;

/** What is Git's own, or installed, where tools write what they keep between runs. */
const LEFT_ALONE = new Set([".git", "node_modules"]);

const DIRECTORY = "directory";

type Times = Map<string, number>;

/** What Git ignores, with what to copy, parents first, unless it is to be linked to. */
type Ignored = { name: string; entries?: { name: string; stat: fs.Stats }[] | undefined };

/** What a script that pnpm writes to node_modules/.bin starts, from the directory of the script. */
const STARTED = /\$basedir\w*"?\/'?([^"'\n]+)/g;

/**
 * A temporary checkout of one commit, or of the original's files as they are, in a repository of its
 * own that borrows the original's objects. It has what Git ignores in the original too, such as build
 * output, and files keep their times, so that they are not newer than what was built from them.
 */
export class Copy {
  readonly dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "karaburi-")));
  readonly git = new Git(this.dir);
  /** The ID of the commit it has, which only its own repository knows for the original's files. */
  readonly commit: string;
  readonly #original: Git;
  /** What Git ignores in the original, and the scripts of pnpm there that were read so far. */
  readonly #ignored: Promise<Ignored[]>;
  readonly #scripts: Map<string, string>;
  /** When the files that are the same in the original were written there, in seconds. */
  readonly #timesThere: Promise<Times>;
  #times: Times = new Map();
  /** What tells whether a file or a directory has changed since `record`, parents first. */
  #recorded: Map<string, string> | undefined;
  readonly #texts = new Map<string, { text: string; keepTime: boolean }>();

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
      this.#ignored = known ? known.#ignored : listIgnored(original);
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
      await this.#addIgnored(await this.#ignored);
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
    const present = new Set(this.#checkOut(commit, files));
    for (const name of files) {
      if (!present.has(name)) fs.rmSync(path.join(this.dir, name), { force: true });
    }
  }

  /** Returns those that the commit has. */
  #checkOut(commit: string, files: string[]): string[] {
    const inCommit = new Set(this.git.names(["ls-tree", "-r", "-z", "--name-only", "--full-tree", commit]));
    const present = files.filter((name) => inCommit.has(name));
    if (present.length > 0) {
      this.git.run(
        ["--literal-pathspecs", "checkout", "-q", commit, "--pathspec-from-file=-", "--pathspec-file-nul"],
        present.join("\0"),
      );
    }
    this.#keepTimes(present);
    return present;
  }

  /** Remember the files as they are now, for `restore`. */
  record(): void {
    this.#recorded = this.#scan();
  }

  /**
   * Undo what others than this did to the files since `record`, which has to be before `setFiles`.
   * Returns the names of the files and directories.
   */
  async restore(): Promise<string[]> {
    const recorded = this.#recorded;
    if (!recorded) return [];
    const found = this.#scan();
    const changed = [...new Set([...recorded.keys(), ...found.keys()])].filter((name) => recorded.get(name) !== found.get(name));
    if (changed.length === 0) return [];
    for (const name of changed) fs.rmSync(path.join(this.dir, name), { recursive: true, force: true, maxRetries: 3 });
    const lost = new Set(changed.filter((name) => recorded.has(name)));
    for (const name of lost) if (recorded.get(name) === DIRECTORY && !LEFT_ALONE.has(path.basename(name))) fs.mkdirSync(path.join(this.dir, name));
    for (const one of await this.#ignored) {
      if (one.entries) await this.#addEntries(one.entries.filter(({ name }) => lost.has(name)));
      else if (lost.has(one.name)) await this.#addIgnored([one]);
    }
    this.#checkOut(this.commit, [...lost].filter((name) => recorded.get(name) !== DIRECTORY));
    for (const name of lost) {
      const own = this.#texts.get(name);
      if (own) this.write(name, own.text, own);
      else recorded.set(name, this.#stateOf(name));
    }
    return changed;
  }

  #scan(): Map<string, string> {
    const found = new Map<string, string>();
    const directories = [""];
    for (const directory of directories) {
      for (const entry of fs.readdirSync(path.join(this.dir, directory), { withFileTypes: true })) {
        const name = directory ? `${directory}/${entry.name}` : entry.name;
        found.set(name, entry.isDirectory() ? DIRECTORY : this.#stateOf(name));
        if (entry.isDirectory() && !LEFT_ALONE.has(entry.name)) directories.push(name);
      }
    }
    return found;
  }

  #stateOf(name: string): string {
    const stat = fs.lstatSync(path.join(this.dir, name), { throwIfNoEntry: false });
    if (stat?.isDirectory()) return DIRECTORY;
    return stat ? `${stat.ino} ${stat.size} ${stat.ctimeMs}` : "";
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
    this.#texts.set(name, { text, keepTime });
    this.#recorded?.set(name, this.#stateOf(name));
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

  async #addIgnored(ignored: Ignored[]): Promise<void> {
    for (const { name, entries } of ignored) {
      const from = path.join(this.#original.root, name);
      const to = path.join(this.dir, name);
      if (fs.existsSync(to) || !fs.existsSync(path.dirname(to))) continue;
      if (entries) await this.#addEntries(entries);
      else if (isModules(from)) this.#linkModules(from, to);
      else fs.symlinkSync(from, to);
    }
  }

  async #addEntries(entries: NonNullable<Ignored["entries"]>): Promise<void> {
    const directories = entries.filter(({ stat }) => stat.isDirectory());
    for (const { name } of directories) fs.mkdirSync(path.join(this.dir, name), { recursive: true });
    await Promise.all(entries.map(async ({ name, stat }) => {
      const from = path.join(this.#original.root, name);
      const to = path.join(this.dir, name);
      if (stat.isSymbolicLink()) this.#link(from, to);
      if (!stat.isFile()) return;
      try {
        await fs.promises.copyFile(from, to, fs.constants.COPYFILE_FICLONE);
        fs.utimesSync(to, stat.mtimeMs / 1000, stat.mtimeMs / 1000);
      } catch {
        // It can be gone by now, or not be readable.
        fs.rmSync(to, { force: true });
        this.#link(from, to);
      }
    }));
    for (const { name, stat } of directories) fs.utimesSync(path.join(this.dir, name), stat.mtimeMs / 1000, stat.mtimeMs / 1000);
  }

  /** Link to what `source` is, or to the copy's own when it is in the workspace. */
  #link(source: string, target: string): void {
    if (fs.existsSync(source)) fs.symlinkSync(this.#inWorkspace(source) ?? source, target);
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
      else this.#link(source, target);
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

const isModules = (dir: string) => path.basename(dir) === "node_modules" && fs.lstatSync(dir).isDirectory();

async function listIgnored(original: Git): Promise<Ignored[]> {
  const names = await original.wait(["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z"]);
  const ignored: Ignored[] = [];
  let within: string | undefined;
  for (const listed of names.split("\0").filter(Boolean)) {
    if (within && listed.startsWith(within)) continue;
    if (listed.endsWith("/")) within = listed;
    const name = listed.replace(/\/$/, "");
    ignored.push({ name, entries: path.basename(name) === "node_modules" ? undefined : entriesOf(original.root, name) });
  }
  const linked = ignored.filter(({ name, entries }) => !entries && path.basename(name) !== "node_modules");
  if (linked.length > 0) {
    log(`linked to, not copied, so what a test writes there stays in the checkout: ${linked.map(({ name }) => name).join(", ")}`);
  }
  return ignored;
}

/** Undefined when it is too large to copy, or cannot be read. */
function entriesOf(root: string, top: string): Ignored["entries"] {
  const entries: NonNullable<Ignored["entries"]> = [];
  const names = [top];
  let bytes = 0;
  try {
    for (const name of names) {
      const stat = fs.lstatSync(path.join(root, name), { throwIfNoEntry: false });
      if (!stat) continue;
      entries.push({ name, stat });
      bytes += stat.size;
      if (entries.length > MOST_ENTRIES || bytes > MOST_BYTES) return undefined;
      if (stat.isDirectory()) for (const child of fs.readdirSync(path.join(root, name))) names.push(`${name}/${child}`);
    }
  } catch {
    return undefined;
  }
  return entries;
}
