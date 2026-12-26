import fs from "node:fs";
import type { Node } from "oxc-parser";
import { parse } from "./syntax.ts";

export type Probe = {
  /** The file with the calls in it. Its lines keep their numbers. */
  text: string;
  /** The test files that reached each offset, after the run, or undefined where that cannot be told. */
  reached: () => (Set<string> | undefined)[];
  /** Whether a test file loaded the module in that run. */
  loaded: () => boolean;
};

type Place = {
  start: number;
  /** The end of the body of an arrow function that is an expression. */
  end?: number;
  /** Whether loading the module reaches it. */
  onLoad: boolean;
};

/** The ID of the place every load of the module reaches. */
const LOADED = 0;

/**
 * Have a file note, in the file `out`, which test file reaches the statement or the arrow function's
 * body around each offset. Undefined when the file does not parse.
 */
export function probed(file: string, text: string, offsets: number[], out: string): Probe | undefined {
  const program = /\.[cm]?[jt]sx?$/.test(file) ? parse(file, text) : undefined;
  if (!program) return undefined;
  const places = new Map<string, Place & { id: number }>();
  const wanted = offsets.map((offset) => {
    const place = placeOf(program, offset);
    if (!place) return { id: LOADED, onLoad: true };
    const key = `${place.start}:${place.end ?? ""}`;
    if (!places.has(key)) places.set(key, { ...place, id: places.size + 1 });
    return places.get(key)!;
  });
  const inserts = [...places.values()].flatMap(({ start, end, id }) =>
    end === undefined
      ? [{ at: start, order: id, code: `${NAME}(${id});` }]
      : [{ at: start, order: id, code: `(${NAME}(${id}), ` }, { at: end, order: -id, code: ")" }],
  );
  const first = program.body.find((statement) => !("directive" in statement && statement.directive));
  if (first) inserts.push({ at: first.start, order: LOADED, code: `${NAME}(${LOADED});` });
  let result = text;
  for (const { at, code } of inserts.sort((a, b) => b.at - a.at || b.order - a.order)) {
    result = result.slice(0, at) + code + result.slice(at);
  }
  result = `${result}\n${recorder(out)}\n`;
  if (!parse(file, result)) return undefined;
  return {
    text: result,
    loaded: () => readNotes(out).files.has(LOADED),
    reached: () => {
      const { files, unknown, shared } = readNotes(out);
      return wanted.map(({ id, onLoad }) => (unknown.has(id) || (onLoad && shared) ? undefined : (files.get(id) ?? new Set())));
    },
  };
}

const NAME = "__karaburi";

/** A declaration, which can be called above where it stands. */
const recorder = (out: string) => `function ${NAME}(id) {
  const worker = globalThis.__vitest_worker__;
  const key = JSON.stringify([id, worker?.filepath ?? null, worker?.config?.isolate === false]);
  ${NAME}.append ??= process.getBuiltinModule("node:fs").appendFileSync;
  ${NAME}.seen ??= new Set();
  if (!${NAME}.seen.has(key)) ${NAME}.append(${JSON.stringify(out)}, key + "\\n");
  ${NAME}.seen.add(key);
}`;

/** The innermost statement of a list, or body of an arrow function, that holds the offset. */
function placeOf(program: Node, offset: number): Place | undefined {
  let found: Place | undefined;
  const visit = (node: Node, onLoad: boolean): void => {
    for (const [key, value] of Object.entries(node)) {
      for (const child of (Array.isArray(value) ? value : [value]) as unknown[]) {
        if (!isNode(child) || offset < child.start || offset >= child.end) continue;
        if (Array.isArray(value) && (key === "body" || key === "consequent") && node.type !== "ClassBody") {
          const declared = "declaration" in child && isNode(child.declaration) ? child.declaration : child;
          const body = "body" in declared && isNode(declared.body) ? declared.body : undefined;
          // A call above the declaration reaches its parameters, and not what is before the declaration.
          const hoisted = declared.type === "FunctionDeclaration" && !(body && offset >= body.start && offset < body.end);
          found = hoisted ? undefined : { start: child.start, onLoad };
        }
        if (node.type === "ArrowFunctionExpression" && key === "body" && child.type !== "BlockStatement") {
          found = { start: child.start, end: child.end, onLoad: false };
        }
        visit(child, onLoad && !/Function|^PropertyDefinition$/.test(child.type));
      }
    }
  };
  visit(program, true);
  return found;
}

const isNode = (value: unknown): value is Node =>
  typeof value === "object" && value !== null && "type" in value && "start" in value && "end" in value;

/** What the calls noted. Test files that share a module load it once, for the first of them. */
function readNotes(out: string): { files: Map<number, Set<string>>; unknown: Set<number>; shared: boolean } {
  const files = new Map<number, Set<string>>();
  const unknown = new Set<number>();
  let shared = false;
  const lines = fs.existsSync(out) ? fs.readFileSync(out, "utf8").trim().split("\n") : [];
  for (const line of lines) {
    const [id, file, isShared] = JSON.parse(line) as [number, string | null, boolean];
    shared ||= isShared;
    if (file === null) unknown.add(id);
    else files.set(id, (files.get(id) ?? new Set()).add(file));
  }
  return { files, unknown, shared };
}
