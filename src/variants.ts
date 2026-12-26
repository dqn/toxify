import type { Argument, Expression } from "oxc-parser";
import { Visitor } from "oxc-parser";
import { parse, parses } from "./syntax.ts";

/** A change to a condition or an argument. */
export type Variant = {
  /** The line the replaced code starts on. */
  line: number;
  from: string;
  to: string;
  /** The whole file with the change. */
  text: string;
};

type Span = { start: number; end: number };

const OPPOSITES: Record<string, string> = { "===": "!==", "!==": "===", "==": "!=", "!=": "==", "&&": "||", "||": "&&" };

/**
 * The file with one condition or argument on `lines` changed at a time: an operator swapped for its
 * opposite, `&&`, `||`, and `??` cut to either side, the condition of an `if` or a `?:` made constant, and
 * an argument replaced by the next one of its kind (the last by the one before it). The condition of
 * a loop is not made constant, which would keep it from ending.
 */
export function variants(file: string, text: string, lines: Set<number>): Variant[] {
  if (parses(file, text) !== true) return [];
  const starts = [0, ...[...text.matchAll(/\n/g)].map((match) => match.index + 1)];
  const lineAt = (offset: number) => starts.findLastIndex((start) => start <= offset) + 1;
  const found = new Map<string, Variant>();
  const code = ({ start, end }: Span) => text.slice(start, end);
  const replace = (span: Span, to: string) => {
    const line = lineAt(span.start);
    const changed = text.slice(0, span.start) + to + text.slice(span.end);
    if (!lines.has(line) || changed === text || !parses(file, changed)) return;
    found.set(changed, { line, from: code(span), to, text: changed });
  };

  const swap = ({ operator, left, right }: { operator: string; left: Span; right: Span }) => {
    const opposite = OPPOSITES[operator];
    if (!opposite) return;
    const between = text.slice(left.end, right.start).replace(/\/\*[^]*?\*\/|\/\/.*/g, (comment) => " ".repeat(comment.length));
    const start = left.end + between.indexOf(operator);
    replace({ start, end: start + operator.length }, opposite);
  };
  const settle = (test: Expression) => {
    replace(test, "true");
    replace(test, "false");
  };
  const exchange = (args: Argument[]) => {
    for (const same of Map.groupBy(args, (argument) => argument.type).values()) {
      for (const [index, argument] of same.entries()) {
        const other = same[index + 1] ?? same[index - 1];
        if (other) replace(argument, code(other));
      }
    }
  };

  new Visitor({
    IfStatement: (node) => settle(node.test),
    ConditionalExpression: (node) => settle(node.test),
    LogicalExpression: (node) => {
      replace(node, code(node.left));
      replace(node, code(node.right));
      swap(node);
    },
    BinaryExpression: swap,
    CallExpression: (node) => exchange(node.arguments),
    NewExpression: (node) => exchange(node.arguments),
  }).visit(parse(file, text)!);
  return [...found.values()].sort((a, b) => a.line - b.line);
}
