import fs from "node:fs";
import path from "node:path";
import type { Runner } from "./child.ts";
import type { Copy } from "./copy.ts";
import { isE2e } from "./files.ts";

/** Lists the tests that import the files, without running any. It prints what the config prints. */
const LIST = `
const [out, ...related] = process.argv.slice(1);
const { createVitest } = await import("vitest/node");
const vitest = await createVitest("test", { related, run: true, watch: false, reporters: [] });
const tests = await vitest.getRelevantTestSpecifications();
(await import("node:fs")).writeFileSync(out, JSON.stringify(tests.map((test) => test.moduleId)));
await vitest.close();
process.exit();
`;

/**
 * The tests that import any of the files, themselves or through others, or undefined when the
 * Vitest of `cwd` cannot tell.
 */
export async function relatedTests(runner: Runner, copy: Copy, cwd: string, files: string[]): Promise<string[] | undefined> {
  const out = path.join(copy.dir, ".git/karaburi-related.json");
  const names = files.map((name) => path.join(copy.dir, name));
  await runner.run(process.execPath, ["--input-type=module", "-e", LIST, out, ...names], cwd);
  if (!fs.existsSync(out)) return undefined;
  const found = JSON.parse(fs.readFileSync(out, "utf8")) as string[];
  fs.rmSync(out);
  return found.map((name) => path.relative(copy.dir, name).split(path.sep).join("/"));
}

/** Leaves out e2e tests, which can act on real services. */
export const withoutE2e = (tests: string[]): string[] => [...new Set(tests)].filter((name) => !isE2e(name));
