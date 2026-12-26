import { ExitError } from "./errors.ts";
import { lineAt, lineStarts } from "./syntax.ts";
import type { Variant } from "./variants.ts";

/** What to look for, and what to put in place of a match. */
export type Replacement = { given: string; pattern: RegExp; expand: (match: RegExpExecArray) => string };

type Option = { name: string; value?: string | undefined };

const GROUP = /\$(?:([1-9])|<([^>]+)>|([$&]))/g;

/** Read `--sub` and `--sub-literal`, each with the `--to` right after it, in the order given. */
export function readReplacements(options: Option[]): Replacement[] {
  return options.flatMap((option, index) => {
    const value = option.value ?? "";
    if (option.name === "to") {
      if (!options[index - 1]?.name.startsWith("sub")) throw new ExitError("--to goes right after a --sub or a --sub-literal");
      return [];
    }
    const next = options[index + 1];
    const to = (next?.name === "to" && next.value) || "";
    const given = `--${option.name} ${value}`;
    if (option.name === "sub-literal") {
      return [{ given, pattern: new RegExp(value.replace(/[\\^$.*+?()[\]{}|]/g, "\\$&"), "g"), expand: () => to }];
    }
    const pattern = compile(value);
    checkGroups(given, value, to);
    return [{ given, pattern, expand: (match) => expand(match, to) }];
  });
}

function compile(source: string): RegExp {
  try {
    return new RegExp(source, "gm");
  } catch (error) {
    throw new ExitError(`--sub ${source}: ${error instanceof Error ? error.message : error}`);
  }
}

function checkGroups(given: string, source: string, to: string): void {
  const groups = new RegExp(`${source}|`).exec("")!;
  for (const [reference, number, name] of to.matchAll(GROUP)) {
    if (Number(number) >= groups.length || (name && !(name in (groups.groups ?? {})))) {
      throw new ExitError(`--to ${to} names a group that ${given} does not have: ${reference}`);
    }
  }
  const backslash = /\\([1-9])/.exec(to);
  if (backslash) throw new ExitError(`--to ${to}: write $${backslash[1]}, not ${backslash[0]}, for a group`);
}

const expand = (match: RegExpExecArray, to: string): string =>
  to.replace(GROUP, (_, number?: string, name?: string, sign?: string) =>
    sign === "$" ? "$" : sign ? match[0] : ((number ? match[Number(number)] : match.groups?.[name!]) ?? ""),
  );

/**
 * The text with one match changed at a time. A match lies in `lines`, and can span consecutive ones.
 * The lines a match loses come back as empty ones after it, so that the others keep their numbers.
 */
export function replaced(text: string, lines: Set<number>, { pattern, expand }: Replacement): Variant[] {
  const starts = lineStarts(text);
  const breaks = (code: string) => code.split("\n").length - 1;
  return consecutive(lines).flatMap(([first, last]) => {
    const offset = starts[first - 1]!;
    return [...text.slice(offset, starts[last]).matchAll(pattern)].flatMap((match) => {
      const [from] = match;
      const to = expand(match);
      if (from === "" || from === to) return [];
      const start = offset + match.index;
      const padding = "\n".repeat(Math.max(0, breaks(from) - breaks(to)));
      const changed = text.slice(0, start) + to + padding + text.slice(start + from.length);
      return [{ line: lineAt(starts, start), from, to, text: changed }];
    });
  });
}

function consecutive(lines: Set<number>): [first: number, last: number][] {
  const runs: [number, number][] = [];
  for (const line of [...lines].sort((a, b) => a - b)) {
    const run = runs.at(-1);
    if (run?.[1] === line - 1) run[1] = line;
    else runs.push([line, line]);
  }
  return runs;
}
