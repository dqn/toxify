/** Runs Vitest in one process as often as maomao asks, over its file 3. */
import fs from "node:fs";
import { spawnSync } from "node:child_process";
import { createRequire, registerHooks, syncBuiltinESMExports } from "node:module";
import net from "node:net";
import os from "node:os";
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

/** The Vitest of a directory. */
const load = (directory) => import(pathToFileURL(createRequire(path.join(directory, "-")).resolve("vitest/node")).href);

/** Have Vitest keep what it makes of files for the next one, which finds it by the path and the text of a
 *  file. So that is nothing for those that a request named: a plugin can have made it from another text. */
function keepModules({ cache, config, projects }, directory) {
  const isOwn = (file) => texts.has(file) || file.includes("/.git/");
  for (const own of new Set([config, ...projects.map((project) => project.config)])) {
    cache._modules.defineCacheKeyGenerator(own, ({ id }) => (isOwn(id.split("?")[0]) ? false : undefined));
    own.fsModuleCachePath = directory;
  }
}

/** Undefined for a run that takes more than running test files, or for a Vitest that keeps its workers.
 *  With `report`, a file for the JSON report of each run, the requests alone name the test files. */
async function start(report, args, modules) {
  const { createVitest, JsonReporter, parseCLI, version } = await load(process.cwd());
  if (Number.parseInt(version, 10) < 4) return undefined;
  const { filter, options } = parseCLI(["vitest", ...args]);
  if (options.watch || (report && (filter.length > 0 || !JsonReporter))) return undefined;
  // As the command sets them.
  process.env.TEST = "true";
  process.env.VITEST = "true";
  process.env.NODE_ENV ??= options.mode ?? "test";
  const { reporter: _, ...others } = options;
  const early = new Set();
  const stop = noteReads(early);
  // Before version 5, this is not for everyone yet.
  const keeps = modules !== null && Number.parseInt(version, 10) >= 5;
  const json = report ? new JsonReporter({ outputFile: report }) : undefined;
  const vitest = await createVitest("test", {
    ...others,
    watch: false,
    reporters: json ? [reporter, json] : [reporter],
    includeTaskLocation: true,
    // A new Vitest would read what this one transformed, although it runs to do that by itself.
    ...(keeps ? { fsModuleCachePath: path.join(os.tmpdir(), "maomao-modules") } : { fsModuleCache: false }),
  });
  stop();
  if (typeof vitest.cache?._modules?.defineCacheKeyGenerator === "function" && keeps) keepModules(vitest, modules);
  // As its own start does.
  json?.onInit(vitest);
  for (const { vite } of [vitest, ...vitest.projects]) for (const name of vite.config.configFileDependencies) early.add(path.resolve(name));
  const { config, projects } = vitest;
  if (config.shard || config.standalone || config.mergeReports || config.coverage.enabled) return undefined;
  if (projects.some((project) => project.config.browser.enabled)) return undefined;
  for (const { vite } of [vitest, ...projects]) serveRunner(vite.config);
  // Workers take most of the memory. A thread does not take such options, and shares those of its process.
  const small = [...process.execArgv, "--heap-growing-percent=20"];
  // A call takes more of the stack where changes can be turned on, and has to go as deep as without that. This is twice
  // as much as usual, and a quarter of what systems give a process. A thread has more from the start.
  const deep = "--stack-size=1968";
  for (const { config } of projects) if (config.pool === "forks") config.execArgv = [deep, ...(config.execArgv ?? []), ...small];
  let found;
  return { vitest, tests: () => (found ??= vitest.getRelevantTestSpecifications(filter)), bail: config.bail ?? 0, early, setups: new Setups(projects) };
}

/** Have Vite load the runner of maomao for tests in an environment like a browser too, such as jsdom. What is in
 *  `.git` is not for browsers otherwise. */
function serveRunner(config) {
  const { fsDenyGlob: isDenied } = config;
  if (typeof isDenied === "function") config.fsDenyGlob = (file, ...rest) => !file.endsWith("/.git/maomao-runner.mjs") && isDenied(file, ...rest);
}

/** What the global setups of the projects saw, which only run once. */
class Setups {
  /** Whether each of them tells when it runs, and whether any ran. */
  isKnown = true;
  hasRun = false;
  /** The files with changes that were in place, and the files that were read meanwhile, as far as that shows here.
   *  What another process or a tool outside of JavaScript reads does not. */
  texts = new Map();
  files = new Set();
  changed = [];

  constructor(projects) {
    const own = projects.filter(({ config }) => [config.globalSetup ?? []].flat().length > 0);
    this.count = own.length;
    for (const project of own) {
      const { _initializeGlobalSetup: run } = project;
      if (typeof run !== "function" || !("_globalSetups" in project)) this.isKnown = false;
      else project._initializeGlobalSetup = async (...args) => (project._globalSetups ? undefined : this.during(() => run.apply(project, args)));
    }
  }

  async during(run) {
    if (!this.hasRun) this.texts = this.textsOf(this.changed);
    this.hasRun = true;
    const stop = noteReads(this.files);
    try {
      return await run();
    } finally {
      stop();
    }
  }

  textsOf = (files) => new Map(files.map((file) => [file, fs.readFileSync(file, "utf8")]));

  /** Whether they ran with other code than what the files have now. */
  isOutdated(changed) {
    this.changed = changed;
    return this.isKnown && this.hasRun && [...this.textsOf(changed)].some(([file, text]) => this.texts.get(file) !== text);
  }

  /** Whether all that they can have made of the files does what the code there does. */
  isFor = (changed) => this.count === 0 || (this.isKnown && !changed.some((file) => this.files.has(file)));
}

/** A message as text: what a test throws can have a list or an object for one. */
function textOf(message) {
  if (typeof message === "string") return message;
  return message == null ? "" : (JSON.stringify(message) ?? String(message));
}

function nameOf(test) {
  const names = [test.name];
  for (let at = test.parent; at.type === "suite"; at = at.parent) names.unshift(at.name);
  return names.join(" ");
}

const failure = ({ moduleId }, line, name, message = "") => ({ file: moduleId, line, name, message });

function failuresOf(modules) {
  const all = modules.map((module) => ({ module, tests: [...module.children.allTests()] }));
  return [
    ...all.filter(({ tests }) => tests.length === 0).map(({ module }) => failure(module, 0, "", textOf(module.errors()[0]?.message))),
    ...all.flatMap(({ module, tests }) =>
      tests.filter((test) => test.result().state === "failed").map((test) => {
        const error = test.result().errors?.[0];
        return failure(module, test.location?.line ?? 0, nameOf(test), textOf(error?.stack || error?.message));
      }),
    ),
  ];
}

/** The tests that did not run because a hook failed before them, each with what the hook said: those of a
 *  suite or a file that has an error and no test that ran, apart from the ones that were to be skipped anyway. */
function stoppedOf(modules) {
  const isSkipped = (test) => test.result().state === "skipped";
  const isStopped = (suite) => suite.errors().length > 0 && [...suite.children.allTests()].every(isSkipped);
  const stopperOf = (test) => {
    for (let at = test.parent; at; at = at.parent) if (isStopped(at)) return at;
  };
  return modules.flatMap((module) =>
    [...module.children.allTests()].flatMap((test) => {
      // The options have the mode from before the run, in which a test that a hook stops gets that of a skipped one.
      const by = !/^(skip|todo)$/.test(test.options.mode) && isSkipped(test) && stopperOf(test);
      return by ? [failure(module, test.location?.line ?? 0, nameOf(test), String(by.errors()[0].message ?? ""))] : [];
    }),
  );
}

function tookOf(module) {
  const { environmentSetupDuration, prepareDuration, setupDuration, collectDuration, duration } = module.diagnostic();
  return environmentSetupDuration + prepareDuration + setupDuration + collectDuration + duration;
}

/** The text of each file that a request named, when it did so last, or undefined for one that was missing. */
const texts = new Map();

function read(file) {
  try {
    return fs.readFileSync(file, "utf8");
  } catch {
    return undefined;
  }
}

const graphsOf = (vitest) => vitest.projects.flatMap(({ vite }) => Object.values(vite.environments).map(({ moduleGraph }) => moduleGraph));

/** Have Vite transform files again: those that a request names, and what a plugin can have made from
 *  them. The function it returns tells after the next run whether a changed file came in as it was
 *  before, which happens with a plugin that keeps what it read. */
function invalidate(vitest, { changed, restored = [] }) {
  const graphs = graphsOf(vitest);
  const resultsOf = (file) => graphs.flatMap((graph) => [...(graph.getModulesByFile(file) ?? [])].flatMap(({ transformResult }) => transformResult ?? []));
  const before = new Map();
  let isListed = true;
  for (const file of new Set([...changed, ...restored])) {
    const [last, now] = [texts.get(file), read(file)];
    if (texts.has(file) && last !== now && changed.includes(file)) before.set(file, new Set(resultsOf(file).map(({ code }) => code)));
    // What a module globs changes with the files there are.
    if (texts.has(file) && (last === undefined) !== (now === undefined)) isListed = false;
    texts.set(file, now);
  }
  const known = new Set(graphs.flatMap((graph) => [...graph.fileToModulesMap.keys()]));
  const isMade = (file) => (isListed ? !fs.existsSync(file) : !file.includes("/node_modules/"));
  const made = changed.length > 0 ? [...known].filter(isMade) : [];
  for (const file of [...changed, ...restored, ...made]) vitest.invalidateFile(file);
  // The code can be the same for another text, as when only its types changed.
  const isOld = (file, { code, map }) => (map?.sourcesContent ? !map.sourcesContent.includes(texts.get(file)) : before.get(file).has(code));
  return () => [...before.keys()].some((file) => resultsOf(file).some((result) => isOld(file, result)));
}

async function specsOf(vitest, files) {
  // A search for all test files takes longer, but only that finds those of a type check.
  const isTypes = (name) => /-d\.[^/]*$/.test(name);
  const isChecked = ({ config: { typecheck } }) => typecheck?.enabled && (files.some(isTypes) || !typecheck.include.every(isTypes));
  if (!vitest.projects.some(isChecked)) {
    const specs = files.map((file) => vitest.projects.filter((project) => fs.existsSync(file) && project.matchesTestGlob(file)).map((project) => project.createSpecification(file)));
    if (specs.every((found) => found.length > 0)) return specs.flat();
  }
  const isKnown = (file) => vitest.getModuleSpecifications(file).length > 0;
  if (!files.every(isKnown)) await vitest.globTestSpecifications(files);
  return files.flatMap((file) => vitest.getModuleSpecifications(file));
}

const ownWorkers = new WeakMap();

/** As many workers as a config has by itself, or fewer when others share the machine. */
function workersOf(config, { workers }) {
  if (!ownWorkers.has(config)) ownWorkers.set(config, config.maxWorkers);
  const own = ownWorkers.get(config);
  return workers === undefined ? own : Math.min(own ?? workers, workers);
}

/** The test files with those first that are named after a changed file. They notice most of the changes, which the
 *  others then need not try. */
function ownFirst(specs, changed) {
  const nameOf = (file) => path.basename(file).replace(/(\.(test|spec))?\.[cm]?[jt]sx?$/, "");
  const names = new Set(changed.map(nameOf));
  const isOwn = (spec) => names.has(nameOf(spec.moduleId));
  return [...specs.filter(isOwn), ...specs.filter((spec) => !isOwn(spec))];
}

/** Whether nothing but the test files can have loaded the changed files. */
function isForTests(vitest, specs, early, changed) {
  const hasSetup = [vitest.config, ...specs.map((spec) => spec.project.config)].some((config) => [config.globalSetup ?? []].flat().length > 0);
  return !hasSetup && !changed.some((file) => early.has(file));
}

async function run({ vitest, tests, bail, early }, request) {
  const isHidden = invalidate(vitest, request);
  for (const { config } of [vitest, ...vitest.projects]) Object.assign(config, { bail: request.everyFailure ? 0 : bail, maxWorkers: workersOf(config, request) });
  const specs = request.tests ? await specsOf(vitest, request.tests) : await tests();
  process.exitCode = undefined;
  const { unhandledErrors } = await vitest.runTestSpecifications(specs);
  // A new Vitest tells what kept this one from running any test, when that happens there too.
  if (report && ended.size === 0 && unhandledErrors.length > 0) return void (await vitest.close());
  const failing = [...ended].filter((module) => module.state() === "failed");
  return {
    passed: !process.exitCode,
    took: Object.fromEntries([...ended].map((module) => [module.moduleId, tookOf(module)])),
    failing: failing.map((module) => module.moduleId),
    failed: failuresOf(failing),
    stopped: stoppedOf(failing),
    ran: [...ended].flatMap((module) => [...module.children.allTests()]).filter((test) => /^(passed|failed)$/.test(test.result().state)).length,
    repeats: isForTests(vitest, specs, early, request.changed),
    hidden: isHidden(),
  };
}

/** The file of each module, given with a file that asks for it, or null where that is not one of the
 *  repository, or where the projects do not agree. */
async function resolveAll({ vitest }, { resolve }) {
  const aliases = new Set(vitest.projects.map(({ vite }) => JSON.stringify(vite.config.resolve.alias, (_, value) => (value instanceof RegExp ? String(value) : value))));
  if (aliases.size > 1) return { files: null };
  const { environments } = vitest.projects[0].vite;
  const { pluginContainer } = environments.ssr ?? Object.values(environments)[0];
  const find = async ([name, from]) => {
    const found = await pluginContainer.resolveId(name, from).catch(() => undefined);
    const file = found?.external ? undefined : found?.id.split("?")[0];
    return file && path.isAbsolute(file) && !file.includes("/node_modules/") ? file : null;
  };
  return { files: await Promise.all(resolve.map(find)) };
}

const containersOf = (vitest) => vitest.projects.map(({ vite }) => (vite.environments.ssr ?? Object.values(vite.environments)[0]).pluginContainer);
const codesOf = (containers, text, file) => Promise.all(containers.map(async (container) => (await container.transform(text, file)).code));

/** Whether the plugins can read each text as that of the file. */
async function readsOf({ vitest }, { reads: file, texts }) {
  const containers = containersOf(vitest);
  return Promise.all(texts.map((text) => codesOf(containers, text, file).then(() => true, () => false)));
}

/** Write what a worker gets to run of each text as that of the file, for each project that loaded it. Tells which of
 *  them some project can run. */
async function putAll({ vitest }, { put: file, texts }) {
  const can = texts.map(() => false);
  for (const { vite, config } of vitest.projects) {
    const environments = [vite.environments.ssr, ...Object.values(vite.environments)];
    const { pluginContainer } = environments.find((environment) => environment?.moduleGraph.getModuleById(file)) ?? {};
    // One that reads the file by itself does not get to see the text here.
    if (!pluginContainer || !vite.ssrTransform || (await pluginContainer.load(file).catch(() => true))) continue;
    for (const [at, [name, text]] of texts.entries()) {
      try {
        const { code, map } = await pluginContainer.transform(text, file);
        fs.writeFileSync(`${name}-${encodeURIComponent(config.name ?? "")}`, (await vite.ssrTransform(code, map, file, text)).code);
        can[at] = true;
      } catch {}
    }
    // What the file imports is as it was again.
    await pluginContainer.transform(read(file), file).catch(() => {});
  }
  return can;
}

/** Whether the plugins make the same code of each text as of the one that the file has. */
async function alikeOf({ vitest }, { alike: file, text, texts }) {
  const containers = containersOf(vitest);
  const codes = (text) => codesOf(containers, text, file);
  try {
    // One that reads the file by itself does not get to see the text here.
    for (const container of containers) if (await container.load(file)) return texts.map(() => false);
    const before = JSON.stringify(await codes(text));
    return await Promise.all(texts.map(async (text) => JSON.stringify(await codes(text).catch(() => undefined)) === before));
  } catch {
    return texts.map(() => false);
  }
}

/** Which of the files are test files, or null when every test file loads one of them. */
function testsAmong({ vitest }, { among }) {
  const setups = vitest.projects.flatMap(({ config }) => [config.setupFiles, config.globalSetup].flat().filter(Boolean));
  if (setups.some((file) => among.includes(path.resolve(file)))) return { files: null };
  return { files: among.filter((file) => vitest.projects.some((project) => project.matchesTestGlob(file))) };
}

/** How long a worker that shares tests may take besides ten times the test, in milliseconds. */
const SHARED = 20_000;

/** How much longer a file may take without a change, in milliseconds, as that is to end by itself. */
const UNCHANGED = 60_000;

/** How often to end what a worker waits for before this process ends. */
const MOST_ENDED = 5;

/** After how long to do so while a test file loads with changes on: after so many times what the longest one takes
 *  without them, and so many milliseconds. Several changes at once are tried apart then, which changes no verdict. */
const AWAITED = { alone: { times: 3, more: 3000 }, together: { times: 1.5, more: 1000 } };

/** End the processes that the last test of the worker started, and those that they did. One that hangs, which can
 *  be for the system's sake, keeps a worker that waits for it from ending it itself. Returns whether there was any. */
function endAwaited(log, worker) {
  const mark = `${path.basename(log)}-${worker}",`;
  const found = processes().map((one) => ({ ...one, turn: Number.parseInt(one.about.split(mark)[1] ?? "0", 10) }));
  const last = Math.max(...found.map(({ turn }) => turn));
  const ended = new Set(found.filter(({ pid, turn }) => turn > 0 && turn === last && `${pid}` !== worker.split("-")[0]).map(({ pid }) => pid));
  for (let count = -1; count !== ended.size; ) {
    count = ended.size;
    for (const { pid, parent } of found) if (ended.has(parent)) ended.add(pid);
  }
  for (const pid of ended) {
    try {
      process.kill(pid, "SIGKILL");
    } catch {}
  }
  return ended.size > 0;
}

/** Each process with the one that started it, and what tells its environment as far as that is known. */
function processes() {
  if (!fs.existsSync("/proc/self/environ")) {
    const { stdout } = spawnSync("ps", ["-AEwwo", "pid=,ppid=,command="], { encoding: "utf8", maxBuffer: 1e9 });
    return (stdout ?? "").split("\n").flatMap((line) => {
      const [, pid, parent, about] = /^\s*(\d+)\s+(\d+)\s(.*)$/.exec(line) ?? [];
      return pid ? [{ pid: Number(pid), parent: Number(parent), about }] : [];
    });
  }
  return fs.readdirSync("/proc").filter((name) => /^\d+$/.test(name)).flatMap((pid) => {
    try {
      const parent = Number(/^PPid:\s*(\d+)/m.exec(fs.readFileSync(`/proc/${pid}/status`, "utf8"))?.[1]);
      return [{ pid: Number(pid), parent, about: fs.readFileSync(`/proc/${pid}/environ`, "utf8") }];
    } catch {
      return [];
    }
  });
}

/** End a worker in which a test has gone on for too long with a change on, as nothing in it can end that, or this
 *  process where others cannot go on for it, and call `onOver` once nothing is left to do for the tests that workers share. Before that, end
 *  what the worker waits for. What it returns tells of that, and stops watching. */
function watch({ log, claims, patience, usual, spread }, { onOver, helpers }) {
  const files = new Map();
  /** The tests that each worker ran without a change, and what the last one reached and was tried with. */
  const ran = new Map();
  /** How long each shared test takes, and which files are done. */
  const [shared, over] = [new Map(), new Set()];
  let isOver = spread.length === 0;
  let [size, rest] = [0, ""];
  const look = () => {
    const now = Date.now();
    if (fs.statSync(log).size > size) {
      const added = fs.readFileSync(log).subarray(size);
      size += added.length;
      const lines = (rest + added.toString()).split("\n");
      rest = lines.pop();
      for (const entry of lines.map((line) => JSON.parse(line))) {
        const [kind, name, number, test, more] = entry;
        if (spread.includes(name)) {
          if (kind === "failing" || kind === "over") over.add(name);
          if (kind === "before") shared.set(`${name} ${test}`, more);
          if (kind === "try") files.set(`${name} ${number} ${test}`, { kind, name, number, test, worker: entry.at(-1), since: now, ended: 0 });
          if (kind === "tried" || kind === "loaded") files.delete(`${name} ${number} ${test}`);
          continue;
        }
        // Several workers can run the same file then, each with another change.
        const file = patience ? `${name} ${number}` : `${name} ${entry.at(-1)}`;
        const before = files.get(file);
        if (kind === "enters") ran.set(entry.at(-1), { tests: [], reached: [], tried: [] });
        if (kind === "test") Object.assign(ran.get(entry.at(-1)) ?? {}, { reached: entry[3], tried: [] }).tests?.push(entry[4]);
        if (kind === "try") ran.get(entry.at(-1))?.tried.push(number);
        const most = patience && typeof test === "number" ? test : undefined;
        files.set(file, { kind, name, number, most, worker: entry.at(-1), since: now, ended: 0, took: kind === "test" ? number : (before?.took ?? 0) });
      }
    }
    // One that has not ended without a change yet can take as long with it.
    const isUnchanged = (number) => String(number).startsWith("-");
    const limitOf = ({ name, number, most, test, took }) =>
      test === undefined ? (patience ? most ?? patience + (isUnchanged(number) ? UNCHANGED : 0) : 5000 + 10 * took) : SHARED + 10 * (test === "load" ? 0 : (shared.get(`${name} ${test}`) ?? Infinity));
    const isLate = (one) => one.kind === "try" && now - one.since > limitOf(one);
    const mostOf = (one) => {
      // A test that begins without a change tells its own limit.
      if (one.kind === "begin") return one.number * 1.5;
      if (one.kind !== "try" || one.test === "load") return Infinity;
      // Only those that last are shared.
      if (one.test !== undefined) return one.number === 0 ? Infinity : (shared.get(`${one.name} ${one.test}`) ?? Infinity) * AWAITED.alone.times + AWAITED.alone.more;
      // What fails for that in a load is loaded again, so that it need not wait for long.
      if (!patience) return limitOf(one) / 2;
      const { times, more } = String(one.number).includes(",") ? AWAITED.together : AWAITED.alone;
      return usual * times + more;
    };
    for (const one of files.values()) {
      if (one.ended >= MOST_ENDED || now - one.since <= mostOf(one)) continue;
      if (!endAwaited(log, one.worker)) continue;
      [one.since, one.ended] = [now, one.ended + 1];
      fs.writeFileSync(path.join(claims, `ended-${one.worker}`), "");
    }
    const late = [...files.values()].filter(isLate);
    // It is null for several changes at once, which are then tried one by one.
    for (const { name, number } of late) fs.appendFileSync(log, `${JSON.stringify(["late", name, Number(number)])}\n`);
    for (const [key, one] of files) {
      if (!late.includes(one)) continue;
      if (!(patience ? !isUnchanged(one.number) && one.test === undefined && endWorker(log, one.worker) : helpers?.replace(one, ran.get(one.worker)))) process.exit(1);
      files.delete(key);
      watching.ended++;
    }
    if (!isOver && spread.every((name) => over.has(name))) {
      isOver = true;
      onOver();
    }
  };
  const timer = setInterval(look, spread.length > 0 ? 100 : 500);
  /** `ended` is how many workers it ended. */
  const watching = { ended: 0, stop: () => clearInterval(timer) };
  return watching;
}

/** End a worker that is a process of its own, and what it waits for. Returns whether it is one. */
function endWorker(log, worker) {
  const [pid, thread] = worker.split("-").map(Number);
  if (thread !== 0 || pid === process.pid) return false;
  endAwaited(log, worker);
  try {
    process.kill(pid, "SIGKILL");
  } catch {}
  return true;
}

/** When a worker joins others on a test file: once one spent so long on its tests, in milliseconds, and what is
 *  left takes them about so many times as long as it does until the new one can begin. */
const JOIN = { spent: 200, times: 1.5 };
/** How many workers that only compute go on at once, when some of them are not needed. More of them get in each
 *  other's way where not all cores are as fast, or two of them are one. */
const COMPUTING = Math.ceil(os.availableParallelism() / 2);
/** How many workers a file gets at most, and how many go on with it after one that had to stop. */
const SESSIONS = { all: 40, after: 12 };
/** How often to look whether one is needed, in milliseconds. */
const LOOK_AROUND = 25;
/** Starts more workers on test files whose worker had to stop, or, where they may help, that have much left to try,
 *  while there is room for them. They tell each other what they do by files of a directory for each test file. */
class Helpers {
  pending = new Set();
  /** Whether the run is over that has each test file once. */
  isLast = false;

  constructor(vitest, specs, { claims, workers, log, plan, helps }) {
    this.vitest = vitest;
    Object.assign(this, { claims, log, plan, helps });
    const projects = [...new Set(specs.map((spec) => spec.project))];
    this.most = Math.min(workers, ...projects.map(({ config }) => workersOf(config, { workers }) ?? Infinity));
    this.files = specs.map((spec, at) => ({ spec, directory: path.join(claims, String(at)), hasLeft: false, count: 1, after: 0, isOver: false }));
    for (const { directory } of this.files) fs.mkdirSync(path.join(directory, "c"), { recursive: true });
    const boards = Object.fromEntries(specs.map((spec, at) => [`${spec.project.config.name ?? ""} ${spec.moduleId}`, at]));
    fs.writeFileSync(path.join(claims, "sharing"), JSON.stringify({ most: this.most, boards }));
    this.timer = setInterval(() => this.look(), LOOK_AROUND);
  }

  stop() {
    clearInterval(this.timer);
  }

  look() {
    for (const file of this.files) file.hasLeft ||= this.isLast || fs.existsSync(path.join(file.directory, "out-0"));
    const first = this.files.filter((file) => !file.hasLeft).length;
    while (first + this.pending.size < this.most && typeof this.vitest.pool?.runTests === "function") {
      const next = this.next(first + this.pending.size);
      if (!next) return;
      this.start(next);
    }
  }

  /** The file that needs one more worker most. */
  next(running) {
    let best;
    for (const file of this.files) {
      if (file.isOver || file.count >= SESSIONS.all) continue;
      const names = fs.readdirSync(file.directory);
      const workers = [...this.pending].filter((one) => one.file === file).length + Number(!file.hasLeft);
      // One that is gone without a word can take the next one with it too.
      const isGone = workers === 0 && !names.includes(`out-${file.count - 1}`);
      if (isGone) fs.writeFileSync(path.join(file.directory, "over"), "");
      file.isOver = isGone || names.includes("over");
      if (file.isOver) continue;
      if (workers === 0 && file.after < SESSIONS.after) return { file, isJoining: false };
      if (workers === 0 || !this.helps || !names.includes("busy") || names.includes("alone")) continue;
      const { spent, cost, left, share, isApart, fits } = JSON.parse(fs.readFileSync(path.join(file.directory, "busy"), "utf8"));
      const rank = left / workers;
      const isWorth = spent > JOIN.spent && rank > cost * JOIN.times && rank > (best?.rank ?? 0);
      // What short processes compute goes to all cores.
      if (isWorth && running < Math.min(fits, isApart ? this.most : COMPUTING / share)) best = { file, isJoining: true, rank };
    }
    return best;
  }

  start({ file, isJoining }) {
    file.count++;
    const joined = path.join(file.directory, "joined");
    if (isJoining) {
      if (!fs.existsSync(joined)) fs.writeFileSync(joined, "");
    } else {
      file.after++;
      fs.rmSync(joined, { force: true });
      fs.appendFileSync(path.join(file.directory, "progress"), "*\n");
    }
    const one = { file };
    this.pending.add(one);
    // What others left in their processes does not matter there.
    file.spec.project.config.isolate = true;
    one.ended = this.vitest.pool.runTests([file.spec], []).catch(() => {}).finally(() => this.pending.delete(one));
  }

  /** End a worker that does not get on with a change, and have others go on with its file without that one. Returns
   *  whether that is possible. `ran` has the tests that it ran without a change, and what the last one reached and was tried with. */
  replace({ name, number, worker }, ran) {
    const own = this.files?.find(({ spec, directory }) => spec.moduleId === name && fs.existsSync(path.join(directory, `by-${worker}`)));
    if (!own || !ran?.tests.length || !endWorker(this.log, worker)) return false;
    const inFile = (one) => path.join(own.directory, one);
    const { changes, noticed: states } = JSON.parse(fs.readFileSync(this.plan, "utf8"));
    const noticed = fs.openSync(states, "r+");
    fs.writeSync(noticed, Buffer.from([1]), 0, 1, number);
    fs.closeSync(noticed);
    const test = ran.tests.at(-1);
    const size = `c/size-${test}`;
    if (!fs.existsSync(inFile("done"))) {
      // It was alone until now, and what it tried holds.
      fs.appendFileSync(inFile("progress"), ran.tests.slice(0, -1).map((id) => `-${id}\n`).join(""));
      fs.writeFileSync(inFile("done"), JSON.stringify({ test, ids: ran.tried }));
    } else if (fs.existsSync(inFile(size))) {
      // The others take what it had for done.
      const count = JSON.parse(fs.readFileSync(inFile(size), "utf8"));
      const taken = fs.readdirSync(inFile("c")).filter((one) => one.startsWith(`${test}-`) && fs.readFileSync(inFile(`c/${one}`), "latin1") === worker);
      const isTaken = (id) => taken.includes(`${test}-${Math.floor(id / count)}`);
      const ids = ran.reached.flatMap((place) => changes[place]).filter((id) => isTaken(id) && !ran.tried.includes(id));
      fs.appendFileSync(this.log, `${JSON.stringify(["untried", name, ids])}\n`);
    }
    fs.appendFileSync(inFile("progress"), `!${test}\n`);
    const { before, pool } = JSON.parse(fs.readFileSync(inFile(`by-${worker}`), "utf8"));
    if (before > 0) fs.rmSync(path.join(this.claims, `pool-${pool}`), { force: true });
    fs.writeFileSync(inFile(`in-${before}`), "");
    fs.writeFileSync(inFile(`out-${before}`), "");
    return true;
  }

  /** Wait until nothing is left to do. Workers that still load a file then have nothing to try. */
  async end() {
    this.isLast = true;
    // One that ended can have left something for a new one.
    for (this.look(); this.pending.size > 0; this.look()) {
      await new Promise((resolve) => setTimeout(resolve, LOOK_AROUND));
      const isDone = ({ file: { directory } }) => {
        const names = fs.readdirSync(directory);
        return names.includes("over") && names.filter((name) => name.startsWith("in-")).every((name) => names.includes(name.replace("in-", "out-")));
      };
      if (this.pending.size === 0 || ![...this.pending].every(isDone)) continue;
      const ended = [...this.pending].map((one) => one.ended);
      await this.vitest.cancelCurrentRun("keyboard-input").catch(() => {});
      await Promise.all(ended);
      this.vitest.isCancelling = false;
    }
  }
}

/** How many more workers than run at once there are for what is left by one that had to stop. */
const SPARE = 3;

/** Run the tests with the runner of maomao, which turns on one change after another. */
async function sweep({ vitest, tests, early, setups }, request) {
  if (setups.isOutdated(request.changed)) return { tests: [], outdated: true };
  const isHidden = invalidate(vitest, request);
  const configs = [vitest.config, ...vitest.projects.map((project) => project.config)];
  const index = path.join(path.dirname(createRequire(path.join(process.cwd(), "-")).resolve("vitest/node")), "index.js");
  const { TestRunner } = await import(pathToFileURL(index).href);
  if (!TestRunner?.getTestFn || configs.some((config) => config.runner || /^vm/.test(String(config.pool)))) return { tests: null };
  const browser = path.join(path.dirname(index), "browser.js");
  const source = fs.readFileSync(request.sweep, "utf8");
  if (source.includes('"VITEST"')) fs.writeFileSync(request.sweep, source.replaceAll('"VITEST"', JSON.stringify(index)).replaceAll('"BROWSER"', JSON.stringify(browser)));
  let specs = request.tests ? await specsOf(vitest, request.tests) : await tests();
  if (request.reloads) {
    if (!(await import(pathToFileURL(browser).href).catch(() => undefined))?.startTests) return { tests: null };
    // A worker takes the files of any spec, as long as it is made for them. Some can end early.
    const isOne = new Set(specs.map((spec) => spec.project)).size === 1;
    if (isOne) fs.writeFileSync(path.join(request.claims, "one-project"), "");
    const count = request.workers + SPARE;
    specs = isOne ? Array.from({ length: count }, (_, at) => specs[at % specs.length]) : specs.flatMap((spec) => Array(count).fill(spec));
  }
  const isSpread = request.spread.length > 0;
  if (isSpread) {
    // Those of several projects would have to be told apart, and one worker would wait for another one.
    if (specs.length !== request.spread.length || configs.some((config) => (workersOf(config, request) ?? Infinity) < 2)) return { tests: null };
    specs = Array.from({ length: request.copies }, () => specs).flat();
  }
  if (new Set(specs.map((spec) => spec.project)).size === 1) fs.appendFileSync(request.log, `${JSON.stringify(["all", specs.map((spec) => spec.moduleId)])}\n`);
  const before = configs.map(({ runner, bail, isolate, execArgv }) => ({ runner, bail, isolate, execArgv }));
  for (const config of configs) Object.assign(config, { runner: request.sweep, bail: 0, maxWorkers: workersOf(config, request) });
  // Those that are to start together have to know for how many there is room.
  fs.writeFileSync(path.join(request.claims, "workers"), String(Math.min(request.workers, ...configs.map((config) => Number(config.maxWorkers) || Infinity))));
  // This makes code slower, which does not matter beside tests that wait.
  if (request.waits) for (const config of configs) if (config.pool === "forks") config.execArgv = [...(config.execArgv ?? []), "--optimize-for-size"];
  // With a change on from the start, each test file is the first one in its worker.
  if (request.patience || isSpread) for (const config of configs) config.isolate = true;
  // The order of the files is that in which they most likely notice something.
  const { sequence } = vitest.config;
  const { sequencer } = sequence;
  const own = new sequencer(vitest);
  const isInOrder = request.patience || isSpread;
  sequence.sequencer = class {
    sort = async (files) => (isInOrder ? files : ownFirst(await own.sort(files), request.changed));
    shard = async (files) => files;
  };
  // Vitest 5 keeps the one that it made first.
  vitest.getSequencer = () => new sequence.sequencer();
  const helpers = request.patience || isSpread ? undefined : new Helpers(vitest, specs, request);
  const watching = watch(request, { onOver: () => void vitest.cancelCurrentRun("keyboard-input").catch(() => {}), helpers });
  try {
    await vitest.runTestSpecifications(specs);
    await helpers?.end();
    // What is left once there are none to take the place of those that were ended.
    for (let known = 0; request.reloads && watching.ended - known > SPARE; ) {
      known = watching.ended;
      await vitest.runTestSpecifications(specs);
    }
    // What a worker waited for had to be ended, which can be for the system's sake. Those loads are free again.
    const specOf = ({ file, project }) => specs.find((spec) => spec.moduleId === file && (spec.project.config.name ?? "") === project);
    const done = new Map();
    while (true) {
      const held = fs.readdirSync(request.claims).filter((name) => name.startsWith("held-"));
      const again = held.map((name) => JSON.parse(fs.readFileSync(path.join(request.claims, name), "utf8"))).filter(({ claim, times }) => done.get(claim) !== times);
      if (again.length === 0) break;
      for (const { claim, times } of again) {
        done.set(claim, times);
        fs.rmSync(claim);
      }
      await vitest.runTestSpecifications(again.map(specOf));
    }
  } finally {
    watching.stop();
    helpers?.stop();
    sequence.sequencer = sequencer;
    delete vitest.getSequencer;
    configs.forEach((config, at) => Object.assign(config, before[at]));
  }
  process.exitCode = undefined;
  if (isHidden()) return { tests: null };
  return { tests: [...new Set(specs.map((spec) => spec.moduleId))], repeats: setups.isFor(request.changed) && !request.changed.some((file) => early.has(file)) };
}

/** The names of the tests in the files as they are, or null when it cannot tell. */
async function list({ vitest }, request) {
  const isHidden = invalidate(vitest, request);
  const { testModules } = await vitest.collectTests(await specsOf(vitest, request.list));
  const isLoaded = (module) => module.errors().length === 0 && [...module.children.allSuites()].every((suite) => suite.errors().length === 0);
  if (isHidden() || !testModules.every(isLoaded)) return { names: null };
  const tests = testModules.flatMap((module) => [...module.children.allTests()]).filter((test) => test.result().state !== "skipped");
  return { names: tests.map((test) => ({ file: test.module.moduleId, name: test.fullName })) };
}

/** Those of a part of the test files that import any of the files. */
async function related({ vitest }, { related, part: [index, count] }) {
  // Another process can find the test files in another order.
  const all = count > 1 ? [...new Set((await vitest.globTestSpecifications()).map((test) => test.moduleId))].sort() : [];
  const own = all.filter((_, at) => at % count === index);
  if (own.length === 0 && count > 1) return [];
  vitest.config.related = related;
  try {
    return (await vitest.getRelevantTestSpecifications(own)).map((test) => test.moduleId);
  } finally {
    vitest.config.related = undefined;
  }
}

const [like, report, ...args] = process.argv.slice(2);
// This takes a while, and the files of the current directory need not be there for it.
load(like).catch(() => {});
let open;
const started = new Promise((resolve) => (open = resolve)).then((modules) => start(report, args, modules));
started.catch(() => process.exit(1));

async function answer(request) {
  const vitest = await started;
  if (request === "close") await vitest?.vitest.close();
  if (request === "close" || !vitest) return undefined;
  if ("related" in request) return related(vitest, request);
  if ("sweep" in request) return sweep(vitest, request);
  if ("resolve" in request) return resolveAll(vitest, request);
  if ("put" in request) return putAll(vitest, request);
  if ("alike" in request) return alikeOf(vitest, request);
  if ("reads" in request) return readsOf(vitest, request);
  if ("among" in request) return testsAmong(vitest, request);
  return "list" in request ? list(vitest, request) : run(vitest, request);
}

const channel = new net.Socket({ fd: 3, readable: true, writable: true });
channel.on("error", () => process.exit());
channel.on("close", () => process.exit());
createInterface({ input: channel }).on("line", (line) => {
  const request = JSON.parse(line);
  if (request.modules !== undefined) return open(request.modules);
  answer(request).then(
    (reply) => (reply ? channel.write(`${JSON.stringify(reply)}\n`) : process.exit()),
    () => process.exit(1),
  );
});
