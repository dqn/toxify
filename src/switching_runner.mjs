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
  /** The places that the test has reached, or undefined while none runs. */
  reached: undefined,
  /** The places that something reached while no test ran, such as the loading of the module. */
  outside: new Set(),
  /** How often the change may be reached, which a loop without an end soon is. */
  left: 0,
  /** What the constants are with the change on, by the number of the change. */
  values: new Map(),
  /** Whether each change so far gives the same value wherever its code ran, for those that only give one.
   *  This is undefined unless a test runs without a change. */
  seen: undefined,
  reach(place) {
    if (this.reached === undefined) this.outside.add(place);
    else this.reached.add(place);
    const on = this.on.get(place);
    if (on === undefined) return 0;
    if (this.left-- < 0) throw new Error("maomao: reached too often");
    return on;
  },
});

/** How often the changes that are on were set, which tells the processes of one run of a test from others. */
let turn = 0;

/** Turn on these changes and no others, here and in the processes that start from now on. */
function turnOn(ids) {
  run.on = new Map(ids.map((id) => [plan.places[id], id]));
  run.left = MOST;
  process.env.MAOMAO_RUN = JSON.stringify([[...run.on], apart, ++turn]);
}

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
    for (const { filepath, result } of files) note(result?.state === "fail" ? "failing" : "start", filepath);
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
    this.test = { step: "before", queue: [], limit: undefined, started: 0, took: 0, memory: 0, isCut: false };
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
    if (run.left < 0) note("late", this.file, this.test.id);
    [run.reached, run.seen] = [undefined, undefined];
    turnOn([]);
    const { result } = test;
    if (result.pending || result.state === "skip") return;
    const isFailed = this.uncaught !== undefined || (result.state === "fail") !== Boolean(test.fails);
    this.next(test, isFailed, reached, seen);
    if (this.test.step === "over") result.pending = true;
  }

  /** Go on after a run of the test. */
  next(test, isFailed, reached, seen) {
    const own = this.test;
    if (own.step === "before") {
      own.took = performance.now() - own.started;
      own.limit = own.took * PATIENCE.times + PATIENCE.more;
      note("test", this.file, Math.round(own.took), [...reached], test.id);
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

/** Runs a test file with changes turned on from the start: one that the loading of the file can reach, or
 *  several at once that its tests pass with one by one. */
class LoadingRunner extends Runner {
  file = "";
  ids = [];
  /** The tests to leave out. */
  spare = [];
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
    turnOn(this.ids);
    return super.onBeforeCollect?.(paths);
  }

  /** Each worker takes others of the changes to try with its file, or none to load it as it is. */
  claim() {
    for (const [index, [ids, file, spare]] of plan.pairs.entries()) {
      const open = ids.filter(isOpen);
      if (file !== this.file || (ids.length > 0 && open.length === 0)) continue;
      try {
        fs.closeSync(fs.openSync(`${plan.claims}/${index}-${encodeURIComponent(this.config.name ?? "")}`, "wx"));
        this.spare = spare;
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
    note(run.left < 0 ? "late" : "noticed", this.file, id, failureOf(test, error));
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
      this.board.put(`took-${number}`, { took, reached: [...reached], memory: this.memory });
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
    if (run.left < 0) return note("late", this.file, this.id);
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

export default isSpread ? SpreadRunner : plan.pairs.length > 0 ? LoadingRunner : SwitchingRunner;
