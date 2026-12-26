const DIRECTIVE = /prove-red-ignore\b(?::\s*(.*?))?\s*(?:\*\/)?\s*$/;
const COMMENT = /^\s*(\/\/|\/\*|\*)/;
const DECLARATION = /\b(test|it)\b/;
const TABLE = /^\s*\w*(test|it|Test|It)\w*\b.*\.(each|for)\b/;

/**
 * The reason a `prove-red-ignore` comment above a test gives, empty when it gives none.
 * `line` is where Vitest places the test: for a table, the line that closes it.
 */
export function ignoreReason(text: string, line: number): string | undefined {
  const lines = text.split("\n");
  let start = line - 1;
  if (!DECLARATION.test(lines[start] ?? "")) {
    const table = lines.slice(0, start).findLastIndex((candidate) => TABLE.test(candidate));
    if (table >= 0) start = table;
  }
  for (let i = start - 1; i >= 0 && COMMENT.test(lines[i]!); i--) {
    const directive = DIRECTIVE.exec(lines[i]!);
    if (directive) return directive[1] ?? "";
  }
  return undefined;
}
