import fs from "node:fs";
import path from "node:path";
import type { Runner } from "./child.ts";
import { findUp } from "./vitest.ts";

export type TypeError = { file: string; line: number; message: string };

/** The tsconfig.json nearest a file, and the tsc nearest that. */
export function compilerOf(file: string): { base: string; tsc: string } | undefined {
  const base = findUp(path.dirname(file), "tsconfig.json");
  const tsc = base && findUp(path.dirname(base), "node_modules/.bin/tsc");
  return tsc ? { base, tsc } : undefined;
}

/** A config that checks only some files with the options of another. */
export const configFor = (base: string) => ({
  // Beside the tsconfig.json it extends, so `types` and `rootDir` resolve as they do for the project.
  file: path.join(path.dirname(base), ".karaburi.tsconfig.json"),
  contents: (files: string[]) => ({
    extends: base,
    compilerOptions: { noEmit: true, emitDeclarationOnly: false, composite: false, incremental: false },
    include: [],
    files,
  }),
});

/** Type-check only `files`, relative to `root`, with the options of the tsconfig.json nearest each. */
export async function typeErrors(runner: Runner, root: string, files: string[]): Promise<TypeError[]> {
  const absolute = files.map((name) => path.join(root, name));
  const errors: TypeError[] = [];
  for (const [base, names] of Map.groupBy(absolute, (name) => compilerOf(name)?.base)) {
    const { tsc } = compilerOf(names[0]!) ?? {};
    if (!base || !tsc) continue;
    const { file: config, contents } = configFor(base);
    fs.writeFileSync(config, JSON.stringify(contents(names)));
    const { output } = await runner.run(tsc, ["-p", config, "--pretty", "false"], root);
    for (const [, file, line, message] of output.matchAll(/^(.+?)\((\d+),\d+\): (error TS\d+: .*)$/gm)) {
      const name = path.relative(root, path.resolve(root, file!)).split(path.sep).join("/");
      errors.push({ file: name, line: Number(line), message: message! });
    }
  }
  return errors;
}
