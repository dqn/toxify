import { createRequire } from "node:module";
import path from "node:path";
import type { Runner, Started } from "./child.ts";
import type { Copy } from "./copy.ts";
import { imports } from "./syntax.ts";
import type { TypeRequest } from "./type-process.ts";
import { compilerOf, type TypeError, typeErrors } from "./typecheck.ts";

const PROCESS = path.join(import.meta.dirname, `type-process${path.extname(import.meta.filename)}`);

const TYPED = /\.[cm]?tsx?$/;

/**
 * Tells which changes to a file add a type error, apart from the runs of the tests: one after another
 * in a TypeScript that stays, or, from version 7 on, with tsc in a copy of its own.
 */
export class Types {
  readonly #runner: Runner;
  readonly #copy: Copy;
  /** The changed files as they are in the copy, whatever a run of the tests writes there. */
  readonly #texts: Map<string, string>;
  readonly #importers = new Map<string, string[]>();
  /** The errors of each file as it is. */
  readonly #known = new Map<string, Promise<Set<string>>>();
  #process: Started | undefined;
  #ended = false;
  #own: Promise<Copy> | undefined;
  #last: Promise<unknown> = Promise.resolve();

  constructor(runner: Runner, copy: Copy, changed: string[]) {
    this.#runner = runner;
    this.#copy = copy;
    this.#texts = new Map(copy.filesAmong(changed).map((name) => [name, copy.read(name)]));
  }

  /** Get ready for changes to the file, which can take longer than each of them. */
  prepare(file: string): void {
    if (TYPED.test(file) && this.#staying(file)) this.#asItIs(file).catch(() => {});
  }

  /** Whether the file with this text has a type error, itself or in a changed file that imports it, that it does not have as it is. */
  async worsens(file: string, text: string): Promise<boolean> {
    if (!TYPED.test(file) || !compilerOf(path.join(this.#copy.dir, file))) return false;
    const errors = await this.#errors(file, text);
    if (errors.length === 0) return false;
    const known = await this.#asItIs(file);
    return errors.some((error) => !known.has(error));
  }

  async close(): Promise<void> {
    await this.#process?.stop();
    await this.#last.catch(() => {});
    await (await this.#own?.catch(() => undefined))?.remove();
  }

  #asItIs(file: string): Promise<Set<string>> {
    const known = this.#known.get(file) ?? this.#errors(file, this.#texts.get(file)!).then((errors) => new Set(errors));
    this.#known.set(file, known);
    return known;
  }

  /** One at a time. */
  #errors(file: string, text: string): Promise<string[]> {
    const next = this.#last.catch(() => {}).then(async () => {
      const errors = (await this.#ask(file, text)) ?? (await this.#run(file, text));
      return errors.map((error) => JSON.stringify(error));
    });
    this.#last = next;
    return next;
  }

  /** The tsconfig.json of the file, when its TypeScript can stay. */
  #staying = (file: string): string | undefined => {
    const base = compilerOf(path.join(this.#copy.dir, file))?.base;
    if (!base || this.#ended) return undefined;
    try {
      const { version } = createRequire(base)("typescript/package.json") as { version: string };
      return Number.parseInt(version, 10) < 7 ? base : undefined;
    } catch {
      return undefined;
    }
  };

  async #ask(file: string, text: string): Promise<TypeError[] | undefined> {
    const files = this.#withImporters(file);
    const absolute = (name: string) => path.join(this.#copy.dir, name);
    const bases = files.map(this.#staying);
    if (bases.some((base) => !base)) return undefined;
    this.#process ??= this.#runner.start(process.execPath, [PROCESS, this.#copy.dir], this.#copy.dir, {});
    const texts = Object.fromEntries([...this.#texts, [file, text] as const].map(([name, one]) => [absolute(name), one]));
    const errors: TypeError[] = [];
    for (const [base, names] of Map.groupBy(files.map(absolute), (_, index) => bases[index]!)) {
      const found = await this.#process.ask<TypeRequest, TypeError[]>({ base, files: names, texts });
      if (typeof found === "string") {
        this.#ended = true;
        return undefined;
      }
      errors.push(...found);
    }
    return errors;
  }

  async #run(file: string, text: string): Promise<TypeError[]> {
    const copy = await (this.#own ??= this.#copy.another());
    copy.write(file, text);
    try {
      return await typeErrors(this.#runner, copy.dir, this.#withImporters(file));
    } finally {
      copy.write(file, this.#texts.get(file)!);
    }
  }

  #withImporters(file: string): string[] {
    if (!this.#importers.has(file)) {
      const others = [...this.#texts].filter(([name, text]) => name !== file && TYPED.test(name) && imports(name, text, file));
      this.#importers.set(file, [file, ...others.map(([name]) => name)]);
    }
    return this.#importers.get(file)!;
  }
}
