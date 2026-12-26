import { stripTypeScriptTypes } from "node:module";
import path from "node:path";

const HASH = /\.(sh|bash|zsh|ya?ml|toml|py|rb|tf)$|(^|\/)(Dockerfile|Makefile)$/;
const SLASH = /\.([cm]?[jt]sx?|go|rs|java|kt|swift|c|cc|cpp|h|hpp|cs)$/;
const PARSED = /\.[cm]?[jt]s$/;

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

/** Whether Node can parse the file, or undefined for a language or a syntax it does not know. */
export function parses(file: string, text: string): boolean | undefined {
  if (!PARSED.test(path.basename(file))) return undefined;
  const { emitWarning } = process;
  process.emitWarning = () => {};
  try {
    stripTypeScriptTypes(text);
    return true;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === "ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX";
  } finally {
    process.emitWarning = emitWarning;
  }
}
