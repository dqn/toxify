/**
 * A regex literal without one part of it at a time: an assertion (`^`, `$`, `\b`, `\B`, a lookaround),
 * an alternative, or a flag that changes what it matches. Only those that are still valid.
 */
export function shorterRegexes(literal: string): string[] {
  const end = literal.lastIndexOf("/");
  const pattern = literal.slice(1, end);
  const flags = literal.slice(end + 1);
  const found: string[] = [];
  const add = (pattern: string, flags: string) => {
    if (pattern !== "" && isValid(pattern, flags)) found.push(`/${pattern}/${flags}`);
  };
  const cut = (from: number, to: number) => add(pattern.slice(0, from) + pattern.slice(to), flags);

  type Group = { start: number; content: number; bars: number[]; looksAround: boolean };
  const cutAlternatives = ({ content, bars }: Group, end: number) => {
    if (bars.length > 0) cut(content, bars[0]! + 1);
    for (const [index, bar] of bars.entries()) cut(bar, bars[index + 1] ?? end);
  };

  const whole: Group = { start: 0, content: 0, bars: [], looksAround: false };
  const open = [whole];
  // Escapes and classes match as one, so that nothing inside them counts.
  for (const { 0: token, index } of pattern.matchAll(/\\.|\[(?:\\.|[^\]\\])*\]|\((?:\?(?:[:=!]|<[=!]|<[^>]*>))?|[)|^$]/g)) {
    if (token === "^" || token === "$" || token === "\\b" || token === "\\B") cut(index, index + token.length);
    else if (token === "|") open.at(-1)!.bars.push(index);
    else if (token.startsWith("(")) {
      open.push({ start: index, content: index + token.length, bars: [], looksAround: /[=!]/.test(token) });
    } else if (token === ")") {
      const group = open.pop()!;
      if (group.looksAround) cut(group.start, index + 1);
      cutAlternatives(group, index);
    }
  }
  cutAlternatives(whole, pattern.length);
  for (const flag of flags) if ("ims".includes(flag)) add(pattern, flags.replace(flag, ""));
  return found;
}

function isValid(pattern: string, flags: string): boolean {
  try {
    new RegExp(pattern, flags);
    return true;
  } catch {
    return false;
  }
}
