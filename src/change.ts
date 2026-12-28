import path from "node:path";
import { ExitError } from "./errors.ts";
import { type FileKind, fileKind, mocksDir } from "./files.ts";
import type { Git } from "./git.ts";

export type Range = {
  label: string;
  /** Commit IDs. */
  base: string;
  head: string;
};

export type Change = Range & {
  /** Files to revert, relative to the repository root. */
  reverted: string[];
  /** Changed files left as they are, other than tests. */
  kept: string[];
  /** Those of them that no option keeps, but that look like helpers of tests. */
  helpers: string[];
  /** Line numbers each changed test file gains. */
  addedLines: Map<string, Set<number>>;
};

function defaultBase(git: Git): string {
  const remoteHead = git.try(["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])?.trim();
  const candidates = [remoteHead, "origin/main", "origin/master", "main", "master"];
  const found = candidates.find((ref) => ref && git.try(["rev-parse", "--verify", "-q", `${ref}^{commit}`]));
  if (!found) throw new ExitError("no default branch found; name a commit or a <base>..<head> range");
  return found;
}

const mergeBase = (git: Git, a: string, b: string): string => git.run(["merge-base", a, b]).trim();

function endpoints(git: Git, spec: string): [base: string, head: string] {
  const range = /^(.*?)\.\.\.?(.*)$/.exec(spec);
  if (range) {
    const head = git.run(["rev-parse", "--verify", `${range[2] || "HEAD"}^{commit}`]).trim();
    return [mergeBase(git, range[1] || "HEAD", head), head];
  }
  const [commit, parent] = git.run(["rev-list", "--parents", "-n", "1", spec, "--"]).trim().split(" ");
  if (!commit || !parent) {
    throw new ExitError(`${spec} has no parent here; in a shallow clone, fetch more history`);
  }
  return [parent, commit];
}

/** The commits a commit or a range names, or what HEAD adds to the default branch. */
export function committed(git: Git, spec: string | undefined): Range {
  const label = spec ?? `${defaultBase(git)}...HEAD`;
  const [base, head] = endpoints(git, label);
  return { label, base, head };
}

/** What the files in the checkout, committed or not, add to a commit. No commit holds them. */
export function inCheckout(git: Git, since = defaultBase(git)): Omit<Range, "head"> {
  return { label: `the checkout since ${since}`, base: mergeBase(git, since, "HEAD") };
}

export function addedLines(git: Git, base: string, head: string, file: string): Set<number> {
  const lines = new Set<number>();
  const diff = git.run([
    "--literal-pathspecs", "diff", "-U0", "--inter-hunk-context=0", "--no-renames", "--no-ext-diff", "--no-color",
    base, head, "--", file,
  ]);
  for (const [, start, count] of diff.matchAll(/^@@ -\S+ \+(\d+)(?:,(\d+))? @@/gm)) {
    for (let i = 0; i < Number(count ?? 1); i++) lines.add(Number(start) + i);
  }
  return lines;
}

/** The lines each file gains that the change only moves there, as `git diff --color-moved` tells. */
export function movedLines(git: Git, base: string, head: string): Map<string, Set<number>> {
  const colors = ["-c", "color.diff.new=green", "-c", "color.diff.newMoved=blue", "-c", "core.quotePath=false"];
  const diff = git.run([
    ...colors, "diff", "-U0", "--inter-hunk-context=0", "--no-renames", "--no-ext-diff", "--dst-prefix=b/",
    "--color=always", "--color-moved=blocks", "--color-moved-ws=allow-indentation-change", base, head,
  ]);
  const moved = new Map<string, Set<number>>();
  let lines = new Set<number>();
  let at = 0;
  let inHeader = false;
  for (const raw of diff.split("\n")) {
    const line = raw.replace(/\x1b\[[\d;]*m/g, "");
    const hunk = /^@@ -\S+ \+(\d+)/.exec(line);
    if (line.startsWith("diff --git ")) inHeader = true;
    else if (hunk) {
      at = Number(hunk[1]);
      inHeader = false;
    } else if (inHeader && line.startsWith("+++ ")) {
      lines = new Set();
      moved.set(line.slice("+++ b/".length), lines);
    } else if (!inHeader && line.startsWith("+")) {
      if (raw.startsWith("\x1b[34m")) lines.add(at);
      at++;
    }
  }
  return moved;
}

/**
 * What each of the files is. Mocks with tests of their own in the directory are what a package
 * offers, not helpers, so that directory does not count.
 */
function kinds(git: Git, commit: string, names: string[]): (name: string) => FileKind {
  const dirs = [...new Set(names.flatMap((name) => mocksDir(name) ?? []))];
  const inDirs = dirs.length > 0 ? git.names(["ls-tree", "-r", "--full-tree", "--name-only", "-z", commit, "--", ...dirs]) : [];
  const tested = new Set(inDirs.filter((name) => fileKind(name) === "test").map(mocksDir));
  return (name) => {
    const dir = mocksDir(name);
    return fileKind(dir && tested.has(dir) ? path.join(path.dirname(dir), name.slice(dir.length)) : name);
  };
}

export function readChange(
  git: Git,
  { label, base, head }: Range,
  options: { source: string[]; keep: string[] },
): Change {
  const changed = (...args: string[]) => git.names(["diff", "--no-renames", "--name-only", "-z", base, head, ...args]);
  const matching = (pathspecs: string[]) => new Set(pathspecs.length > 0 ? changed("--", ...pathspecs) : []);
  const all = changed();
  const forced = matching(options.source);
  const keep = matching(options.keep);
  const kind = kinds(git, head, all);
  const isReverted = (name: string) => !keep.has(name) && kind(name) !== "test" && (forced.has(name) || kind(name) === "source");

  const tests = changed("--diff-filter=d").filter((name) => kind(name) === "test");
  return {
    label,
    base,
    head,
    reverted: all.filter(isReverted),
    kept: all.filter((name) => kind(name) !== "test" && !isReverted(name)),
    helpers: all.filter((name) => kind(name) === "support" && !keep.has(name) && !forced.has(name)),
    addedLines: new Map(tests.map((name) => [name, addedLines(git, base, head, name)])),
  };
}

/** The files among `names` that the checkout holds otherwise than HEAD. */
export function uncommitted(git: Git, names: string[]): string[] {
  if (names.length === 0) return [];
  return git.names(["--literal-pathspecs", "diff", "--no-renames", "--name-only", "-z", "HEAD", "--", ...names]);
}
