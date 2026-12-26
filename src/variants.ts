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

const OPERATORS: Record<string, string> = {
  "===": "!==",
  "!==": "===",
  "==": "!=",
  "!=": "==",
  "&&": "||",
  "||": "&&",
  "<": "<=",
  "<=": "<",
  ">": ">=",
  ">=": ">",
  "+": "-",
  "-": "+",
  "*": "/",
  "/": "*",
  "%": "*",
  "**": "*",
  "+=": "-=",
  "-=": "+=",
  "*=": "/=",
  "/=": "*=",
  "&&=": "=",
  "||=": "=",
  "??=": "=",
};
const COUNTERPARTS = new Map(
  [["some", "every"], ["startsWith", "endsWith"], ["min", "max"]].flatMap(([a, b]) => [[a, b], [b, a]] as [string, string][]),
);
const CONDITIONS = new Set(["===", "!==", "==", "!=", "<", "<=", ">", ">=", "in", "instanceof"]);
const PREDICATES = new Set(["some", "every", "startsWith", "endsWith", "includes", "has", "test"]);

/**
 * The file with one thing on `lines` changed at a time. The README lists the changes. What would keep
 * a loop from ending is left out, as are changes that the removal of a line makes too, and changes to
 * text for people to read.
 */
export function variants(file: string, text: string, lines: Set<number>): Variant[] {
  if (parses(file, text) !== true) return [];
  const starts = lineStarts(text);
  const found = new Map<string, Variant>();
  const code = ({ start, end }: Span) => text.slice(start, end);
  const replace = (span: Span, to: string, { start } = span) => {
    const line = lineAt(starts, start);
    const changed = text.slice(0, span.start) + to + text.slice(span.end);
    if (!lines.has(line) || changed === text || found.has(changed) || !parses(file, changed)) return;
    found.set(changed, { line, from: code(span), to, text: changed });
  };
  /** Replace the first `from` between two parts of an expression, other than in a comment. */
  const replaceBetween = (start: number, end: number, from: string, to: string) => {
    const between = text.slice(start, end).replace(/\/\*[^]*?\*\/|\/\/.*/g, (comment) => " ".repeat(comment.length));
    const at = start + between.indexOf(from);
    replace({ start: at, end: at + from.length }, to);
  };
  /** Whether nothing else is on the line, other than what ends a statement or an element. */
  const isLine = ({ start, end }: Span) => {
    const line = lineAt(starts, start);
    const around = text.slice(starts[line - 1], start) + text.slice(end, starts[line]);
    return line === lineAt(starts, end - 1) && /^\s*[,;]?\s*$/.test(around);
  };

  const swap = ({ operator, left, right }: { operator: string; left: Span; right: Span }) => {
    const other = OPERATORS[operator];
    if (other) replaceBetween(left.end, right.start, operator, other);
  };
  const settle = (test: Span) => {
    replace(test, "true");
    replace(test, "false");
  };
  const settled = new Set<Expression>();
  const exchange = (args: Argument[]) => {
    for (const same of Map.groupBy(args, (argument) => argument.type).values()) {
      for (const [index, argument] of same.entries()) {
        const other = same[index + 1] ?? same[index - 1];
        if (other) replace(argument, code(other));
      }
    }
  };
  const removeEach = (list: Span, parts: (Span | null)[]) => {
    for (const [index, part] of parts.entries()) {
      const next = parts[index + 1];
      const previous = parts[index - 1];
      if (!part || isLine(part)) continue;
      if (next) replace({ start: part.start, end: next.start }, "");
      else if (previous) replace({ start: previous.end, end: part.end }, "", part);
      else if (parts.length === 1) replace({ start: list.start + 1, end: list.end - 1 }, "", part);
    }
  };
  /** Expressions that are statements: their value is not used. */
  const statements = new Set<Expression>();
  const removeStatement = (node: Span) => {
    if (!isLine(node)) replace(node, ";");
  };
  const empty = (value: Expression) => {
    if (value.type === "ArrayExpression") {
      if (value.elements.length > 0) replace(value, "[]");
    } else if (isCondition(value)) settle(value);
    else if (/^(Await|Call|Chain|Member|New)Expression$|^Identifier$/.test(value.type) && code(value) !== "undefined") {
      replace(value, "undefined");
    }
  };

  /** Strings that name something for the language, and parts of messages. */
  const fixed = new Set<unknown>();
  const fix = (...nodes: unknown[]) => nodes.forEach((node) => fixed.add(node));
  const emptyString = (node: Span, content: string, quotes: string) => {
    if (content !== "" && !fixed.has(node) && !isProse(content)) replace(node, quotes);
  };

  new Visitor({
    ImportDeclaration: (node) => fix(node.source),
    ExportNamedDeclaration: (node) => fix(node.source),
    ExportAllDeclaration: (node) => fix(node.source),
    ImportExpression: (node) => fix(node.source),
    TSLiteralType: (node) => fix(node.literal, "argument" in node.literal && node.literal.argument),
    TSImportType: (node) => fix(node.source),
    TSEnumMember: (node) => fix(node.id),
    TSPropertySignature: (node) => fix(node.key),
    PropertyDefinition: (node) => fix(node.key),
    MethodDefinition: (node) => fix(node.key),
    Property: (node) => fix(node.key),

    ExpressionStatement: (node) => {
      if ("directive" in node && node.directive) return fix(node.expression);
      let { expression } = node;
      if (expression.type === "AwaitExpression") expression = expression.argument;
      if (expression.type === "ChainExpression") expression = expression.expression;
      statements.add(expression);
      removeStatement(node);
    },
    ThrowStatement: (node) => {
      if ("arguments" in node.argument) fix(...node.argument.arguments);
      removeStatement(node);
    },
    ReturnStatement: ({ argument }) => {
      if (argument) empty(argument);
    },
    ArrowFunctionExpression: ({ body }) => {
      if (body.type !== "BlockStatement") empty(body as Expression);
    },
    IfStatement: ({ test }) => {
      settled.add(test);
      settle(test);
    },
    ConditionalExpression: ({ test }) => {
      settled.add(test);
      settle(test);
    },
    ForStatement: ({ update }) => fix(update),

    ArrayExpression: (node) => removeEach(node, node.elements),
    ObjectExpression: (node) => removeEach(node, node.properties),
    LogicalExpression: (node) => {
      replace(node, code(node.left));
      replace(node, code(node.right));
      swap(node);
    },
    BinaryExpression: (node) => {
      if (isTypeof(node.left) || isTypeof(node.right)) fix(node.left, node.right);
      if (node.operator !== "+" || !isText(node)) swap(node);
    },
    AssignmentExpression: (node) => {
      if (!fixed.has(node)) swap(node);
    },
    UpdateExpression: (node) => {
      if (fixed.has(node)) return;
      const other = node.operator === "++" ? "--" : "++";
      if (node.prefix) replaceBetween(node.start, node.argument.start, node.operator, other);
      else replaceBetween(node.argument.end, node.end, node.operator, other);
    },
    UnaryExpression: (node) => {
      if ("-+~!".includes(node.operator) && !settled.has(node) && !fixed.has(node.argument)) replace(node, code(node.argument));
    },
    AwaitExpression: (node) => replace(node, code(node.argument)),
    MemberExpression: (node) => {
      if (node.optional) replaceBetween(node.object.end, node.property.start, "?.", node.computed ? "" : ".");
    },
    CallExpression: (node) => {
      const { callee } = node;
      if (node.optional) replaceBetween((node.typeArguments ?? callee).end, node.end, "?.", "");
      if (callee.type === "MemberExpression" && !callee.computed) {
        const other = COUNTERPARTS.get(callee.property.name);
        if (other) replace(callee.property, other);
        else if (!statements.has(node)) replace(node, code(callee.object));
      }
      exchange(node.arguments);
    },
    NewExpression: (node) => exchange(node.arguments),

    Literal: (node) => {
      if ("regex" in node) for (const shorter of shorterRegexes(code(node))) replace(node, shorter);
      else if (typeof node.value === "string") emptyString(node, node.value, '""');
      else if (fixed.has(node)) return;
      else if (typeof node.value === "boolean") replace(node, String(!node.value));
      else if (typeof node.value === "number" && node.value + 1 !== node.value) replace(node, String(node.value + 1));
    },
    TemplateLiteral: (node) => emptyString(node, node.quasis.map((quasi) => quasi.value.raw).join("x"), "``"),
  }).visit(parse(file, text)!);
  return [...found.values()];
}

function isCondition(node: Expression): boolean {
  if (node.type === "BinaryExpression") return CONDITIONS.has(node.operator);
  if (node.type === "UnaryExpression") return node.operator === "!";
  return node.type === "CallExpression" && node.callee.type === "MemberExpression" && !node.callee.computed && PREDICATES.has(node.callee.property.name);
}

const isTypeof = (node: { type: string; operator?: string }) => node.type === "UnaryExpression" && node.operator === "typeof";

/** Whether an expression joins strings, going by what it is written with. */
function isText(node: { type: string } & Partial<Record<"value" | "operator" | "left" | "right" | "expression", unknown>>): boolean {
  if (node.type === "TemplateLiteral") return true;
  if (node.type === "Literal") return typeof node.value === "string";
  if (node.type === "ParenthesizedExpression") return isText(node.expression as { type: string });
  return node.type === "BinaryExpression" && node.operator === "+" && [node.left, node.right].some((side) => isText(side as { type: string }));
}

/** Whether a string is an English phrase, as a message or a description is, and not code. */
const isProse = (text: string): boolean =>
  (text.match(/[A-Za-z']+/g) ?? []).length >= 3 &&
  /\b(a|an|and|are|as|be|by|for|from|has|in|is|it|no|not|of|on|or|that|the|this|to|with)\b/i.test(text) &&
  !/=>|[{}<>]| = |;\s*$/.test(text);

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
