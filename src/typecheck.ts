import fs from "node:fs";
import path from "node:path";
import type { Runner } from "./child.ts";
import { findUp } from "./vitest.ts";

export type TypeError = { file: string; line: number; message: string };

/** Type-check only `files`, relative to `root`, with the options of the tsconfig.json nearest each. */
export async function typeErrors(runner: Runner, root: string, files: string[]): Promise<TypeError[]> {
  const byConfig = Map.groupBy(files, (name) => findUp(path.dirname(path.join(root, name)), "tsconfig.json"));
  const errors: TypeError[] = [];
  for (const [base, names] of byConfig) {
    const tsc = base && findUp(path.dirname(base), "node_modules/.bin/tsc");
    if (!base || !tsc) continue;
    // Beside the tsconfig.json it extends, so `types` and `rootDir` resolve as they do for the project.
    const config = path.join(path.dirname(base), ".prove-red.tsconfig.json");
    fs.writeFileSync(
      config,
      JSON.stringify({
        extends: base,
        compilerOptions: { noEmit: true, emitDeclarationOnly: false, composite: false, incremental: false },
        include: [],
        files: names.map((name) => path.join(root, name)),
      }),
    );
    const { output } = await runner.run(tsc, ["-p", config, "--pretty", "false"], root);
    for (const [, file, line, message] of output.matchAll(/^(.+?)\((\d+),\d+\): (error TS\d+: .*)$/gm)) {
      const name = path.relative(root, path.resolve(root, file!)).split(path.sep).join("/");
      errors.push({ file: name, line: Number(line), message: message! });
    }
  }
  return errors;
}
