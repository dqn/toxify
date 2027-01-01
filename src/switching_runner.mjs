/** Runs each test with one change after another turned on, in the worker that loaded it once. maomao
 *  puts the runner of Vitest and the file of the plan in place of the names in capitals. */
import { execFile, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import * as vitest from "VITEST";

const { performance, setImmediate, setTimeout, clearTimeout, setInterval, clearInterval, process } = globalThis;
const Runner = vitest.TestRunner ?? vitest.VitestTestRunner;
const plan = JSON.parse(fs.readFileSync("PLAN", "utf8"));
const log = fs.openSync(plan.log, "a");
/** A byte for each change, which is 1 once a test noticed it, and 2 when it is not to be tried. */
const noticed = fs.openSync(plan.noticed, "r+");

const note = (...entry) => fs.writeSync(log, `${JSON.stringify(entry)}\n`);
const byte = Buffer.alloc(1);
const stateOf = (id) => (fs.readSync(noticed, byte, 0, 1, id) === 1 ? byte[0] : 0);
const isOpen = (id) => stateOf(id) === 0 || (stateOf(id) === 1 && plan.every);

/** What the code of the files with changes asks, at each place that it reaches. */
const run = (globalThis.__maomao_run ??= {
  /** The changes that are on, by their places. */
  on: new Map(),
  /** What the code does at each place: 0 when it only goes on as it is, and otherwise it calls `reach`. */
  states: new Int32Array(plan.changes.length).fill(-1),
  /** The places that got 0 there since the last change to what follows. */
  settled: [],
  /** The places that the test has reached, or undefined while none runs. */
  noted: undefined,
  get reached() {
    return this.noted;
  },
  set reached(places) {
    this.noted = places;
    this.unsettle();
  },
  /** Have the code call `reach` again wherever it comes. */
  unsettle() {
    for (const place of this.settled) this.states[place] = -1;
    this.settled.length = 0;
  },
  /** The places that something reached while no test ran, such as the loading of the module. */
  outside: new Set(),
  /** How often the change may be reached, which a loop without an end soon is. */
  left: 0,
  /** What the constants are with the change on, by the number of the change. */
  values: new Map(),
  /** Whether each change so far gives the same value wherever its code ran, for those that only give one.
   *  This is undefined unless a test runs without a change. */
  seen: undefined,
  /** How often loops went on since the changes were set, and how often they do before the next look at
   *  the time. */
  rounds: 0,
  next: 0,
  /** When the changes were set. */
  since: 0,
  /** How long the tests take without a change, how often their loops go on, and how long they may take at
   *  most, as far as that is known. */
  usual: undefined,
  /** Whether a loop had to be ended. */
  isEndless: false,
  /** Called each time that a loop goes on. Nothing else can end one that waits for nothing. */
  go() {
    if (++this.rounds < this.next) return;
    this.next = this.rounds + ROUNDS.look;
    if (this.on.size === 0 || this.usual === undefined) return;
    const took = performance.now() - this.since;
    const { times, rounds } = this.on.size > 1 ? SHARED : { times: PATIENCE.times, rounds: ROUNDS.times };
    const isLong = took > this.usual.took * times + ROUNDS.ms && this.rounds > this.usual.rounds * rounds + ROUNDS.more;
    if (!this.isEndless && !isLong && took < this.usual.most) return;
    [this.isEndless, this.next] = [true, 0];
    throw new Error("maomao: a loop does not end");
  },
  reach(place) {
    if (this.noted === undefined) this.outside.add(place);
    else this.noted.add(place);
    const on = this.on.get(place);
    if (on === undefined) {
      this.states[place] = 0;
      this.settled.push(place);
      return 0;
    }
    if (this.left-- < 0) this.endUnlessUsual();
    return on;
  },
  /** End what reaches the change so often that only a test that takes long as it is can. */
  endUnlessUsual() {
    const took = performance.now() - this.since;
    const isUsual = this.usual !== undefined && took < Math.min(this.usual.took * (this.on.size > 1 ? SHARED : PATIENCE).times + ROUNDS.ms, this.usual.most);
    if (this.isEndless || !isUsual) {
      [this.isEndless, this.left] = [true, 0];
      throw new Error("maomao: reached too often");
    }
    this.left = ROUNDS.look;
  },
});

/** How often the changes that are on were set, which tells the processes of one run of a test from others. */
let turn = 0;

/** Turn on these changes and no others, here and in the processes that start from now on. */
function turnOn(ids) {
  run.on = new Map(ids.map((id) => [plan.places[id], id]));
  run.unsettle();
  run.left = MOST;
  [run.rounds, run.next, run.since, run.isEndless] = [0, ROUNDS.look, performance.now(), false];
  process.env.MAOMAO_RUN = JSON.stringify([[...run.on], apart, ++turn]);
}

/** Whether what ran with the changes did not end by itself. */
const isLate = () => run.isEndless;

/** Where the processes that this worker starts note the places that they reach. */
const apart = `${plan.log}-${process.pid}-${process.env.VITEST_WORKER_ID ?? 0}`;

/** The places that they reached since the last call. */
function reachedApart() {
  if (!fs.existsSync(apart)) return [];
  // One can note more meanwhile.
  fs.renameSync(apart, `${apart}-read`);
  return fs.readFileSync(`${apart}-read`, "utf8").split("\n").filter(Boolean).map(Number);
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

/** How much memory the processes take that this worker started, and those that they did, in MiB. With
 *  `since`, only those count that started in that turn. */
async function memoryOfProcesses(since) {
  const rows = [];
  const mark = since === undefined ? undefined : `${JSON.stringify(apart)},${since}]`;
  const own = new Set(mark ? [] : [process.pid]);
  if (fs.existsSync("/proc/self/status")) {
    for (const pid of fs.readdirSync("/proc").filter((name) => /^\d+$/.test(name))) {
      try {
        const status = fs.readFileSync(`/proc/${pid}/status`, "utf8");
        rows.push([pid, /^PPid:\s*(\d+)/m.exec(status)?.[1], /^VmRSS:\s*(\d+)/m.exec(status)?.[1]].map((value) => Number(value ?? 0)));
        if (mark && fs.readFileSync(`/proc/${pid}/environ`, "utf8").includes(mark)) own.add(Number(pid));
      } catch {}
    }
  } else {
    const args = mark ? ["-AEwwo", "pid=,ppid=,rss=,command="] : ["-Ao", "pid=,ppid=,rss="];
    const listed = await new Promise((resolve) => execFile("ps", args, { maxBuffer: 1e9 }, (_, stdout) => resolve(stdout ?? "")));
    for (const line of listed.split("\n")) {
      const row = line.trim().split(/\s+/, 3).map(Number);
      rows.push(row);
      if (mark && line.includes(mark)) own.add(row[0]);
    }
  }
  for (let count = 0; count !== own.size; ) {
    count = own.size;
    for (const [pid, parent] of rows) if (own.has(parent)) own.add(pid);
  }
  return rows.reduce((sum, [pid, , kib]) => (pid !== process.pid && own.has(pid) ? sum + kib / 1024 : sum), 0);
}

/** Whether a process that this worker started itself is still there. */
const hasChildren = () => (process._getActiveHandles?.() ?? []).some((handle) => handle.spawnfile && handle.exitCode === null);

/** End the processes that started with a change on and are still there. One can go on for good, and Vitest
 *  waits for those that write where this worker does. With `all`, every process that this worker started
 *  goes. */
function endLeftovers({ all }) {
  const found = processes();
  const isOurs = ({ about }) => about.includes("MAOMAO_RUN=[[[") && about.includes(JSON.stringify(apart));
  const left = new Set(found.filter((one) => isOurs(one) || (all && one.parent === process.pid)).map(({ pid }) => pid));
  for (let count = 0; count !== left.size; ) {
    count = left.size;
    for (const { pid, parent } of found) if (left.has(parent)) left.add(pid);
  }
  left.delete(process.pid);
  for (const pid of left) {
    try {
      process.kill(pid, "SIGKILL");
    } catch {}
  }
}

/** How much longer than without a change a test may take, in milliseconds. */
const PATIENCE = { times: 3, more: 2000 };
/** How much more memory its processes may take than without a change once it takes longer, in MiB, and how
 *  much when a test ended too soon to tell. */
const ROOM = { times: 2, more: 128, unknown: 512 };
const roomFor = (usual) => (usual > 0 ? usual * ROOM.times + ROOM.more : ROOM.unknown);
/** How often to look at the memory, in milliseconds. */
const LOOK = 200;
const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const MOST = 1e6;
/** How much more often than without a change the loops of a test may go on once it also takes longer, in
 *  milliseconds, and how often to look at the time. */
const ROUNDS = { times: 10, more: 1e5, ms: 100, look: 1e4 };
/** Several changes at once can make a test take much longer than any of them does, and are then tried apart. */
const SHARED = { times: 1.5, rounds: 2 };
turnOn([]);

const failureOf = (test, error) => ({ line: test?.location?.line ?? 0, name: nameOf(test), message: String(error?.stack || error?.message || error) });

function nameOf(test) {
  const names = [];
  for (let at = test; at && at !== at.file; at = at.suite) names.unshift(at.name);
  return names.join(" ");
}

/** An error that nothing catches comes up only then. */
const settled = () => new Promise((resolve) => setImmediate(resolve));

class SwitchingRunner extends Runner {
  file = "";
  /** What an error that no test caught says. */
  uncaught;
  /** Set once a test failed without a change after it had passed. */
  isSpoilt = false;
  /** Whether a process that a test started reached a place. */
  hasChildren = false;

  onCollected(files) {
    const inOrder = (task) => {
      task.concurrent = false;
      task.tasks?.forEach(inOrder);
    };
    files.forEach(inOrder);
    for (const { filepath, result } of files) note(result?.state === "fail" ? "failing" : "start", filepath, run.rounds);
    const caught = (error) => void (this.uncaught ??= error ?? new Error("rejected"));
    process.on("unhandledRejection", caught).on("uncaughtException", caught);
    return super.onCollected?.(files);
  }

  async onBeforeRunTask(test) {
    await super.onBeforeRunTask(test);
    // A worker can have several files at once.
    this.file = test.file.filepath;
    if (test.mode !== "run" && test.mode !== "queued") return;
    if (this.isSpoilt || plan.spare.includes(test.id)) {
      test.mode = "skip";
      return;
    }
    // The test itself ends the loop.
    test.repeats = Number.MAX_SAFE_INTEGER;
    test.retry = 0;
    this.test = { step: "before", queue: [], limit: undefined, started: 0, took: 0, rounds: 0, memory: 0, isCut: false };
  }

  onBeforeTryTask(test, options) {
    // Before Vitest 5, a test that failed once stays failed for the runs after it.
    test.result.state = "run";
    test.result.errors = undefined;
    if (test.result.attempts) test.result.attempts.length = 0;
    super.onBeforeTryTask(test, options);
    const { step, id } = this.test;
    this.uncaught = undefined;
    // What something reached that a test did not start.
    if (step === "before") for (const place of reachedApart()) run.outside.add(place);
    [run.reached, run.values] = [new Set(), new Map()];
    run.seen = step === "before" ? new Map() : undefined;
    run.usual = { took: this.test.took, rounds: this.test.rounds, most: this.test.limit };
    turnOn(step === "change" ? [id] : []);
    this.test.isCut = false;
    this.test.started = performance.now();
  }

  async runTask(test) {
    const body = Runner.getTestFn(test);
    const own = this.test;
    if (own.step === "again") return body();
    const [isChanged, since] = [own.step === "change", turn];
    let giveUp;
    const late = new Promise((_, reject) => {
      giveUp = (why) => {
        own.isCut = true;
        reject(new Error(why));
      };
    });
    let [isMeasuring, isOver] = [false, false];
    const measure = async () => {
      // With a change, only what takes longer than without one can be a process that goes on for good.
      if (isMeasuring || !hasChildren() || (isChanged && performance.now() - own.started <= own.took)) return;
      isMeasuring = true;
      const memory = await memoryOfProcesses(since);
      isMeasuring = false;
      if (isOver) return;
      if (!isChanged) own.memory = Math.max(own.memory, memory);
      else if (memory > roomFor(own.memory)) giveUp(`Test took more than ${Math.round(roomFor(own.memory))} MiB.`);
    };
    const measuring = setInterval(measure, LOOK);
    const timer = isChanged ? setTimeout(() => giveUp(`Test timed out in ${Math.round(own.limit)}ms.`), own.limit) : undefined;
    try {
      return await Promise.race([body(), late]);
    } finally {
      isOver = true;
      clearTimeout(timer);
      clearInterval(measuring);
    }
  }

  async onAfterRetryTask(test, options) {
    await super.onAfterRetryTask?.(test, options);
    await settled();
    if (this.test.isCut) {
      // They would go on beside the runs after this one. What waits for them in the test goes on first.
      endLeftovers({ all: false });
      for (let tries = 0; tries < 20 && hasChildren(); tries++) await pause(5);
    }
    const { reached, seen } = run;
    for (const place of reachedApart()) {
      reached?.add(place);
      // What another process makes of them stays there.
      for (const id of plan.changes[place] ?? []) seen?.delete(id);
      this.hasChildren = true;
    }
    if (isLate()) note("late", this.file, this.test.id);
    const { rounds } = run;
    [run.reached, run.seen] = [undefined, undefined];
    turnOn([]);
    const { result } = test;
    if (result.pending || result.state === "skip") return;
    const isFailed = this.uncaught !== undefined || (result.state === "fail") !== Boolean(test.fails);
    this.next(test, isFailed, { reached, seen, rounds });
    if (this.test.step === "over") result.pending = true;
  }

  /** Go on after a run of the test. */
  next(test, isFailed, { reached, seen, rounds }) {
    const own = this.test;
    if (own.step === "before") {
      own.took = performance.now() - own.started;
      own.rounds = rounds;
      own.limit = own.took * PATIENCE.times + PATIENCE.more;
      note("test", this.file, Math.round(own.took), [...reached], test.id, rounds);
      if (isFailed) {
        note("failing", this.file);
        own.step = "over";
        return;
      }
      const within = [...reached].filter((place) => !run.outside.has(place)).flatMap((place) => plan.changes[place] ?? []);
      // With one that gives the same values, the test would run as it just did.
      own.queue = within.filter((id) => seen.get(id) !== true);
    } else if (own.step === "change") {
      if (isFailed) {
        own.failure = failureOf(test, this.uncaught ?? test.result.errors?.[0]);
        own.step = "again";
        return;
      }
    } else if (isFailed) {
      // What the change did is still there, or the test passes only once.
      this.isSpoilt = true;
      note("spoilt", this.file, own.id);
      own.step = "over";
      return;
    } else {
      note("noticed", this.file, own.id, own.failure);
      fs.writeSync(noticed, Buffer.from([1]), 0, 1, own.id);
    }
    while (own.queue.length > 0) {
      own.id = own.queue.shift();
      if (!isOpen(own.id)) continue;
      note("try", this.file, own.id);
      own.step = "change";
      return;
    }
    own.step = "over";
  }

  async onAfterRunSuite(suite) {
    if ("filepath" in suite) {
      if (suite.result?.state === "fail") note("failing", suite.filepath);
      for (const place of reachedApart()) run.outside.add(place);
      if (this.hasChildren) endLeftovers({ all: false });
      note("end", suite.filepath, [...run.outside]);
    }
    return super.onAfterRunSuite(suite);
  }
}

/** How long a file may take to load, in milliseconds, for a loop in it not to count as one without an end. */
const LOADING = 500;

/** The settings with that much more time for each test, in milliseconds, as others run beside it. */
const withPatience = (config, ms) => {
  const longer = (time) => (time > 0 ? time + ms : time);
  return { ...config, testTimeout: longer(config.testTimeout), hookTimeout: longer(config.hookTimeout) };
};

/** Runs a test file with changes turned on from the start: one that the loading of the file can reach, or
 *  several at once that its tests pass with one by one. */
class LoadingRunner extends Runner {
  file = "";
  ids = [];
  /** The tests to leave out. */
  spare = [];
  /** As for the run. */
  usual;
  /** Whether what comes next says nothing more. */
  isOver = false;
  isNoticed = false;

  onBeforeCollect(paths) {
    this.file = paths[0];
    this.ids = this.claim();
    // Nothing is left to try, so this ends here.
    if (!this.ids) throw new Error("maomao: nothing to try");
    // Several workers can load the file without a change, which only differ in this.
    this.label = this.ids.join() || `-${process.pid}`;
    note("try", this.file, this.label);
    const caught = (error) => this.notice(undefined, error ?? new Error("rejected"));
    process.on("unhandledRejection", caught).on("uncaughtException", caught);
    run.reached = new Set();
    run.usual = this.usual;
    if (this.usual.took < Infinity) this.config = withPatience(this.config, this.usual.took * (this.ids.length > 1 ? 10 : PATIENCE.times));
    turnOn(this.ids);
    return super.onBeforeCollect?.(paths);
  }

  /** Each worker takes others of the changes to try with its file, or none to load it as it is. */
  claim() {
    for (const [index, [ids, file, spare, took, rounds]] of plan.pairs.entries()) {
      const open = ids.filter(isOpen);
      if (file !== this.file || (ids.length > 0 && open.length === 0)) continue;
      try {
        fs.closeSync(fs.openSync(`${plan.claims}/${index}-${encodeURIComponent(this.config.name ?? "")}`, "wx"));
        // It loads the code too, which the time is not known of.
        [this.spare, this.usual] = [spare, { took: rounds === null ? Infinity : took + LOADING, rounds: rounds ?? 0, most: took * 10 + 15_000 }];
        return open;
      } catch {}
    }
    return undefined;
  }

  notice(test, error) {
    if (this.isOver) return;
    this.isNoticed = true;
    this.isOver = !plan.every;
    const [id, ...others] = this.ids;
    // Any of them can be why, or none.
    if (id === undefined || others.length > 0) return;
    note(isLate() ? "late" : "noticed", this.file, id, failureOf(test, error));
    fs.writeSync(noticed, Buffer.from([1]), 0, 1, id);
  }

  onCollected(files) {
    for (const { result } of files) if (result?.state === "fail") this.notice(undefined, result.errors?.[0]);
    return super.onCollected?.(files);
  }

  async onBeforeRunTask(test) {
    await super.onBeforeRunTask(test);
    if (this.isOver || this.spare.includes(test.id)) test.mode = "skip";
  }

  async onAfterRunTask(test) {
    await super.onAfterRunTask(test);
    if (test.result?.state === "fail") this.notice(test, test.result.errors?.[0]);
  }

  async onAfterRunSuite(suite) {
    await super.onAfterRunSuite(suite);
    // One is failed too when only a test in it is.
    if (suite.result?.errors?.length > 0) this.notice(suite, suite.result.errors[0]);
    if (!("filepath" in suite)) return;
    await settled();
    const apartNow = reachedApart();
    for (const place of apartNow) run.reached.add(place);
    if (apartNow.length > 0 || hasChildren()) endLeftovers({ all: true });
    if (this.ids.length === 0 && !this.isNoticed) note("unchanged", this.file);
    for (const id of this.ids) if (!this.isNoticed) note("passed", this.file, id, run.reached.has(plan.places[id]));
    note("loaded", this.file, this.label);
    this.isOver = true;
  }
}

/** What all that runs in a worker shares, and what a test most often leaves behind there. */
class Surroundings {
  objects = [
    ...[globalThis, process, console, Math, JSON, Reflect],
    ...[Object, Function, Array, Date, Promise, String, Number, RegExp, Map, Set, Error].flatMap((one) => [one, one.prototype]),
  ];
  known = this.objects.map((object) => Object.getOwnPropertyDescriptors(object));
  env = { ...process.env };
  directory = process.cwd();
  events = ["unhandledRejection", "uncaughtException", "exit", "beforeExit", "warning", "SIGINT", "SIGTERM", "SIGHUP"];
  listeners = this.events.map((name) => process.listeners(name));

  /** Put it back as it was, as far as that goes. */
  restore() {
    for (const [at, object] of this.objects.entries()) this.restoreObject(object, this.known[at]);
    for (const name of Object.keys(process.env)) if (!(name in this.env)) delete process.env[name];
    for (const [name, value] of Object.entries(this.env)) if (process.env[name] !== value) process.env[name] = value;
    if (process.cwd() !== this.directory) process.chdir(this.directory);
    for (const [at, name] of this.events.entries()) {
      for (const listener of process.listeners(name)) if (!this.listeners[at].includes(listener)) process.off(name, listener);
    }
    const { document } = globalThis;
    if (document?.head && document.body) [document.head.innerHTML, document.body.innerHTML] = ["", ""];
  }

  restoreObject(object, known) {
    // Those of Vitest, of maomao, and of Node itself are to stay.
    const isOwn = (key) => typeof key === "string" && (/^__(vitest|vite|maomao)/.test(key) || (object === process && key.startsWith("_")));
    const isSame = (one, other) => one && ["value", "get", "set"].every((part) => Object.is(one[part], other[part]));
    for (const key of Reflect.ownKeys(object)) {
      if (!Object.hasOwn(known, key) && !isOwn(key)) Reflect.deleteProperty(object, key);
    }
    for (const key of Reflect.ownKeys(known)) {
      if (!isOwn(key) && !isSame(Object.getOwnPropertyDescriptor(object, key), known[key])) Reflect.defineProperty(object, key, known[key]);
    }
  }
}

/** Loads a test file once more in a worker that loaded it before, with one change on or with none, and
 *  tells what came of it. */
class OnceMoreRunner extends Runner {
  /** The changes that are on, the tests to leave out, and how many of the others to run. */
  ids = [];
  spare = [];
  most = Infinity;
  usual;
  /** The first failure, whether no test caught it, and how many tests had started until then. */
  failure;
  isUncaught = false;
  ran = 0;
  /** How long each test took, in milliseconds, and how often its loops went on. */
  tests = new Map();

  onBeforeCollect(paths) {
    run.reached = new Set();
    run.usual = this.usual;
    turnOn(this.ids);
    return super.onBeforeCollect?.(paths);
  }

  notice(test, error, isUncaught = false) {
    if (this.failure) return;
    [this.failure, this.isUncaught] = [failureOf(test, error), isUncaught];
  }

  onCollected(files) {
    for (const { result } of files) if (result?.state === "fail") this.notice(undefined, result.errors?.[0]);
    return super.onCollected?.(files);
  }

  async onBeforeRunTask(test) {
    await super.onBeforeRunTask(test);
    if (test.mode !== "run" && test.mode !== "queued") return;
    if (this.failure || this.spare.includes(test.id) || this.ran >= this.most) test.mode = "skip";
    else this.ran++;
    this.tests.set(test.id, { took: -performance.now(), rounds: -run.rounds });
  }

  async onAfterRunTask(test) {
    const own = this.tests.get(test.id);
    if (own) this.tests.set(test.id, { took: own.took + performance.now(), rounds: own.rounds + run.rounds });
    await super.onAfterRunTask(test);
    if (test.result?.state === "fail") this.notice(test, test.result.errors?.[0]);
  }

  async onAfterRunSuite(suite) {
    await super.onAfterRunSuite(suite);
    if (suite.result?.errors?.length > 0) this.notice(suite, suite.result.errors[0]);
  }
}

/** After how many changes that a test file noticed to make sure that it still passes without one. */
const UNSETTLED = 8;
/** How long to wait for other workers, in milliseconds, and how often to look. */
const OTHERS = { most: 30_000, look: 20 };
/** From how many milliseconds on a test is left to when several changes are on at once, as long as there
 *  are so many times more others. */
const SLOW = { ms: 100, others: 5 };

/** How many processes like this one fit in a third of the memory. Beyond what there is, each takes many times
 *  as long. */
function roomForMore() {
  const limit = process.constrainedMemory?.() || Infinity;
  return Math.max(1, Math.floor(Math.min(os.totalmem(), limit) / 3 / (process.resourceUsage().maxRSS * 1024)));
}

/** What is usual for a file that took so long with these tests, also without the slow ones. */
function usualWith(tests, took, rounds) {
  const slow = [...tests].filter(([, test]) => test.took > SLOW.ms);
  const isLeft = slow.length * (SLOW.others + 1) <= tests.size;
  const sum = (part) => (isLeft ? slow : []).reduce((all, [, test]) => all + test[part], 0);
  return { took: took - sum("took"), rounds: rounds - sum("rounds"), slow: isLeft ? slow.map(([id]) => id) : [], whole: { took, rounds } };
}

/** Loads test files with one change after another on from the start, all in the same worker, which gets new
 *  modules each time. What fails counts once the file passes again without a change there. */
class ReloadingRunner extends Runner {
  surroundings;
  startTests;
  /** What the files noticed since they passed without a change, by the file. */
  unsettled = new Map();
  /** Whether a file fails here without a change, after others ran. */
  isSpoilt = false;

  async onBeforeCollect(paths) {
    ({ startTests: this.startTests } = await import("BROWSER"));
    this.surroundings = new Surroundings();
    const only = fs.existsSync(`${plan.claims}/one-project`) ? undefined : paths[0];
    for (let next; !this.isSpoilt && (next = this.claim(only)); ) await (next === "wait" ? pause(OTHERS.look) : this.try(next));
    for (const file of this.unsettled.keys()) await this.settle(file);
    throw new Error("maomao: nothing to try");
  }

  nameOf = (kind, file) => `${plan.claims}/${kind}-${plan.pairs.findIndex((pair) => pair[1] === file)}-${encodeURIComponent(this.config.name ?? "")}`;
  /** Whether the file fails as it is, beside itself in other workers. */
  isFailing = (file) => fs.existsSync(this.nameOf("fails", file));

  /** The next load that no worker took, or "wait" while all that is left needs to know how its file does. */
  claim(only) {
    const files = new Map();
    let isWaiting = false;
    for (const [index, [ids, file, spare]] of plan.pairs.entries()) {
      if (this.taken.has(index) || (only && file !== only)) continue;
      const isFirst = !files.has(file);
      if (isFirst) files.set(file, { isFailing: this.isFailing(file), usual: this.usualOf(file) });
      const { isFailing, usual } = files.get(file);
      if (isFailing || !ids.every(isOpen)) continue;
      // The first one of each file is without a change.
      if (!usual && index !== plan.pairs.findIndex((pair) => pair[1] === file)) {
        isWaiting = true;
        continue;
      }
      this.taken.add(index);
      try {
        fs.closeSync(fs.openSync(`${plan.claims}/${index}-${encodeURIComponent(this.config.name ?? "")}`, "wx"));
      } catch {
        continue;
      }
      // What does not run without the change does not with it.
      if (ids.length > 0 && !usual.reached.has(plan.places[ids[0]])) note("unreached", file, ids[0]);
      else return { id: ids[0], file, spare, usual };
    }
    if (isWaiting && (this.waitedSince ??= performance.now()) + OTHERS.most > performance.now()) return "wait";
    return undefined;
  }

  /** Those of the pairs that this or another worker took. */
  taken = new Set();
  waitedSince;

  /** What is usual for the file, if a run without a change told. */
  usualOf(file) {
    const name = this.nameOf("usual", file);
    if (!this.usuals.has(file) && fs.existsSync(name)) {
      const usual = JSON.parse(fs.readFileSync(name, "utf8"));
      this.usuals.set(file, { ...usual, reached: new Set(usual.reached) });
    }
    return this.usuals.get(file);
  }
  usuals = new Map();

  async try({ id, file, spare: notReaching, usual }) {
    this.waitedSince = undefined;
    const label = id === undefined ? `-${process.pid}-${process.env.VITEST_WORKER_ID}` : String(id);
    note("try", file, label);
    const started = performance.now();
    const spare = [...notReaching, ...(usual?.slow ?? [])];
    const { failure, isUncaught, ran, reached, rounds, isEndless, tests } = await this.load(file, {
      ids: id === undefined ? [] : [id],
      spare,
      usual: usual && { ...usual, most: usual.took * 10 + 15_000 },
      patience: id === undefined ? 60_000 : usual.took * PATIENCE.times,
    });
    note("loaded", file, label);
    if (id === undefined) return this.learn(file, failure, usual ?? { ...usualWith(tests, performance.now() - started, rounds), reached: [...reached], fits: roomForMore() });
    if (isEndless) note("late", file, id);
    else if (!failure) note("passed", file, id, reached.has(plan.places[id]));
    // What ran before can still go on, so this does not tell.
    if (!failure || (isUncaught && !isEndless)) return;
    fs.writeSync(noticed, Buffer.from([1]), 0, 1, id);
    if (isEndless) return;
    const unsettled = this.unsettled.get(file) ?? [];
    this.unsettled.set(file, unsettled);
    unsettled.push({ id, failure, ran, spare });
    if (unsettled.length >= UNSETTLED) await this.settle(file);
  }

  /** Tell the others how the file does as it is. */
  learn(file, failure, usual) {
    const name = this.nameOf(failure ? "fails" : "usual", file);
    fs.writeFileSync(`${name}+${process.pid}-${process.env.VITEST_WORKER_ID}`, JSON.stringify({ ...usual, reached: [...usual.reached] }));
    fs.renameSync(`${name}+${process.pid}-${process.env.VITEST_WORKER_ID}`, name);
    fs.appendFileSync(this.nameOf("done", file), ".");
    if (!failure) note("unchanged", file, usual.whole.took, usual.whole.rounds, usual.fits);
  }

  /** Make sure that the file passes without the changes that it noticed, also beside itself. */
  async settle(file) {
    const found = this.unsettled.get(file);
    this.unsettled.set(file, []);
    if (found.length === 0) return;
    const most = Math.max(...found.map(({ ran }) => ran));
    const spare = found[0].spare.filter((id) => found.every((one) => one.spare.includes(id)));
    const label = `-${process.pid}-${process.env.VITEST_WORKER_ID}`;
    note("try", file, label);
    const { failure } = await this.load(file, { ids: [], spare, most, patience: 60_000 });
    note("loaded", file, label);
    const wanted = plan.pairs.filter(([ids, name]) => ids.length === 0 && name === file).length;
    const done = this.nameOf("done", file);
    const count = () => (fs.existsSync(done) ? fs.statSync(done).size : 0);
    for (const since = performance.now(); count() < wanted && performance.now() - since < OTHERS.most; ) await pause(OTHERS.look);
    const isSure = !failure && !this.isFailing(file) && count() >= wanted;
    if (failure) this.isSpoilt = true;
    for (const { id, failure } of found) {
      if (isSure) note("noticed", file, id, failure);
      else fs.writeSync(noticed, Buffer.from([0]), 0, 1, id);
    }
  }

  async load(file, { ids, spare, usual, patience, most = Infinity }) {
    const { vi } = vitest;
    const state = globalThis.__vitest_worker__;
    vi.useRealTimers();
    vi.resetConfig();
    vi.restoreAllMocks();
    vi.unstubAllEnvs();
    vi.unstubAllGlobals();
    this.moduleRunner.mocker?.reset?.();
    this.surroundings.restore();
    vi.resetModules();
    // That leaves the mocks.
    state.evaluatedModules?.idToModuleMap?.forEach((node, name) => {
      if (name.startsWith("mock:")) Object.assign(node, { promise: undefined, exports: undefined, evaluated: false });
    });
    const runner = Object.assign(new OnceMoreRunner(this.config), { ids, spare, usual, most, _otel: this._otel, config: withPatience(this.config, patience) });
    Object.defineProperty(runner, "moduleRunner", { value: this.moduleRunner });
    runner.onTestAnnotate ??= (_, annotation) => annotation;
    const caught = (error) => runner.notice(undefined, error ?? new Error("rejected"), true);
    process.on("unhandledRejection", caught).on("uncaughtException", caught);
    try {
      await this.startTests([file], runner);
      await settled();
    } catch (error) {
      runner.notice(undefined, error, true);
    } finally {
      process.off("unhandledRejection", caught).off("uncaughtException", caught);
    }
    const apartNow = reachedApart();
    for (const place of apartNow) run.reached.add(place);
    if (apartNow.length > 0 || hasChildren()) endLeftovers({ all: true });
    const { failure, isUncaught, ran, tests } = runner;
    const found = { failure, isUncaught, ran, tests, reached: run.reached, rounds: run.rounds, isEndless: isLate() };
    run.reached = undefined;
    turnOn([]);
    return found;
  }
}

/** Where the workers that share the tests of a file tell each other what they do, by files of a directory. */
class Board {
  known = new Map();

  /** `own` is what all of its names start with. */
  constructor(own) {
    this.own = own;
  }

  has(name) {
    return fs.existsSync(`${plan.claims}/${this.own}${name}`);
  }

  names() {
    const names = fs.readdirSync(plan.claims).filter((name) => name.startsWith(this.own) && !name.includes("+"));
    return new Set(names.map((name) => name.slice(this.own.length)));
  }

  /** Whether this worker is the first to take something. */
  take(name) {
    try {
      fs.closeSync(fs.openSync(`${plan.claims}/${this.own}${name}`, "wx"));
      return true;
    } catch {
      return false;
    }
  }

  /** Others find the value whole, or not at all. */
  put(name, value = 0) {
    const file = `${plan.claims}/${this.own}${name}`;
    fs.writeFileSync(`${file}+${process.pid}`, JSON.stringify(value));
    fs.renameSync(`${file}+${process.pid}`, file);
  }

  /** The value as it is now, or undefined. */
  look(name) {
    return this.has(name) ? JSON.parse(fs.readFileSync(`${plan.claims}/${this.own}${name}`, "utf8")) : undefined;
  }

  /** The same for one that stays as it is. */
  get(name) {
    const value = this.known.get(name) ?? this.look(name);
    if (value !== undefined) this.known.set(name, value);
    return value;
  }
}

/** How long a worker waits for others, in milliseconds. */
const IDLE = 30_000;
/** A test that takes less than this shares its worker with others. */
const QUICK = 500;
/** Running a test that takes less than this once more costs less than waiting for another worker to. */
const SHORT = 1000;

/** Shares the tests of a file with other workers, for tests that mostly wait for something. Each worker
 *  loads the file with one change on, or with none, and runs one of the tests, or several quick ones.
 *  What a test notices only counts when it also passes without a change as the only test of its worker,
 *  which starts it while another one runs it: then it neither needs the other tests nor gets in its own
 *  way. */
class SpreadRunner extends Runner {
  file = "";
  board;
  /** What this worker does. */
  role = "";
  /** Whether another worker took something since this one looked at the board. */
  isLate = false;
  /** The change, or 0 for none. */
  id = 0;
  /** The part of the tests to begin with, for a worker that runs what no other one did yet. */
  from;
  /** The number of the test to run, or "load" for none. */
  first;
  /** Whether it is the only one, and whether another worker waits for this one to run it. */
  isAlone = false;
  isLead = false;
  isOver = false;
  /** Whether the test that runs was given up, and whether something else noticed the change meanwhile. */
  isCut = false;
  isDropped = false;
  /** The number of each test, and of the one that runs. */
  numbers = new Map();
  running;
  started = 0;
  /** The most memory that the processes of the test took, in MiB. */
  memory = 0;
  /** How many tests ran in this worker. */
  ran = 0;
  /** The places reached outside of the tests. */
  loaded = new Set();

  async onBeforeCollect(paths) {
    this.file = paths[0];
    this.board = new Board(`${plan.spread.files.indexOf(this.file)}-`);
    if (!(await this.choose())) {
      note("over", this.file);
      throw new Error("maomao: nothing to try");
    }
    // Tests that name their temporary files themselves do not meet there.
    process.env.TMPDIR = fs.mkdtempSync(path.join(os.tmpdir(), "k"));
    const caught = (error) => this.fail(undefined, error ?? new Error("rejected"));
    process.on("unhandledRejection", caught).on("uncaughtException", caught);
    run.reached = this.loaded;
    turnOn(this.id > 0 ? [this.id] : []);
    if (this.first === "load") await this.meet();
    note("try", this.file, this.id, "load");
    this.begin("load");
    return super.onBeforeCollect?.(paths);
  }

  /** Take what is needed most, and wait while others can still leave something. */
  async choose() {
    for (let [since, count] = [performance.now(), 0]; performance.now() - since < IDLE; await pause(50)) {
      const names = this.board.names();
      if (names.has("failing")) return false;
      this.isLate = false;
      const found = this.nextRole(names);
      if (found) {
        Object.assign(this, found);
        return true;
      }
      // What a worker took is what it does until it says that it ended.
      const isGoingOn = (name) => /^(before|run|redo|again|lead)-/.test(name) && !names.has(`ended-${name}`);
      if (!this.isLate && ![...names].some(isGoingOn)) return false;
      if (names.size !== count) [since, count] = [performance.now(), names.size];
    }
    return false;
  }

  nextRole(names) {
    const take = (role, more) => {
      if (names.has(role)) return undefined;
      if (this.board.take(role)) return { role, ...more };
      this.isLate = true;
      return undefined;
    };
    for (let turn = 0; turn < plan.spread.before; turn++) {
      const found = take(`before-${turn}`, { from: turn / plan.spread.before });
      if (found) return found;
    }
    const after = (start) => [...names].filter((name) => name.startsWith(start)).map((name) => name.slice(start.length));
    const noticing = after("noticing-");
    // Those that run now, each with the change that is on there and a name of its own.
    const running = after("at-").filter((name) => !names.has(`off-${name}`)).map((name) => name.split("-"));
    const leftOf = (test) => {
      const tookOf = this.board.get(`took-${test}`)?.took ?? 0;
      return Math.max(0, ...running.filter(([number]) => number === test).map((name) => tookOf - (Date.now() - (this.board.get(`at-${name.join("-")}`) ?? 0))));
    };
    const again = (test) => take(`again-${test}`, { first: test, isAlone: true });
    /** Run it beside a worker that waits for that. */
    const lead = (test) => names.has(`again-${test}`) && !names.has(`met-${test}`) && leftOf(test) === 0 && take(`lead-${test}`, { first: test, isAlone: true, isLead: true });
    const isShort = (test) => (this.board.get(`took-${test}`)?.took ?? 0) < SHORT;
    for (const test of noticing) {
      const found = isShort(test) ? lead(test) || again(test) : leftOf(test) > SHORT && again(test);
      if (found) return found;
    }
    const jobs = this.jobs(names, noticing, new Set(running.map(([, id]) => Number(id))));
    for (const { id, number, isRedo } of jobs) {
      const found = take(`${isRedo ? "redo" : "run"}-${id}-${number}`, { id, first: String(number), isAlone: isRedo });
      if (found) return found;
    }
    // Nothing else is to run them any more.
    for (const test of noticing) {
      const found = lead(test) || again(test);
      if (found) return found;
    }
    return undefined;
  }

  /** The tests to run with a change, beginning with what most likely settles something soon: a test that
   *  noticed another change, or a quick one. */
  jobs(names, noticing, busy) {
    const tests = this.board.get("tests") ?? 0;
    const found = [];
    for (const id of plan.spread.changes) {
      if (!this.isWanted(id, names)) continue;
      const isEarly = !this.isDue(id);
      for (let number = 0; number < tests; number++) {
        const isRedo = names.has(`doubt-${id}-${number}`);
        if (names.has(`${isRedo ? "redo" : "run"}-${id}-${number}`) || !this.isReached(id, number)) continue;
        const took = this.board.get(`took-${number}`)?.took ?? Infinity;
        found.push({ id, number, isRedo, rank: [isEarly, !noticing.includes(String(number)), busy.has(id), took] });
      }
    }
    const compare = (one, other) => {
      const at = one.rank.findIndex((value, index) => value !== other.rank[index]);
      return at < 0 ? 0 : Number(one.rank[at] > other.rank[at]) * 2 - 1;
    };
    return found.sort(compare);
  }

  /** A part of a line is to be tried once something notices the line. */
  isDue(id) {
    const line = plan.spread.lines[id];
    return line === 0 || stateOf(line) !== 0;
  }

  isWanted(id, names) {
    return isOpen(id) && (this.isDue(id) || !this.survives(plan.spread.lines[id], names));
  }

  /** Whether the test is known to reach the change without it. */
  isReached(id, number) {
    const reached = this.board.get(`took-${number}`)?.reached ?? this.board.look(`so-far-${number}`);
    return reached?.includes(plan.places[id]) ?? false;
  }

  survives(id, names) {
    const tests = this.board.get("tests") ?? 0;
    const passes = (number) => names.has(`took-${number}`) && (!this.isReached(id, number) || names.has(`passed-${id}-${number}`));
    return tests > 0 && Array.from({ length: tests }, (_, number) => number).every(passes);
  }

  /** Wait until another worker runs the same. */
  async meet() {
    if (this.isLead) {
      for (const since = performance.now(); performance.now() - since < IDLE && !this.board.has(`waits-${this.first}`); ) await pause(2);
      return;
    }
    this.board.put(`waits-${this.first}`);
    for (const since = performance.now(); performance.now() - since < IDLE; await pause(2)) {
      const names = this.board.names();
      const isRunning = (name) => name.startsWith(`at-${this.first}-`) && !names.has(name.replace("at-", "off-"));
      if (names.has("failing") || ![...names].some(isRunning)) continue;
      this.board.put(`met-${this.first}`);
      return;
    }
  }

  /** Tell the others what runs now. The function it returns tells that it ended. */
  begin(test) {
    const name = `${test}-${this.id}-${process.pid}`;
    this.board.put(`at-${name}`, Date.now());
    this.finish = () => this.board.put(`off-${name}`);
  }

  /** How long a test may take with a change, once it is known how long it does without. */
  limitOf(number) {
    return this.board.get(`took-${number}`)?.took * PATIENCE.times + PATIENCE.more;
  }

  onCollected(files) {
    let count = 0;
    const inOrder = (task) => {
      task.concurrent = false;
      if (task.type === "test" && (task.mode === "run" || task.mode === "queued")) this.numbers.set(task, count++);
      task.tasks?.forEach(inOrder);
    };
    files.forEach(inOrder);
    this.finish();
    note("loaded", this.file, this.id, "load");
    const failed = files.find(({ result }) => result?.state === "fail");
    if (failed) {
      this.fail(undefined, failed.result.errors?.[0]);
      this.end();
    }
    if (this.from !== undefined) {
      this.board.put("tests", count);
      note("tests", this.file, 0, count);
      // Each worker begins with others.
      const rank = (task) => (task.tasks ? Math.min(Infinity, ...task.tasks.map(rank)) : ((this.numbers.get(task) ?? 0) - Math.floor(this.from * count) + count) % count);
      const sort = ({ tasks }) => tasks?.sort((one, other) => rank(one) - rank(other)).forEach(sort);
      files.forEach(sort);
    }
    return super.onCollected?.(files);
  }

  async onBeforeRunTask(test) {
    await super.onBeforeRunTask(test);
    if ((test.mode === "run" || test.mode === "queued") && !this.takes(this.numbers.get(test))) test.mode = "skip";
  }

  takes(number) {
    if (this.isOver || this.board.has("failing")) return false;
    if (String(number) === this.first) return true;
    if (this.from !== undefined) return this.board.take(`first-${number}`);
    const isQuick = (number) => this.board.get(`took-${number}`)?.took < QUICK;
    if (this.isAlone || !isQuick(this.first) || !isQuick(number)) return false;
    const name = `run-${this.id}-${number}`;
    if (!isOpen(this.id) || !this.isReached(this.id, number) || !this.board.take(name)) return false;
    this.board.put(`ended-${name}`);
    return true;
  }

  async onBeforeTryTask(test, options) {
    await super.onBeforeTryTask(test, options);
    const number = this.numbers.get(test);
    if (this.isAlone && this.id === 0) await this.meet();
    if (this.id > 0) note("try", this.file, this.id, number);
    for (const place of reachedApart()) this.loaded.add(place);
    [this.running, run.reached, this.started, this.memory] = [number, new Set(), performance.now(), 0];
    const before = this.board.get(`took-${number}`);
    run.usual = before && { took: before.took, rounds: before.rounds, most: this.limitOf(number) };
    [run.rounds, run.next, run.since] = [0, ROUNDS.look, this.started];
    this.begin(number);
  }

  async runTask(test) {
    const body = Runner.getTestFn(test);
    let look;
    const late = new Promise((_, reject) => {
      look = () => {
        const limit = this.limitOf(this.running);
        this.isDropped = !this.isWanted(this.id, this.board.names());
        const room = roomFor(this.board.get(`took-${this.running}`)?.memory);
        const isTooLarge = this.memory > room;
        this.isCut = this.isDropped || isTooLarge || performance.now() - this.started > limit;
        if (this.isCut) reject(new Error(isTooLarge ? `Test took more than ${Math.round(room)} MiB.` : `Test timed out in ${Math.round(limit)}ms.`));
      };
    });
    // With a change, only what takes longer than without one can be a process that goes on for good.
    const isLong = () => this.from !== undefined || performance.now() - this.started > this.board.get(`took-${this.running}`)?.took;
    let isMeasuring = false;
    const measure = async () => {
      if (isMeasuring || !isLong()) return;
      isMeasuring = true;
      const [number, memory] = [this.running, await memoryOfProcesses()];
      if (number === this.running) this.memory = Math.max(this.memory, memory);
      isMeasuring = false;
    };
    const measuring = this.id > 0 || this.from !== undefined ? setInterval(measure, LOOK) : undefined;
    // Others can begin with what the test is known to reach.
    let count = 0;
    const tellReached = () => {
      for (const place of reachedApart()) run.reached.add(place);
      if (run.reached.size > count) this.board.put(`so-far-${this.running}`, [...run.reached, ...this.loaded]);
      count = run.reached.size;
    };
    const timer = this.id > 0 ? setInterval(look, 100) : this.from !== undefined ? setInterval(tellReached, 100) : undefined;
    try {
      return await Promise.race([body(), late]);
    } finally {
      clearInterval(timer);
      clearInterval(measuring);
    }
  }

  async onAfterRunTask(test) {
    await super.onAfterRunTask(test);
    if (this.running === undefined) return;
    await settled();
    this.finish();
    const [number, took, reached] = [this.running, performance.now() - this.started, new Set([...run.reached, ...this.loaded, ...reachedApart()])];
    const isFailed = test.result?.state === "fail";
    if (isFailed && this.isCut) endLeftovers({ all: true });
    if (this.isDropped) this.isOver = true;
    else if (isFailed) this.fail(test, test.result.errors?.[0]);
    [this.running, run.reached] = [undefined, this.loaded];
    this.ran++;
    if (this.id > 0) note("tried", this.file, this.id, number);
    if (isFailed || this.isOver) return;
    if (this.id > 0) {
      this.board.put(`passed-${this.id}-${number}`);
      note("with", this.file, this.id, number, reached.has(plan.places[this.id]));
    } else if (this.from !== undefined) {
      this.board.put(`took-${number}`, { took, rounds: run.rounds, reached: [...reached], memory: this.memory });
      note("before", this.file, 0, number, Math.round(took), [...reached], test.id);
    } else if (!this.isLead && this.board.has(`met-${number}`) && took * 2 < this.limitOf(number)) {
      // One that takes long as others run could have run out of time with a change for that alone.
      note("again", this.file, 0, String(number));
    }
  }

  fail(test, error) {
    if (this.isOver) return;
    this.isOver = true;
    if (this.id === 0) {
      this.board.put("failing");
      return note("failing", this.file);
    }
    const number = this.running ?? "load";
    // What ran before it here can be why, which is not what runs before it otherwise.
    if (number !== "load" && this.ran > 0) return this.board.put(`doubt-${this.id}-${number}`);
    if (isLate()) return note("late", this.file, this.id);
    note("fails", this.file, this.id, String(number), failureOf(test, error));
    fs.writeSync(noticed, Buffer.from([1]), 0, 1, this.id);
    this.board.take(`noticing-${number}`);
  }

  async onAfterRunSuite(suite) {
    await super.onAfterRunSuite(suite);
    // One is failed too when only a test in it is.
    if (suite.result?.errors?.length > 0) this.fail(suite, suite.result.errors[0]);
    if (!("filepath" in suite)) return;
    await settled();
    for (const place of reachedApart()) this.loaded.add(place);
    if (!this.isOver) {
      if (this.first === "load" && !this.isLead && this.board.has("met-load")) note("again", this.file, 0, "load");
      if (this.first === undefined || this.id > 0) note("whole", this.file, this.id, [...this.loaded]);
    }
    this.end();
  }

  end() {
    this.isOver = true;
    if (this.id > 0) endLeftovers({ all: true });
    this.board.put(`ended-${this.role}`);
  }
}

/** The files that this worker runs are known before the runner is there. */
const filesOf = () => globalThis.__vitest_worker__?.ctx?.files?.map((file) => file.filepath ?? file) ?? [];
const isSpread = plan.spread !== null && filesOf().some((file) => plan.spread.files.includes(file));

export default isSpread ? SpreadRunner : plan.reloads ? ReloadingRunner : plan.pairs.length > 0 ? LoadingRunner : SwitchingRunner;
