import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { Git } from "./git.ts";

/** Entries of node_modules that tools and package managers write to while they run. */
const WRITTEN = /^\.(vite|vitest|cache|experimental|pnpm|modules\.yaml|package-lock\.json|yarn-)/;

/** What a script that pnpm writes to node_modules/.bin starts, from the directory of the script. */
const STARTED = /\$basedir\w*"?\/'?([^"'\n]+)/g;

/**
 * A temporary checkout of one commit, or of the original's files as they are, in a repository of its
 * own that borrows the original's objects. What Git ignores in the original, such as build output, is
 * linked to.
 */
export class Copy {
  readonly dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "karaburi-")));
  readonly git = new Git(this.dir);
  /** The ID of the commit it has, which only its own repository knows for the original's files. */
  readonly commit: string;
  readonly #original: Git;

  /** `known` is a copy whose repository has the commit. */
  constructor(original: Git, commit?: string, known?: Copy) {
    this.#original = original;
    try {
      const format = original.run(["rev-parse", "--show-object-format"]).trim();
      this.git.run(["init", "-q", "--template=", `--object-format=${format}`]);
      const gitDir = path.join(this.dir, ".git");
      const objects = original.run(["rev-parse", "--git-path", "objects"]).trim();
      fs.mkdirSync(path.join(gitDir, "objects/info"), { recursive: true });
      const alternates = [path.resolve(original.root, objects), ...(known ? [path.join(known.dir, ".git/objects")] : [])];
      fs.writeFileSync(path.join(gitDir, "objects/info/alternates"), `${alternates.join("\n")}\n`);
      fs.appendFileSync(path.join(gitDir, "config"), "[core]\n\thooksPath = /dev/null\n\tfsmonitor = false\n");
      this.commit = commit ?? this.#commitOriginal();
      this.git.run(["checkout", "-q", "--detach", this.commit]);
      this.#linkIgnored();
    } catch (error) {
      this.remove();
      throw error;
    }
  }

  /** Another copy of the same files. */
  another(): Copy {
    return new Copy(this.#original, this.commit, this);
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
  }

  /** Whether the commit has a regular file of this name. Writing to a link would change its target. */
  hasFile(name: string): boolean {
    const entries = this.git.names(["--literal-pathspecs", "ls-files", "-s", "-z", "--", name]);
    return entries.some((entry) => entry.startsWith("100") && entry.endsWith(`\t${name}`));
  }

  read(name: string): string {
    return fs.readFileSync(path.join(this.dir, name), "utf8");
  }

  write(name: string, text: string): void {
    fs.writeFileSync(path.join(this.dir, name), text);
  }

  remove(): void {
    fs.rmSync(this.dir, { recursive: true, force: true, maxRetries: 3 });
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

  #linkIgnored(): void {
    const { root } = this.#original;
    const ignored = this.#original.names(["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z"]);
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
    const script = fs.readFileSync(source, "utf8");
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
