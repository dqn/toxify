/** Runs Vitest in one process as often as karaburi asks, over its file 3. */
import fs from "node:fs";
import { createRequire, registerHooks, syncBuiltinESMExports } from "node:module";
import net from "node:net";
import path from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath, pathToFileURL } from "node:url";

let ended = new Set();
const reporter = {
  onTestRunStart: () => void (ended = new Set()),
  onTestModuleEnd: (module) => void ended.add(module),
};

/** Note the files that this process reads or imports from now on, until the function it returns is called. */
function noteReads(files) {
  const note = (name) => {
    if (typeof name === "string") files.add(path.resolve(name));
    if (name instanceof URL && name.protocol === "file:") files.add(fileURLToPath(name));
  };
  const noting = (object, names) => {
    const before = names.map((name) => [name, object[name]]);
    for (const [name, read] of before) object[name] = (...args) => (note(args[0]), Reflect.apply(read, object, args));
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

/** Undefined for a run that takes more than running test files, or for a Vitest that keeps its workers. */
async function start(args) {
  const entry = createRequire(path.join(process.cwd(), "-")).resolve("vitest/node");
  const { createVitest, parseCLI, version } = await import(pathToFileURL(entry).href);
  if (Number.parseInt(version, 10) < 4) return undefined;
  const { filter, options } = parseCLI(["vitest", ...args]);
  if (options.watch) return undefined;
  // As the command sets them.
  process.env.TEST = "true";
  process.env.VITEST = "true";
  process.env.NODE_ENV ??= options.mode ?? "test";
  const { reporter: _, ...others } = options;
  const early = new Set();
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
  let found;
  return { vitest, tests: () => (found ??= vitest.getRelevantTestSpecifications(filter)), bail: config.bail ?? 0, early };
}

function nameOf(test) {
  const names = [test.name];
  for (let at = test.parent; at.type === "suite"; at = at.parent) names.unshift(at.name);
  return names.join(" ");
}

function failuresOf(modules) {
  const all = modules.map((module) => ({ module, tests: [...module.children.allTests()] }));
  const failure = ({ moduleId }, line, name, message = "") => ({ file: moduleId, line, name, message });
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

function tookOf(module) {
  const { environmentSetupDuration, prepareDuration, setupDuration, collectDuration, duration } = module.diagnostic();
  return environmentSetupDuration + prepareDuration + setupDuration + collectDuration + duration;
}

async function run({ vitest, tests, bail, early }, request) {
  for (const file of request.changed) vitest.invalidateFile(file);
  for (const { config } of [vitest, ...vitest.projects]) config.bail = request.everyFailure ? 0 : bail;
  const isKnown = (file) => vitest.getModuleSpecifications(file).length > 0;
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

async function related({ vitest }, files) {
  vitest.config.related = files;
  try {
    return (await vitest.getRelevantTestSpecifications()).map((test) => test.moduleId);
  } finally {
    vitest.config.related = undefined;
  }
}

const started = start(process.argv.slice(2));
started.catch(() => process.exit(1));

async function answer(request) {
  const vitest = await started;
  if (request === "close") await vitest?.vitest.close();
  if (request === "close" || !vitest) return undefined;
  return "related" in request ? related(vitest, request.related) : run(vitest, request);
}

const channel = new net.Socket({ fd: 3, readable: true, writable: true });
channel.on("error", () => process.exit());
channel.on("close", () => process.exit());
createInterface({ input: channel }).on("line", (line) => {
  answer(JSON.parse(line)).then(
    (reply) => (reply ? channel.write(`${JSON.stringify(reply)}\n`) : process.exit()),
    () => process.exit(1),
  );
});
