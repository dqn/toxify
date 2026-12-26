import { createHash } from "node:crypto";
import { summary } from "./describe.ts";
import { ExitError, log } from "./errors.ts";
import { type Replacement, replaced } from "./replace.ts";
import { emptyLines, lineStarts, parses } from "./syntax.ts";
import { variants } from "./variants.ts";
import type { Failure } from "./vitest.ts";

/**
 * What happens without the line, or with the change:
 * - `killed`: the command fails
 * - `types`: only the type check fails
 * - `timeout`: the command does not finish
 * - `survived`: the command passes
 * - `skipped`: it tells nothing, for a comment or a line the code does not parse or build without
 */
export type Verdict = "killed" | "types" | "timeout" | "survived" | "skipped";
export type Line = {
  /** Names the line, or the change, by what is written there, so that it stays when other lines move. */
  id: string;
  file: string;
  line: number;
  text: string;
  unchanged?: true;
  /** The change only moves the line there. */
  moved?: true;
  change?: { from: string; to: string };
  verdict: Verdict;
  /** The tests that fail, when the command is Vitest. */
  failed?: Failure[];
  /** No test that imports the file runs it. */
  uncovered?: true;
};
export type Trial = {
  line: Line;
  /** The file without the line, or with the change, and the offset it starts at. */
  mutated: string;
  at: number;
  /** The changes to parts of the line. */
  variants: Trial[];
  /** The option that asks for it. */
  given?: string;
};

/** How often a trial runs the command at most. */
export const runsOf = ({ line, variants }: Trial): number => (line.verdict === "skipped" ? 0 : 1) + variants.length;

/**
 * The lines that are not blank. The verdict of each that is not skipped is still to come. A line
 * around the change has its parts tried only if it cannot be removed.
 */
export function trialsIn(
  file: string,
  text: string,
  { lines, around, moved, withVariants }: { lines: Set<number>; around: Set<number>; moved: Set<number> | undefined; withVariants: boolean },
): Trial[] {
  const all = text.split("\n");
  const empty = emptyLines(file, all);
  const checked = parses(file, text);
  const code = new Set([...lines, ...around].filter((line) => !empty.has(line - 1)));
  const idOf = identify(file, text);
  const byLine = Map.groupBy(withVariants ? variants(file, text, code) : [], (variant) => variant.line);
  return [...lines, ...around]
    .filter((line) => all[line - 1]?.trim())
    .sort((a, b) => a - b)
    .map((line) => {
      const mutated = without(text, line);
      const verdict = code.has(line) && !(checked && !parses(file, mutated)) ? "killed" : "skipped";
      const entry = { file, line, text: all[line - 1]!.trim(), ...(around.has(line) && { unchanged: true as const }), ...(moved?.has(line) && { moved: true as const }) };
      const parts = around.has(line) && verdict !== "skipped" ? [] : (byLine.get(line) ?? []);
      return {
        line: { id: idOf(line), ...entry, verdict },
        mutated,
        at: firstDifference(text, mutated),
        variants: parts.map(({ from, to, text: mutated }) => ({
          line: { id: idOf(line, { from, to, mutated }), ...entry, change: { from, to }, verdict: "killed" },
          mutated,
          at: firstDifference(text, mutated),
          variants: [],
        })),
      };
    });
}

/** The changes the replacements make to the lines that hold code. */
export function replacementsIn(file: string, text: string, wanted: Set<number>, replacements: Replacement[]): Trial[] {
  const all = text.split("\n");
  const empty = emptyLines(file, all);
  const checked = parses(file, text);
  const idOf = identify(file, text);
  const found = new Map<string, Trial>();
  for (const replacement of replacements) {
    for (const { line, from, to, text: mutated } of replaced(text, wanted, replacement)) {
      if (empty.has(line - 1) || found.has(mutated)) continue;
      const verdict = checked && !parses(file, mutated) ? "skipped" : "killed";
      const change = { from, to };
      if (verdict === "skipped") log(`not tried, the file does not parse with it: ${file}:${line} ${summary(change)}`);
      const entry = { id: idOf(line, { from, to, mutated }), file, line, text: all[line - 1]!.trim(), change, verdict } as const;
      found.set(mutated, { line: entry, mutated, at: firstDifference(text, mutated), variants: [], given: replacement.given });
    }
  }
  return [...found.values()].sort((a, b) => a.line.line - b.line.line);
}

function firstDifference(text: string, mutated: string): number {
  let at = 0;
  while (text[at] === mutated[at] && at < text.length) at++;
  return at;
}

/** Gives the ID of the removal of a line, or of a change on it. */
function identify(file: string, text: string): (line: number, change?: { from: string; to: string; mutated: string }) => string {
  const all = text.split("\n");
  const starts = lineStarts(text);
  const seen = new Map<string, number>();
  const repeated = all.map((line) => {
    const before = seen.get(line.trim()) ?? 0;
    seen.set(line.trim(), before + 1);
    return before;
  });
  return (line, change) => {
    const code = all[line - 1]!;
    const place: unknown[] = [file, code.trim(), repeated[line - 1]];
    if (change) {
      place.push(change.from, change.to, firstDifference(text, change.mutated) - starts[line - 1]! - code.search(/\S/));
    }
    return createHash("sha256").update(JSON.stringify(place)).digest("hex").slice(0, 8);
  };
}

/** Each line and each change by itself, whether or not the line can be removed. */
export const eachOf = (trials: Trial[]): Trial[] =>
  trials.flatMap((trial) => [{ ...trial, variants: [] }, ...trial.variants]).filter((trial) => runsOf(trial) > 0);

/** The ones that `ids` name, or name the start of. */
export function chosen(trials: Trial[], ids: string[], label: string): Trial[] {
  const each = eachOf(trials);
  const wanted = ids.map((id) => {
    if (id.length < 4) throw new ExitError(`--only takes 4 characters or more of an ID, got ${id}`);
    const [found, another] = each.filter((trial) => trial.line.id.startsWith(id));
    if (!found) throw new ExitError(`--only ${id} names nothing in ${label}`);
    if (another) throw new ExitError(`--only ${id} names more than one thing in ${label}`);
    return found;
  });
  return each.filter((trial) => wanted.includes(trial));
}

/** The text with a line left empty, so that the others keep their numbers. */
function without(text: string, line: number): string {
  const lines = text.split("\n");
  lines[line - 1] = lines[line - 1]!.endsWith("\r") ? "\r" : "";
  return lines.join("\n");
}
