import { type Argument, type ArrayExpression, type CallExpression, type Expression, Visitor } from "oxc-parser";
import { shorterRegexes } from "./regex.ts";
import { lineAt, lineStarts, parse, parses } from "./syntax.ts";

/** A file with one change in it. */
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
 * The file with one thing on `lines` changed at a time: an operator swapped for its opposite, `&&`,
 * `||`, and `??` cut to either side, the condition of an `if` or a `?:` made constant, an argument
 * replaced by the next one of its kind (the last by the one before it), a method call replaced by what
 * it is called on, an element of an array removed, and a regex cut shorter. The condition of a loop is
 * not made constant, which would keep it from ending. A call or an element that makes up a line is
 * left to the removal of that line.
 */
export function variants(file: string, text: string, lines: Set<number>): Variant[] {
  if (parses(file, text) !== true) return [];
  const starts = lineStarts(text);
  const found = new Map<string, Variant>();
  const code = ({ start, end }: Span) => text.slice(start, end);
  const replace = (span: Span, to: string, { start } = span) => {
    const line = lineAt(starts, start);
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

  /** Whether nothing else is on the line, other than what ends a statement or an element. */
  const isLine = ({ start, end }: Span) => {
    const line = lineAt(starts, start);
    const around = text.slice(starts[line - 1], start) + text.slice(end, starts[line]);
    return line === lineAt(starts, end - 1) && /^\s*[,;]?\s*$/.test(around);
  };
  const statements = new Set<Expression>();
  const uncall = (node: CallExpression) => {
    const { callee } = node;
    if (callee.type === "MemberExpression" && !callee.computed && !statements.has(node)) replace(node, code(callee.object));
  };
  const removeEach = ({ elements }: ArrayExpression) => {
    for (const [index, element] of elements.entries()) {
      const next = elements[index + 1];
      const previous = elements[index - 1];
      if (!element || isLine(element)) continue;
      if (next) replace({ start: element.start, end: next.start }, "");
      else if (previous) replace({ start: previous.end, end: element.end }, "", element);
    }
  };

  new Visitor({
    ExpressionStatement: (node) => {
      let { expression } = node;
      if (expression.type === "AwaitExpression") expression = expression.argument;
      if (expression.type === "ChainExpression") expression = expression.expression;
      if (isLine(node)) statements.add(expression);
    },
    ArrayExpression: removeEach,
    Literal: (node) => {
      if ("regex" in node) for (const shorter of shorterRegexes(code(node))) replace(node, shorter);
    },
    IfStatement: (node) => settle(node.test),
    ConditionalExpression: (node) => settle(node.test),
    LogicalExpression: (node) => {
      replace(node, code(node.left));
      replace(node, code(node.right));
      swap(node);
    },
    BinaryExpression: swap,
    CallExpression: (node) => {
      uncall(node);
      exchange(node.arguments);
    },
    NewExpression: (node) => exchange(node.arguments),
  }).visit(parse(file, text)!);
  return [...found.values()];
}

/** The lines of the innermost function around each of `lines`, unless it has more than 60. */
export function linesAround(file: string, text: string, lines: Set<number>): Set<number> {
  if (parses(file, text) !== true) return new Set();
  const starts = lineStarts(text);
  const functions: [first: number, last: number][] = [];
  const add = ({ start, end }: Span) => functions.push([lineAt(starts, start), lineAt(starts, end - 1)]);
  new Visitor({ FunctionDeclaration: add, FunctionExpression: add, ArrowFunctionExpression: add }).visit(parse(file, text)!);
  functions.sort(([a, b], [c, d]) => b - a - (d - c));
  const around = new Set<number>();
  for (const line of lines) {
    const [first, last] = functions.find(([first, last]) => first <= line && line <= last) ?? [1, 0];
    if (last - first < 60) for (let other = first; other <= last; other++) around.add(other);
  }
  return around;
}
