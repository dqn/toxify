import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { Git } from "./git.ts";

/** Entries of node_modules that tools and package managers write to while they run. */
const WRITTEN = /^\.(vite|vitest|cache|experimental|pnpm|modules\.yaml|package-lock\.json|yarn-)/;

/**
 * A temporary checkout of one commit, in a repository of its own that borrows the original's
 * objects. What Git ignores in the original, such as build output, is linked to.
 */
export class Copy {
  readonly dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "prove-red-")));
  readonly #git = new Git(this.dir);
  readonly #original: Git;

  constructor(original: Git, commit: string) {
    this.#original = original;
    try {
      const format = original.run(["rev-parse", "--show-object-format"]).trim();
      this.#git.run(["init", "-q", "--template=", `--object-format=${format}`]);
      const gitDir = path.join(this.dir, ".git");
      const objects = original.run(["rev-parse", "--git-path", "objects"]).trim();
      fs.mkdirSync(path.join(gitDir, "objects/info"), { recursive: true });
      fs.writeFileSync(path.join(gitDir, "objects/info/alternates"), `${path.resolve(original.root, objects)}\n`);
      fs.appendFileSync(path.join(gitDir, "config"), "[core]\n\thooksPath = /dev/null\n\tfsmonitor = false\n");
      this.#git.run(["checkout", "-q", "--detach", commit]);
      this.#linkIgnored();
    } catch (error) {
      this.remove();
      throw error;
    }
  }

  /** Make `files` what they are in `commit`, deleting the ones it does not have. */
  setFiles(commit: string, files: string[]): void {
    const inCommit = new Set(this.#git.names(["ls-tree", "-r", "-z", "--name-only", "--full-tree", commit]));
    const present = files.filter((name) => inCommit.has(name));
    if (present.length > 0) {
      this.#git.run(
        ["--literal-pathspecs", "checkout", "-q", commit, "--pathspec-from-file=-", "--pathspec-file-nul"],
        present.join("\0"),
      );
    }
    for (const name of files) {
      if (!inCommit.has(name)) fs.rmSync(path.join(this.dir, name), { force: true });
    }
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
      else if (fs.existsSync(source)) fs.symlinkSync(this.#inWorkspace(source) ?? source, target);
    }
  }

  #inWorkspace(source: string): string | undefined {
    const relative = path.relative(this.#original.root, fs.realpathSync(source));
    const segments = relative.split(path.sep);
    if (segments[0] === ".." || path.isAbsolute(relative) || segments.includes("node_modules")) return undefined;
    return path.join(this.dir, relative);
  }
}
