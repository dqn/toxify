import type { Line, Trial, Verdict } from "./trials.ts";

/** What was tried, or nothing. Each one that was chosen is shown, and otherwise what survived. */
export function describe(lines: Line[], chosen: boolean, what: { whole: string; changed: string }): string {
  const tried = lines.filter((line) => line.verdict !== "skipped");
  if (tried.length === 0) return "";
  const survived = tried.filter((line) => line.verdict === "survived");
  const listed = chosen ? tried.flatMap(result) : [...grouped(survived.filter((line) => !line.unchanged), "✗"), ...around(survived)];
  const sum = (of: Line[], what: string, noticed: string, not: string) => {
    if (of.length === 0) return [];
    const count = (verdict: Verdict) => of.filter((line) => line.verdict === verdict).length;
    const rest = [
      [count("types"), "only by the type check"],
      [count("timeout"), "by a run that did not finish"],
    ].filter(([n]) => n).map(([n, how]) => `, ${n} ${how}`);
    return [`${of.length} ${what}: ${of.length - count("survived")} ${noticed}${rest.join("")}, ${count("survived")} ${not}`];
  };
  return [
    ...listed,
    ...(listed.length > 0 ? [""] : []),
    ...sum(tried.filter((line) => !line.change), what.whole, "needed", "not needed for the command to pass"),
    ...sum(tried.filter((line) => line.change), what.changed, "noticed", "not noticed"),
    "",
  ].join("\n");
}

const heading = (mark: string, { file, line, unchanged, moved, text }: Line) =>
  ` ${mark} ${file}:${line}${unchanged ? " (unchanged)" : ""}${moved ? " (moved)" : ""} ${text}`;

const NO_TEST = " (no test runs it)";

/** The changes to each line below it. */
function grouped(lines: Line[], mark: string): string[] {
  return [...Map.groupBy(lines, (line) => `${line.file}:${line.line}`).values()].flatMap((found) => {
    const whole = found.find(({ change }) => !change);
    return [
      `${heading(mark, found[0]!)}${whole ? ` [${whole.id}]${whole.uncovered ? NO_TEST : ""}` : ""}`,
      ...found.flatMap(({ change, id, uncovered }) => (change ? [`     ${summary(change)} [${id}]${uncovered ? NO_TEST : ""}`] : [])),
    ];
  });
}

/** Where the lines are that the change leaves as they are. */
function around(survived: Line[]): string[] {
  const places = [...Map.groupBy(survived.filter((line) => line.unchanged), (line) => line.file)].map(([file, lines]) => ({
    file,
    lines: [...new Set(lines.map(({ line }) => line))].sort((a, b) => a - b),
  }));
  if (places.length === 0) return [];
  const count = places.reduce((sum, { lines }) => sum + lines.length, 0);
  const named = places.map(({ file, lines }) => `${file}:${ranges(lines)}`).join(" ");
  return [` ✗ ${count} line(s) that the change leaves as they are, which --json has in full: ${named}`];
}

/** Sorted numbers the way <file>:<lines> takes them. */
function ranges(numbers: number[]): string {
  const found: [start: number, end: number][] = [];
  for (const n of numbers) {
    const last = found.at(-1);
    if (last && last[1] === n - 1) last[1] = n;
    else found.push([n, n]);
  }
  return found.map(([start, end]) => (start === end ? start : `${start}-${end}`)).join(",");
}

const HOW: Partial<Record<Verdict, string>> = { types: "only the type check fails", timeout: "the command does not finish" };

function result(line: Line): string[] {
  const how = HOW[line.verdict];
  return [
    ...grouped([line], line.verdict === "survived" ? "✗" : "✓"),
    ...(how ? [`       ${how}`] : []),
    ...(line.failed ?? []).map(({ file, line, name, message }) => `       ${file}${line ? `:${line}` : ""} ${name ? `${name}: ` : ""}${message}`),
  ];
}

/** What there is to try. */
export function list(trials: Trial[]): string {
  const lines = trials.flatMap(untried);
  const changes = lines.filter((line) => line.change).length;
  return [...grouped(lines as Line[], "-"), "", `${lines.length - changes} line(s) and ${changes} change(s) to try`, ""].join("\n");
}

/** What a trial and its variants would try. */
export const untried = ({ line, variants }: Trial): Omit<Line, "verdict">[] =>
  [...(line.verdict === "skipped" ? [] : [line]), ...variants.map((variant) => variant.line)].map(({ verdict: _, ...rest }) => rest);

export const summary = ({ from, to }: { from: string; to: string }): string =>
  to === "" ? `without \`${short(from)}\`` : `with \`${short(from)}\` replaced by \`${short(to)}\``;

export function short(code: string): string {
  const line = code.replace(/\s+/g, " ");
  return line.length > 80 ? `${line.slice(0, 79)}…` : line;
}
