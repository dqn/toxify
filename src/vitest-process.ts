/** Runs Vitest in one process as often as its parent asks. `KeptVitest` starts it. */
import fs from "node:fs";
import { createRequire, registerHooks, syncBuiltinESMExports } from "node:module";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import type { Reporter, TestCase, TestModule, TestSpecification, Vitest } from "vitest/node";
import type { Failure } from "./vitest.ts";

/** The changed files, and the test files to run in place of those the arguments name. */
export type RunRequest = { changed: string[]; tests?: string[]; everyFailure?: boolean };
/** Asks for the test files that import any of the files. */
export type RelatedRequest = { related: string[] };
export type Request = RunRequest | RelatedRequest | "close";
export type Reply = {
  passed: boolean;
  /** The test files that ran, with how long each took in milliseconds, and those in which anything failed. */
  took: Record<string, number>;
  failing: string[];
  failed: Failure[];
  /** How many tests were not skipped. */
  ran: number;
  /** Whether nothing but the test files can have loaded the changed files, which a new Vitest does again. */
  repeats: boolean;
};

let ended = new Set<TestModule>();
const reporter: Reporter = {
  onTestRunStart: () => void (ended = new Set()),
  onTestModuleEnd: (module) => void ended.add(module),
};

/** Note the files that this process reads or imports from now on, until the function it returns is called. */
function noteReads(files: Set<string>): () => void {
  const note = (name: unknown) => {
    if (typeof name === "string") files.add(path.resolve(name));
    if (name instanceof URL && name.protocol === "file:") files.add(fileURLToPath(name));
  };
  const noting = <T extends object, K extends keyof T>(object: T, names: K[]) => {
    const before = names.map((name) => [name, object[name]] as const);
    for (const [name, original] of before) {
      const read = original as (...args: unknown[]) => unknown;
      object[name] = ((...args: unknown[]) => (note(args[0]), Reflect.apply(read, object, args))) as T[K];
    }
    return () => before.forEach(([name, original]) => (object[name] = original));
  };
  const hooks = registerHooks({
    load(url, context, next) {
      if (url.startsWith("file:")) note(new URL(url));
      return next(url, context);
    },
  });
  const restore = [noting(fs, ["readFileSync", "readFile", "openSync", "open", "createReadStream"]), noting(fs.promises, ["readFile", "open"])];
  syncBuiltinESMExports();
  return () => {
    for (const one of restore) one();
    syncBuiltinESMExports();
    hooks.deregister();
  };
}

type Started = { vitest: Vitest; tests: () => Promise<TestSpecification[]>; bail: number; early: Set<string> };

/** Undefined for a run that takes more than running test files, or for a Vitest that keeps its workers. */
async function start(args: string[]): Promise<Started | undefined> {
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
  const early = new Set<string>();
  const stop = noteReads(early);
  const vitest = await createVitest("test", {
    ...others,
    watch: false,
    reporters: [reporter],
    includeTaskLocation: true,
    // A new Vitest would read what this one transformed, although it runs to do that by itself.
    fsModuleCache: false,
  });
  stop();
  for (const { vite } of [vitest, ...vitest.projects]) for (const name of vite.config.configFileDependencies) early.add(path.resolve(name));
  const { config, projects } = vitest;
  if (config.shard || config.standalone || config.mergeReports || config.coverage.enabled) return undefined;
  if (projects.some((project) => project.config.browser.enabled)) return undefined;
  let found: Promise<TestSpecification[]> | undefined;
  return { vitest, tests: () => (found ??= vitest.getRelevantTestSpecifications(filter)), bail: config.bail ?? 0, early };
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

const tookOf = (module: TestModule): number => {
  const { environmentSetupDuration, prepareDuration, setupDuration, collectDuration, duration } = module.diagnostic();
  return environmentSetupDuration + prepareDuration + setupDuration + collectDuration + duration;
};

async function run({ vitest, tests, bail, early }: Started, request: RunRequest): Promise<Reply> {
  for (const file of request.changed) vitest.invalidateFile(file);
  for (const { config } of [vitest, ...vitest.projects]) config.bail = request.everyFailure ? 0 : bail;
  const isKnown = (file: string) => vitest.getModuleSpecifications(file).length > 0;
  if (request.tests && !request.tests.every(isKnown)) await vitest.globTestSpecifications(request.tests);
  const specs = request.tests?.flatMap((file) => vitest.getModuleSpecifications(file)) ?? (await tests());
  process.exitCode = undefined;
  await vitest.runTestSpecifications(specs);
  const failing = [...ended].filter((module) => module.state() === "failed");
  const hasSetup = [vitest.config, ...specs.map((spec) => spec.project.config)].some((config) => [config.globalSetup ?? []].flat().length > 0);
  return {
    passed: !process.exitCode,
    took: Object.fromEntries([...ended].map((module) => [module.moduleId, tookOf(module)])),
    failing: failing.map((module) => module.moduleId),
    failed: failuresOf(failing),
    ran: [...ended].flatMap((module) => [...module.children.allTests()]).filter((test) => /^(passed|failed)$/.test(test.result().state)).length,
    repeats: !hasSetup && !request.changed.some((file) => early.has(file)),
  };
}

async function related({ vitest }: Started, files: string[]): Promise<string[]> {
  vitest.config.related = files;
  try {
    return (await vitest.getRelevantTestSpecifications()).map((test) => test.moduleId);
  } finally {
    vitest.config.related = undefined;
  }
}

const started = start(process.argv.slice(2));
started.catch(() => process.exit(1));

async function answer(request: Request): Promise<Reply | string[] | undefined> {
  const vitest = await started;
  if (request === "close") await vitest?.vitest.close();
  if (request === "close" || !vitest) return undefined;
  return "related" in request ? related(vitest, request.related) : run(vitest, request);
}

process.on("disconnect", () => process.exit());
process.on("message", (request: Request) => {
  answer(request).then(
    (reply) => (reply ? process.send!(reply) : process.exit()),
    () => process.exit(1),
  );
});
