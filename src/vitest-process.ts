/** Runs Vitest in one process as often as its parent asks. `KeptVitest` starts it. */
import { createRequire } from "node:module";
import path from "node:path";
import { pathToFileURL } from "node:url";
import type { Reporter, TestCase, TestModule, TestSpecification, Vitest } from "vitest/node";
import type { Failure } from "./vitest.ts";

/** The changed files, and the test files to run in place of those the arguments name. */
export type Request = { changed: string[]; tests?: string[] } | "close";
/** The test files that ran, those in which anything failed, and what failed. */
export type Reply = { passed: boolean; ran: string[]; failing: string[]; failed: Failure[] };

let ended = new Set<TestModule>();
const reporter: Reporter = {
  onTestRunStart: () => void (ended = new Set()),
  onTestModuleEnd: (module) => void ended.add(module),
};

/** Undefined for a run that takes more than running test files, or for a Vitest that keeps its workers. */
async function start(args: string[]): Promise<{ vitest: Vitest; tests: TestSpecification[] } | undefined> {
  const entry = createRequire(path.join(process.cwd(), "-")).resolve("vitest/node");
  const { createVitest, parseCLI, version } = (await import(pathToFileURL(entry).href)) as typeof import("vitest/node");
  if (Number.parseInt(version, 10) < 4) return undefined;
  const { filter, options } = parseCLI(["vitest", ...args]);
  if (options.watch) return undefined;
  // As the command sets them.
  process.env.TEST = "true";
  process.env.VITEST = "true";
  process.env.NODE_ENV ??= options.mode ?? "test";
  const { reporter: _, ...others } = options as typeof options & { reporter?: unknown };
  const vitest = await createVitest("test", { ...others, watch: false, reporters: [reporter], includeTaskLocation: true });
  const { config, projects } = vitest;
  if (config.shard || config.standalone || config.mergeReports || config.coverage.enabled) return undefined;
  if (projects.some((project) => project.config.browser.enabled)) return undefined;
  return { vitest, tests: await vitest.getRelevantTestSpecifications(filter) };
}

const nameOf = (test: TestCase): string => {
  const names = [test.name];
  for (let at = test.parent; at.type === "suite"; at = at.parent) names.unshift(at.name);
  return names.join(" ");
};

function failuresOf(modules: TestModule[]): Failure[] {
  const all = modules.map((module) => ({ module, tests: [...module.children.allTests()] }));
  const failure = ({ moduleId }: TestModule, line: number, name: string, message = "") => ({ file: moduleId, line, name, message });
  return [
    ...all.filter(({ tests }) => tests.length === 0).map(({ module }) => failure(module, 0, "", module.errors()[0]?.message)),
    ...all.flatMap(({ module, tests }) =>
      tests.filter((test) => test.result().state === "failed").map((test) => {
        const error = test.result().errors?.[0];
        return failure(module, test.location?.line ?? 0, nameOf(test), error?.stack || error?.message);
      }),
    ),
  ];
}

let started: ReturnType<typeof start> | undefined;

async function answer(request: Request): Promise<Reply | undefined> {
  const run = await (started ??= start(process.argv.slice(2)));
  if (request === "close") await run?.vitest.close();
  if (request === "close" || !run) return undefined;
  const { vitest, tests } = run;
  for (const file of request.changed) vitest.invalidateFile(file);
  const isKnown = (file: string) => vitest.getModuleSpecifications(file).length > 0;
  if (request.tests && !request.tests.every(isKnown)) await vitest.globTestSpecifications(request.tests);
  process.exitCode = undefined;
  await vitest.runTestSpecifications(request.tests?.flatMap((file) => vitest.getModuleSpecifications(file)) ?? tests);
  const failing = [...ended].filter((module) => module.state() === "failed");
  return {
    passed: !process.exitCode,
    ran: [...ended].map((module) => module.moduleId),
    failing: failing.map((module) => module.moduleId),
    failed: failuresOf(failing),
  };
}

process.on("disconnect", () => process.exit());
process.on("message", (request: Request) => {
  answer(request).then(
    (reply) => (reply ? process.send!(reply) : process.exit()),
    () => process.exit(1),
  );
});
