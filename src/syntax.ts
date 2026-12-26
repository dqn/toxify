import path from "node:path";
import { parseSync, type Program } from "oxc-parser";

const HASH = /\.(sh|bash|zsh|ya?ml|toml|py|rb|tf)$|(^|\/)(Dockerfile|Makefile)$/;
const SLASH = /\.([cm]?[jt]sx?|go|rs|java|kt|swift|c|cc|cpp|h|hpp|cs)$/;
const PARSED = /\.[cm]?[jt]sx?$/;

/** The indexes of the lines that hold nothing but blanks or a comment. */
export function emptyLines(file: string, lines: string[]): Set<number> {
  const empty = new Set<number>();
  let inBlock = false;
  for (const [index, raw] of lines.entries()) {
    const line = raw.trim();
    if (line === "") empty.add(index);
    else if (HASH.test(file) && line.startsWith("#") && !line.startsWith("#!")) empty.add(index);
    else if (SLASH.test(file)) {
      if (line.startsWith("//") && !inBlock) empty.add(index);
      else if (inBlock || line.startsWith("/*")) {
        const end: number = line.indexOf("*/", inBlock ? 0 : 2);
        if (end === -1 || end + 2 === line.length) empty.add(index);
        inBlock = end === -1;
      }
    }
  }
  return empty;
}

/** The offset each line starts at. */
export const lineStarts = (text: string): number[] => [0, ...[...text.matchAll(/\n/g)].map((match) => match.index + 1)];

/** The number of the line an offset is on. */
export const lineAt = (starts: number[], offset: number): number => starts.findLastIndex((start) => start <= offset) + 1;

/** The syntax tree of a JavaScript or TypeScript file, or undefined when it does not parse. */
export function parse(file: string, text: string): Program | undefined {
  const { program, errors } = parseSync(path.basename(file), text);
  return errors.length === 0 ? program : undefined;
}

/** Whether a JavaScript or TypeScript file imports another, going by the names it imports from. */
export function imports(from: string, text: string, file: string): boolean {
  if (!PARSED.test(from)) return false;
  const { staticImports, staticExports } = parseSync(path.basename(from), text).module;
  const names = [
    ...staticImports.map((one) => one.moduleRequest.value),
    ...staticExports.flatMap((one) => one.entries.flatMap((entry) => entry.moduleRequest?.value ?? [])),
  ];
  const bare = (name: string) => name.replace(/\.[cm]?[jt]sx?$/, "").replace(/\/index$/, "");
  return names.some((name) =>
    name.startsWith(".")
      ? bare(path.posix.join(path.posix.dirname(from), name)) === bare(file)
      : /^[#@~]\//.test(name) && bare(file).endsWith(bare(name.slice(1))),
  );
}

/** Whether the file parses, or undefined for a language there is no parser for. */
export const parses = (file: string, text: string): boolean | undefined =>
  PARSED.test(file) ? parse(file, text) !== undefined : undefined;
