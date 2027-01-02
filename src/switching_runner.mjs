/** Runs each test with one change after another turned on, in the worker that loaded it once. maomao
 *  puts the runner of Vitest and the file of the plan in place of the names in capitals. */
import { execFile, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { threadId } from "node:worker_threads";
import * as vitest from "VITEST";

const { performance, setImmediate, setTimeout, clearTimeout, setInterval, clearInterval, process } = globalThis;
const plan = JSON.parse(fs.readFileSync("PLAN", "utf8"));
const log = fs.openSync(plan.log, "a");
/** A byte for each change, which is 1 once a test noticed it, and 2 when it is not to be tried. */
const noticed = fs.openSync(plan.noticed, "r+");

/** Each line ends with what tells the worker, as several can run the same file. */
const worker = `${process.pid}-${threadId}`;
const note = (...entry) => fs.writeSync(log, `${JSON.stringify([...entry, worker])}\n`);
const byte = Buffer.alloc(1);
const stateOf = (id) => (fs.readSync(noticed, byte, 0, 1, id) === 1 ? byte[0] : 0);
const isOpen = (id) => stateOf(id) === 0 || (stateOf(id) === 1 && plan.every);

/** What a test has that takes away from other processes what the code with changes needs to tell what it reaches. */
const TAKES_PROCESS = /\bprocess\s*=(?!=)|\bdelete\s+\w+\.process\b/;

/** Have each Node that starts from now on keep that before anything else runs. */
function keepProcess() {
  const file = `${plan.claims}/process.cjs`;
  const option = `--require ${JSON.stringify(file)}`;
  const { NODE_OPTIONS: options = "" } = process.env;
  if (options.includes(option)) return;
  fs.writeFileSync(`${file}-${worker}`, "globalThis.__maomao_process = process;\n");
  fs.renameSync(`${file}-${worker}`, file);
  process.env.NODE_OPTIONS = `${options} ${option}`.trim();
}

class Runner extends (vitest.TestRunner ?? vitest.VitestTestRunner) {
  onBeforeCollect(paths) {
    if (fs.existsSync(paths[0]) && TAKES_PROCESS.test(fs.readFileSync(paths[0], "utf8"))) keepProcess();
    return super.onBeforeCollect?.(paths);
  }

  /** Vitest does not tell that a file is over of which no test is to run, and has no snapshots ready for it. */
  async onAfterRunFiles(files) {
    for (const file of files) if (isLeftOut(file)) await this.onAfterRunSuite(file);
    return super.onAfterRunFiles?.(files);
  }

  onAfterRunSuite(suite) {
    return isLeftOut(suite) ? undefined : super.onAfterRunSuite?.(suite);
  }
}

const isLeftOut = ({ mode }) => mode === "skip" || mode === "todo";

/** The places that are each for a file as a whole, with that file. The changes there are in what loads instead of it. */
const whole = new Map(plan.whole);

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
  /** When the changes were set, and how long this thread had computed then. */
  since: 0,
  used: 0,
  /** How long the tests take without a change, how often their loops go on, and how long they may take at
   *  most, as far as that is known. */
  usual: undefined,
  /** Whether a loop had to be ended. */
  isEndless: false,
  /** Whether it was ended as another worker makes sure that it does not end with the change, and whether this one does. */
  isLeft: false,
  makesSure: undefined,
  /** Whether this worker is the first to come to a loop that seems not to end with the change. */
  isFirst: () => true,
  /** Whether any change was on here, which can have left something behind. */
  hasTried: false,
  /** How much was read of the file where processes note the places that they reach. */
  read: { file: undefined, size: 0 },
  /** Called each time that a loop goes on. Nothing else can end one that waits for nothing. */
  go() {
    if (++this.rounds < this.next) return;
    const took = performance.now() - this.since;
    // A round can take long by itself.
    this.next = this.rounds + Math.min(Math.ceil((this.rounds / took) * ROUNDS.every), ROUNDS.look);
    if (this.on.size === 0 || this.usual === undefined) return;
    const { times, rounds } = this.on.size > 1 ? SHARED : { times: PATIENCE.times, rounds: ROUNDS.times };
    // The longer it takes, the fewer rounds more there have to be.
    const more = this.rounds - this.usual.rounds * rounds;
    const isLongFor = (ms) => ms > ROUNDS.ms && more > 0 && ms * more > ROUNDS.ms * ROUNDS.more;
    const late = took - this.usual.took * times;
    // What others compute meanwhile does not count.
    const own = late > ROUNDS.ms ? Math.min(late, computed() - this.used) : 0;
    if (!this.isEndless && !this.isLeft) {
      if (took < this.usual.most) {
        if (!isLongFor(own)) return;
        // It can also just take longer, so one worker makes sure.
        if (this.on.size === 1 && own < ROUNDS.sure && (this.makesSure ??= this.isFirst(...this.on.values()))) return;
      }
      this.isLeft = this.makesSure === false;
      this.isEndless = !this.isLeft;
      this.next = 0;
    }
    throw new Error("maomao: a loop does not end");
  },
  reach(place) {
    if (whole.has(place)) return this.load(place);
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
  /** Note that a file loads, which counts as outside of the tests, as it does so once. */
  load(place, { isReplaced = false } = {}) {
    this.outside.add(place);
    this.noted?.add(place);
    // Something else than Vitest loads the file, without the change.
    if (this.on.has(place) && !isReplaced) note("outside", place);
    return 0;
  },
  /** End what reaches the change so often that only a test that takes long as it is can. */
  endUnlessUsual() {
    const took = performance.now() - this.since;
    const most = this.usual === undefined ? 0 : this.usual.took * (this.on.size > 1 ? SHARED : PATIENCE).times + (this.on.size > 1 ? ROUNDS.ms : ROUNDS.sure);
    const isUsual = this.usual !== undefined && took < this.usual.most && (took < most || computed() - this.used < most);
    if (this.isEndless || !isUsual) {
      [this.isEndless, this.left] = [true, 0];
      throw new Error("maomao: reached too often");
    }
    this.left = ROUNDS.look;
  },
});

/** For how long this thread computed so far, in milliseconds, or the whole process before Node 23.9. */
function computed() {
  const { user, system } = (process.threadCpuUsage ?? process.cpuUsage).call(process);
  return (user + system) / 1000;
}

/** How often the changes that are on were set, which tells the processes of one run of a test from others. */
let turn = 0;

/** Turn on these changes and no others, here and in the processes that start from now on. */
function turnOn(ids) {
  run.on = new Map(ids.map((id) => [plan.places[id], id]));
  run.hasTried ||= ids.length > 0;
  run.unsettle();
  run.left = ids.length > 1 ? SHARED.reached : MOST;
  [run.rounds, run.next, run.since, run.used] = [0, 0, performance.now(), computed()];
  [run.isEndless, run.isLeft, run.makesSure] = [false, false, undefined];
  const most = ids.length > 0 && run.usual !== undefined ? run.usual.took * PATIENCE.times + PATIENCE.more : Infinity;
  process.env.MAOMAO_RUN = JSON.stringify([[...run.on], apart, ++turn, Number.isFinite(most) ? Date.now() + most : undefined, run.seen && turn]);
}

/** Whether what ran with the changes did not end by itself. */
const isLate = () => run.isEndless;

/** What a process notes that had to end a loop. Besides, one that looks for changes that give the same values notes
 *  a "+" when it starts and a "-" when it ends, both with the turn that it is for. */
const ENDLESS = "endless";

// A Node that a test starts again and again takes half as long when it finds what the one before compiled.
if (!process.env.NODE_DISABLE_COMPILE_CACHE) process.env.NODE_COMPILE_CACHE ||= `${plan.claims}/compiled`;

/** Where the processes that this worker starts note the places that they reach. */
const apart = `${plan.log}-${worker}`;
const sizeOfApart = () => fs.statSync(apart, { throwIfNoEntry: false })?.size ?? 0;
if (run.read.file !== apart) run.read = { file: apart, size: sizeOfApart() };

/** The places that they reached since the last call, and with `isSame`, whether a change gave the same values in
 *  each process that reached its place. */
function reachedApart() {
  // The file stays, as a process can have opened it and not written to it yet.
  if (sizeOfApart() === run.read.size) return Object.assign([], { isSame: () => false });
  const text = fs.readFileSync(apart, "latin1");
  const added = text.slice(run.read.size, text.lastIndexOf("\n") + 1);
  run.read.size += added.length;
  const notes = added.split("\n").filter(Boolean);
  if (notes.includes(ENDLESS)) run.isEndless = true;
  const places = notes.filter((one) => /^\d/.test(one)).map(Number);
  for (const place of places) if (whole.has(place)) note("outside", place);
  const ended = notes.filter((one) => one.startsWith("-")).map((one) => JSON.parse(one.slice(1))).filter(([of]) => of === turn);
  const areOver = ended.length > 0 && ended.length === notes.filter((one) => one === `+${turn}`).length;
  const reaching = (place) => ended.filter(([, reached]) => reached.includes(place));
  const isSame = (id, place) => areOver && reaching(place).length > 0 && reaching(place).every(([, , same]) => same.includes(id));
  return Object.assign(places, { isSame });
}

/** The modules of Node that reach nothing outside of a process, those that this one loads, and what in the code of
 *  others can reach something there. */
const INNER = /^(node:)?(assert|buffer|events|path|punycode|querystring|string_decoder|url|util)(\/|$)/;
const OWN = ["child_process", "fs", "os", "worker_threads"];
const OUTER = new RegExp(`\\b(fetch|WebSocket|EventSource|XMLHttpRequest)\\b|["'\`](node:)?(${OWN.join("|")})["'\`/]`);
/** What is known of the modules, each of which gets new details when it loads again. */
const inner = new WeakMap();

/** Whether nothing that the tests loaded so far can reach what other workers do, such as files or ports. */
function staysInside() {
  const modules = globalThis.__vitest_worker__?.evaluatedModules?.idToModuleMap;
  const isInner = ({ id, meta }) => {
    if (OWN.includes(id) || id.endsWith("/maomao-runner.mjs")) return true;
    if (meta?.externalize) return meta.type === "builtin" ? INNER.test(meta.externalize) : meta.externalize.endsWith("/vitest/dist/index.js");
    if (typeof meta?.code !== "string") return false;
    // The code for the changes has one itself.
    const [code, ...more] = meta.code.split(/getBuiltinModule\("node:fs"\)/);
    const others = [code, ...more].join("");
    return more.length <= Number(code.includes("function __maomao_start(")) && !others.includes("getBuiltinModule") && !OUTER.test(others);
  };
  return modules !== undefined && [...modules.values()].every((module) => {
    if (!module.meta) return isInner(module);
    if (!inner.has(module.meta)) inner.set(module.meta, isInner(module));
    return inner.get(module.meta);
  });
}

const hasOthers = Symbol("maomao");

/** Have another file load in place of one that the change that is on is for as a whole. */
function loadOthers({ moduleRunner, config }) {
  const evaluator = moduleRunner?.evaluator;
  if (whole.size === 0 || !evaluator || evaluator[hasOthers]) return;
  const { runInlinedModule } = evaluator;
  evaluator[hasOthers] = true;
  evaluator.runInlinedModule = function (context, code, module, ...more) {
    const place = [...run.on.keys()].find((place) => whole.get(place) === module.file && !module.id.includes("?"));
    const other = `${plan.others}/${run.on.get(place)}-${encodeURIComponent(config.name ?? "")}`;
    if (place === undefined || !fs.existsSync(other)) return runInlinedModule.call(this, context, code, module, ...more);
    run.load(place, { isReplaced: true });
    return runInlinedModule.call(this, context, fs.readFileSync(other, "utf8"), module, ...more);
  };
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
  const mark = since === undefined ? undefined : `${JSON.stringify(apart)},${since},`;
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
/** How often in a row what a test waits for has to be ended for that to be the change's doing. On some systems, one in
 *  a hundred processes that Node starts hangs by itself. */
const MOST_HELD = 4;
/** How much more memory its processes may take than without a change once it takes longer, in MiB, and how
 *  much when a test ended too soon to tell. */
const ROOM = { times: 2, more: 128, unknown: 512 };
const roomFor = (usual) => (usual > 0 ? usual * ROOM.times + ROOM.more : ROOM.unknown);
/** How often to look at the memory, in milliseconds. */
const LOOK = 200;
/** How often to look whether anything is left that a test can wait for, in milliseconds, for how long there has to be
 *  nothing before that counts, which is more when it is to make sure, and the share of the time that may be spent on
 *  computing meanwhile. What Node has other threads do does not always show otherwise. */
const QUIET = { look: 50, first: 250, again: 1000, computing: 0.1 };

/** Whether anything is there that can go on by itself, such as a timer or a connection, apart from what connects
 *  this worker to Vitest, and the output of this process. The timers of Vitest for the limits do not count for Node. */
function hasActive() {
  const counts = { PipeWrap: 0, MessagePort: 0 };
  for (const name of process.getActiveResourcesInfo?.() ?? ["unknown"]) {
    if (!(name in counts)) return true;
    counts[name]++;
  }
  const standard = (process._getActiveHandles?.() ?? []).filter(({ fd }) => fd === 0 || fd === 1 || fd === 2).length;
  return counts.PipeWrap > standard + Number(Boolean(process.channel)) || counts.MessagePort > Number(threadId > 0);
}

/** Calls back once nothing was left to wait for that long. The function it returns stops looking. */
function whenQuiet(ms, callback) {
  let [since, used] = [performance.now(), process.cpuUsage()];
  let last = since;
  const look = () => {
    const now = performance.now();
    // Something kept this from looking, and what comes after that has only begun.
    const wasBlocked = now - last > QUIET.look * 4;
    last = now;
    const { user, system } = process.cpuUsage(used);
    const isComputing = (user + system) / 1000 > (now - since) * QUIET.computing + 5;
    if (wasBlocked || isComputing || hasActive()) [since, used] = [now, process.cpuUsage()];
    else if (now - since >= ms) callback();
  };
  const timer = setInterval(look, QUIET.look);
  timer.unref();
  return () => clearInterval(timer);
}
const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const MOST = 1e6;
/** How much more often than without a change the loops of a test may go on once it also takes longer, in
 *  milliseconds, how much longer it takes for that to be sure, and how often to look at the time: after so many
 *  rounds, or so many milliseconds. */
const ROUNDS = { times: 10, more: 1e5, ms: 100, sure: 300, look: 1e4, every: 10 };
/** Several changes at once can make a test take much longer than any of them does, and are then tried apart. So
 *  giving up too soon costs little. */
const SHARED = { times: 1.5, rounds: 2, reached: 1e5 };
turnOn([]);

const failureOf = (test, error) => ({ line: test?.location?.line ?? 0, name: nameOf(test), message: String(error?.stack || error?.message || error) });

function nameOf(test) {
  const names = [];
  for (let at = test; at && at !== at.file; at = at.suite) names.unshift(at.name);
  return names.join(" ");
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
    const at = this.own.lastIndexOf("/") + 1;
    const [directory, start] = [this.own.slice(0, at), this.own.slice(at)];
    const names = fs.readdirSync(`${plan.claims}/${directory}`).filter((name) => name.startsWith(start) && !name.includes("+"));
    return new Set(names.map((name) => name.slice(start.length)));
  }

  /** Whether this worker is the first to take something, which then tells by whom it is taken. */
  take(name) {
    try {
      fs.writeFileSync(`${plan.claims}/${this.own}${name}`, worker, { flag: "wx" });
      return true;
    } catch {
      return false;
    }
  }

  /** Others find the value whole, or not at all. With `isFirst`, one that is there already stays. */
  put(name, value = 0, { isFirst = false } = {}) {
    const file = `${plan.claims}/${this.own}${name}`;
    fs.writeFileSync(`${file}+${worker}`, JSON.stringify(value));
    if (!isFirst) return fs.renameSync(`${file}+${worker}`, file);
    try {
      fs.linkSync(`${file}+${worker}`, file);
    } catch {}
    fs.rmSync(`${file}+${worker}`);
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

/** An error that nothing catches comes up only then. */
const settled = () => new Promise((resolve) => setImmediate(resolve));

/** How long a worker waits for others, and how often it looks at what they do, in milliseconds. */
const IDLE = 30_000;
const LOOK_AROUND = 20;
/** How long what a worker takes at once for itself should last, in milliseconds. */
const PORTION = 10;
/** A worker helps another one with the same test when what is left takes so many times as long as the test. */
const JOINING = 2;
/** About how long it takes until a new worker can begin to load a file, in milliseconds. */
const STARTING = 300;
/** How many changes may leave something behind that a test fails for, until the test counts as one that passes
 *  only once. */
const SPOILT = 3;
/** From how long a test takes on many workers are to share the tests of its file, which starts processes, in
 *  milliseconds. Quicker ones are done sooner where they are, as other workers join. */
const WAITS = 1000;
/** For how many files at most. They load with each change for that. */
const MOST_WAITING = 2;
/** Where the workers of each test file tell each other what they do, by the project and the file, and how many
 *  workers there are at most, if several may run the same one. */
const sharing = fs.existsSync(`${plan.claims}/sharing`) ? JSON.parse(fs.readFileSync(`${plan.claims}/sharing`, "utf8")) : undefined;

/** Whether one more file may be left to workers that share its tests. */
function mayWait() {
  const board = new Board("waits-");
  return Array.from({ length: MOST_WAITING }, (_, at) => at).some((at) => board.take(at));
}

/** Which tests of a file some worker began with, and which of them are over, as they tell each other in a file. */
class Progress {
  begun = new Set();
  over = new Set();
  size = 0;

  constructor(file) {
    this.file = file;
  }

  /** Each line is an ID after what came of the test: "+" when a worker began with it, "-" when it is over, and "!"
   *  when that worker had to stop. "*" alone is for all of them, as no worker is left. */
  add(...lines) {
    if (lines.length > 0) fs.appendFileSync(this.file, lines.map((line) => `${line}\n`).join(""));
  }

  read() {
    if (!fs.existsSync(this.file)) return this;
    const text = fs.statSync(this.file).size > this.size ? fs.readFileSync(this.file, "latin1") : "";
    const added = text.slice(this.size, text.lastIndexOf("\n") + 1);
    this.size += added.length;
    for (const line of added.split("\n")) {
      const [sign, id] = [line[0], line.slice(1)];
      if (sign === "+") this.begun.add(id);
      if (sign === "-") this.over.add(id);
      if (sign === "!") this.begun.delete(id);
      if (sign === "*") this.begun.clear();
    }
    return this;
  }
}

/** Put the tests in an order that begins with the one that has this number, and with the first ones after the last. */
function beginWith(files, numbers, first) {
  const rank = (task) => (task.tasks ? Math.min(Infinity, ...task.tasks.map(rank)) : ((numbers.get(task) ?? 0) - first + numbers.size) % numbers.size);
  const sort = ({ tasks }) => tasks?.sort((one, other) => rank(one) - rank(other)).forEach(sort);
  files.forEach(sort);
}

/** Runs each test of a file without a change, and then with one after another that it reaches. Other workers can
 *  join: each begins with tests that no other one began with, and then helps with those that have much left. */
class SwitchingRunner extends Runner {
  file = "";
  /** What an error that no test caught says. */
  uncaught;
  /** Set once nothing more is to run here, such as after a test failed without a change that had passed. */
  isOver = false;
  /** Whether a process that a test started reached a place. */
  hasChildren = false;
  /** The tests that are to run, with the number of each. */
  numbers = new Map();
  /** Where the workers that run the file tell each other what they do, if others may join, and how many were
   *  there before this one. */
  board;
  progress;
  before = 0;
  /** Whether this one tells the others which tests it runs, and takes what it tries. */
  isShared = false;
  /** Whether no more workers are to join, as one failed beside the others, or without the tests before. */
  isAlone = false;
  /** Whether it also runs the tests that are over, without a change, as one failed without them. */
  isWhole = false;
  /** Whether tests were left out here that come before others. */
  hasSkipped = false;
  /** What the first one tried before others joined, which are changes with the test that ran then. */
  done;
  finished = [];
  /** How many of the places that are reached outside of the tests the notes have. */
  toldOutside = 0;
  /** The changes that were noticed here, with when that was. */
  noticed = [];
  /** Those with which a loop seemed not to end here before it did in another worker. */
  endless = new Set();
  /** How long the file took to load, how long tests ran since, and how much of the processor this process used
   *  for that, in milliseconds. */
  cost = 0;
  spent = 0;
  used = 0;
  begun = 0;
  /** When it last looked what others do, and told how much is left. */
  looked = 0;
  told = 0;

  onBeforeCollect(paths) {
    run.isFirst = (id) => this.endless.has(id) || (new Board("endless-").take(id) && Boolean(this.endless.add(id)));
    // Without isolation, one can have a file after another.
    Object.assign(this, { isOver: false, numbers: new Map(), before: 0, isShared: false, isAlone: false, isWhole: false, hasSkipped: false, done: undefined });
    Object.assign(this, { finished: [], toldOutside: 0, noticed: [], cost: -performance.now(), spent: 0, used: 0, begun: 0 });
    this.file = paths[0];
    const own = sharing?.boards[`${this.config.name ?? ""} ${this.file}`];
    if (own !== undefined) {
      this.board = new Board(`${own}/`);
      this.progress = new Progress(`${plan.claims}/${own}/progress`);
      while (!this.board.take(`session-${this.before}`)) this.before++;
      this.isShared = this.before > 0;
      [this.isAlone, this.isWhole] = ["alone", "whole"].map((name) => this.board.has(name));
      if (this.isShared) this.keepApart();
      else new Board("pool-").take(process.env.VITEST_POOL_ID);
      this.board.put(`by-${worker}`, { before: this.before, pool: process.env.VITEST_POOL_ID });
    }
    note("enters", this.file);
    return super.onBeforeCollect?.(paths);
  }

  /** Have what tests name by their worker, and their temporary files, differ from those of the others. */
  keepApart() {
    const numbers = Array.from({ length: sharing.most }, (_, at) => String(sharing.most - at));
    process.env.VITEST_POOL_ID = numbers.find((number) => new Board("pool-").take(number)) ?? process.env.VITEST_POOL_ID;
    process.env.VITEST_WORKER_ID = `${process.env.VITEST_POOL_ID}0${this.before}`;
    process.env.TMPDIR = fs.mkdtempSync(path.join(os.tmpdir(), "k"));
    // It can be ended while it loads the file, once the others are done with it.
    process.once("SIGTERM", () => {
      if (hasChildren()) endLeftovers({ all: true });
      process.exit(0);
    });
  }

  /** It fails without a change. That is so always, or for what another worker does, a change or an earlier file left,
   *  or for want of the tests before. */
  failBefore(test) {
    this.isOver = true;
    const isJoined = this.board?.has("joined");
    const isSpoilt = this.board !== undefined && run.hasTried;
    if (!isJoined && !this.hasSkipped && !isSpoilt) {
      note("failing", this.file);
      this.board?.put("over");
    } else if (this.before === 0 && isJoined) {
      note("beside", this.file);
      for (const name of ["alone", "over"]) this.board.put(name);
    } else if (this.board) {
      note("stopped", this.file);
      if (!this.isShared) this.share(test);
      if (test) this.progress.add(`!${test.id}`);
      // A new worker goes on with the test, and when it fails there too, one more that runs those before it as well.
      if (!isJoined && isSpoilt) return;
      for (const name of isJoined ? ["alone"] : this.isWhole ? ["over"] : ["alone", "whole"]) this.board.put(name);
      this.doubt(0);
    }
  }

  /** Have changes that were noticed since then be tried in another way, as that can have been for what other workers
   *  did. */
  doubt(since) {
    for (const { id, at } of this.noticed) {
      if (at < since) continue;
      note("doubted", this.file, id);
      fs.writeSync(noticed, Buffer.from([0]), 0, 1, id);
    }
  }

  leave() {
    note("leaves", this.file, [...run.outside]);
    this.board?.put(`out-${this.before}`);
    if (this.before > 0) fs.rmSync(`${plan.claims}/pool-${process.env.VITEST_POOL_ID}`, { force: true });
  }

  onCollected(files) {
    const inOrder = (task) => {
      task.concurrent = false;
      if (task.type === "test" && (task.mode === "run" || task.mode === "queued") && !plan.spare.includes(task.id)) this.numbers.set(task, this.numbers.size);
      task.tasks?.forEach(inOrder);
    };
    files.forEach(inOrder);
    this.cost += performance.now();
    this.board?.put(`in-${this.before}`);
    if (files.some(({ result }) => result?.state === "fail")) {
      this.failBefore();
      this.leave();
    } else if (this.before === 0) {
      note("start", this.file, run.rounds, this.config.name ?? "");
    } else {
      this.board.put("ready");
      const first = this.isWhole ? 0 : this.choose();
      this.hasSkipped = first > 0;
      beginWith(files, this.numbers, first);
    }
    const caught = (error) => void (this.uncaught ??= error ?? new Error("rejected"));
    process.on("unhandledRejection", caught).on("uncaughtException", caught);
    return super.onCollected?.(files);
  }

  /** The number of the test to begin with, which is in the middle of the most that no worker began with. */
  choose() {
    const { begun, over } = this.progress.read();
    const isOpen = [...this.numbers.keys()].map((test) => !begun.has(test.id) && !over.has(test.id));
    // The first one may not have told yet, which runs them in order.
    if (!this.done && !this.board.has("done")) isOpen.fill(false, 0, this.board.look("busy")?.begun ?? 0);
    for (;;) {
      const taken = new Set([...this.board.names()].filter((name) => name.startsWith("from-")).map((name) => Number(name.slice(5))));
      let [most, size, from] = [0, 0, 0];
      for (let at = 0; at <= isOpen.length; at++) {
        if (isOpen[at] && !taken.has(at)) continue;
        if (at - from > size) [most, size] = [from, at - from];
        from = at + (isOpen[at] ? 0 : 1);
      }
      if (size < 2) return size === 1 ? most : 0;
      const first = this.board.has("joined") ? most + Math.floor(size / 2) : most;
      if (first === most || this.board.take(`from-${first}`)) return first;
    }
  }

  async onBeforeRunTask(test) {
    await super.onBeforeRunTask(test);
    if (test.mode !== "run" && test.mode !== "queued") return;
    this.look();
    if (this.isShared && this.board.has("over")) this.isOver = true;
    if (this.isOver || !this.numbers.has(test) || (this.isShared && !this.isFor(test))) {
      this.hasSkipped = true;
      test.mode = "skip";
      return;
    }
    this.begun++;
    if (this.isShared) this.progress.add(`+${test.id}`);
    // The test itself ends the loop.
    test.repeats = Number.MAX_SAFE_INTEGER;
    test.retry = 0;
    // Nothing in here can end a process that the test waits for.
    if (test.timeout > 0 && test.timeout < Infinity) note("begin", this.file, test.timeout);
    const isDone = this.isWhole && this.progress.read().over.has(test.id);
    this.test = { id: undefined, isDone, step: "before", queue: [], limit: undefined, started: 0, took: 0, rounds: 0, memory: 0, isCut: false, isOnceMore: false, wasHeld: false, held: 0, tried: [], portions: new Map() };
  }

  /** Whether no other worker began with the test, or there is much left to help with. */
  isFor(test) {
    const { begun, over } = this.progress.read();
    if (over.has(test.id)) return this.isWhole;
    if (!begun.has(test.id)) return true;
    const { left = 0, took = 0 } = this.board.look(`c/left-${test.id}`) ?? {};
    return left > took * JOINING + PORTION;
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
    this.test.usage = process.cpuUsage();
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
    for (const one of [measuring, timer]) one?.unref();
    const quiet = Math.max(own.isOnceMore ? QUIET.again : QUIET.first, own.took * PATIENCE.times);
    const giveUpQuiet = () => {
      own.wasHeld = !staysInside();
      giveUp(quietAfter(own.started));
    };
    const stopLooking = isChanged ? whenQuiet(quiet, giveUpQuiet) : () => {};
    try {
      return await Promise.race([body(), late]);
    } finally {
      isOver = true;
      stopLooking();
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
    const [within, places] = [new Set(reached), reachedApart()];
    for (const place of new Set(places)) {
      reached?.add(place);
      this.hasChildren = true;
      if (!seen) continue;
      for (const id of plan.changes[place] ?? []) seen.set(id, places.isSame(id, place) && (!within.has(place) || seen.get(id) === true));
    }
    if (isLate()) note("late", this.file, this.test.id);
    const { rounds, isLeft } = run;
    [run.reached, run.seen] = [undefined, undefined];
    turnOn([]);
    const { result } = test;
    if (result.pending || result.state === "skip") return;
    const isFailed = this.uncaught !== undefined || (result.state === "fail") !== Boolean(test.fails);
    await this.next(test, isFailed, { reached, seen, rounds, isLeft });
    if (this.test.step === "over") result.pending = true;
  }

  /** Go on after a run of the test. */
  async next(test, isFailed, { reached, seen, rounds, isLeft }) {
    const own = this.test;
    const took = performance.now() - own.started;
    const { user, system } = process.cpuUsage(own.usage);
    this.spent += took;
    this.used += (user + system) / 1000;
    // What the test waited for had to be ended, which can be for the system's sake.
    const isHeld = isFailed && !own.isCut && took > (own.limit ?? test.timeout);
    if (own.step === "before" && isHeld && !own.wasHeld) {
      own.wasHeld = true;
      return;
    }
    if (own.step === "before") {
      own.took = took;
      own.rounds = rounds;
      own.limit = own.took * PATIENCE.times + PATIENCE.more;
      note("test", this.file, Math.round(own.took), [...reached], test.id, rounds);
      if (isFailed) {
        this.failBefore(test);
        own.step = "over";
        return;
      }
      if (plan.waits.includes(this.file) && own.took > WAITS && mayWait()) return this.leaveToOthers(own);
      const within = [...reached].filter((place) => !run.outside.has(place)).flatMap((place) => plan.changes[place] ?? []);
      // With one that gives the same values, the test would run as it just did.
      own.queue = own.isDone ? [] : within.filter((id) => seen.get(id) !== true);
      if (this.isShared && own.queue.length > 0) await this.learnDone(test);
    } else if (own.step === "change") {
      if (isHeld) own.held++;
      if (isLeft) {
        note("untried", this.file, [own.id]);
      } else if (isFailed && own.isOnceMore && !(isHeld && own.held < MOST_HELD)) {
        this.tellNoticed(own);
      } else if (isFailed) {
        own.failure = failureOf(test, isHeld ? new Error(`Test timed out in ${Math.round(own.limit)}ms.`) : (this.uncaught ?? test.result.errors?.[0]));
        own.wasHeld ||= isHeld;
        own.step = "again";
        return;
      } else if (own.isOnceMore) {
        note("untried", this.file, [own.id]);
      } else if (!reached.has(plan.places[own.id])) {
        this.leaveHidden(own, reached);
      }
    } else if (isFailed) {
      return this.spoil(test, own);
    } else if (own.wasHeld || ((this.isShared || this.board?.has("joined")) && !staysInside())) {
      // It can have failed for what another worker did just then.
      [own.step, own.isOnceMore] = ["change", true];
      return;
    } else {
      this.tellNoticed(own);
    }
    [own.isOnceMore, own.wasHeld, own.held] = [false, false, 0];
    while (own.queue.length > 0 && !this.isOver) {
      own.id = own.queue.shift();
      if (!isOpen(own.id)) continue;
      // Another worker finds out whether a loop ends with it.
      if (!this.endless.has(own.id) && new Board("endless-").has(own.id)) {
        note("untried", this.file, [own.id]);
        continue;
      }
      if (!this.takes(test, own)) continue;
      note("try", this.file, own.id);
      own.step = "change";
      return;
    }
    own.step = "over";
    if (!this.isOver) this.finish(test);
  }

  /** What an earlier run left, such as in a cache, keeps the test from reaching the change again. So this run was
   *  as one without a change, and tells what else is not worth trying before the file loads again. */
  leaveHidden(own, reached) {
    const isHidden = (id) => !reached.has(plan.places[id]);
    note("untried", this.file, [own.id, ...own.queue.filter(isHidden)]);
    own.queue = own.queue.filter((id) => !isHidden(id));
  }

  tellNoticed({ id, failure }) {
    note("noticed", this.file, id, failure);
    fs.writeSync(noticed, Buffer.from([1]), 0, 1, id);
    this.noticed.push({ id, at: Date.now() });
  }

  /** Leave the file to workers that share its tests. */
  leaveToOthers(own) {
    note("waits", this.file);
    this.board?.put("over");
    own.step = "over";
    this.isOver = true;
  }

  finish(test) {
    this.finished.push(test.id);
    // A worker that has to be ended does not come to tell.
    if (run.outside.size > this.toldOutside) note("outside-of", this.file, [...run.outside]);
    this.toldOutside = run.outside.size;
    if (this.isShared) this.progress.add(`-${test.id}`);
  }

  /** What the change did is still there, or the test passes only once. Another worker can go on. */
  spoil(test, own) {
    note("spoilt", this.file, own.id);
    Object.assign(test.result, { state: "pass", errors: undefined });
    own.step = "over";
    this.isOver = true;
    if (!this.board) return;
    this.board.put(`c/bad-${own.id}`);
    if (!this.isShared) this.share(test, own);
    else this.returnTaken(own);
    let count = 1;
    while (count < SPOILT && !this.board.take(`c/spoilt-${test.id}-${count}`)) count++;
    if (count < SPOILT) return this.progress.add(`!${test.id}`);
    note("untried", this.file, own.queue);
    this.finish(test);
  }

  /** What this worker took and did not try is not tried with the test. */
  returnTaken(own) {
    note("untried", this.file, own.queue.filter((id) => own.portions.get(Math.floor(id / own.size))));
  }

  /** Tell the others what this one did by itself, and take what it tries from now on. */
  share(test, own) {
    this.isShared = true;
    this.done = { test: test?.id, ids: own?.tried ?? [] };
    this.progress.add(...this.finished.map((id) => `-${id}`), ...(test ? [`+${test.id}`] : []));
    this.board.put("done", this.done);
  }

  /** Learn what the first worker tried by itself. It tells soon if it is at the same test. */
  async learnDone(test) {
    for (const since = performance.now(); !this.done && performance.now() - since < IDLE; await pause(LOOK_AROUND)) {
      this.done = this.board.look("done");
      if (this.board.look("busy")?.test !== test.id || this.board.has("over")) return;
    }
  }

  /** See now and then what the others do, and tell them how much is left. */
  look(test, own) {
    const now = performance.now();
    if (!this.board || this.isOver || now - this.looked < LOOK_AROUND) return;
    this.looked = now;
    if (!this.isShared && this.board.has("ready")) this.share(test, own);
    if (!this.isAlone && this.board.has("alone")) {
      this.isAlone = true;
      // The first one goes on by itself. What it noticed beside the others can have been for what they did.
      this.doubt(this.before === 0 ? fs.statSync(`${plan.claims}/${this.board.own}joined`).mtimeMs : 0);
      if (this.before > 0) {
        this.isOver = true;
        if (own) this.returnTaken(own);
        if (test) this.progress.add(`!${test.id}`);
        return;
      }
    }
    if (now - this.told < LOOK_AROUND * 5) return;
    this.told = now;
    const left = own ? own.queue.length * own.took : 0;
    if (this.isShared && own) this.board.put(`c/left-${test.id}`, { left, took: own.took });
    if (this.begun === 0) return;
    // The tests that no worker began with are as long as those before.
    const { begun, over } = this.progress.read();
    const open = this.isShared ? [...this.numbers.keys()].filter(({ id }) => !begun.has(id) && !over.has(id)).length : this.numbers.size - this.begun;
    const isApart = this.hasChildren || plan.waits.includes(this.file);
    const share = Math.max(this.used / this.spent, isApart ? 1 : 0);
    const about = { begun: this.before === 0 ? this.begun : 0, test: this.before === 0 ? test?.id : undefined };
    this.board.put("busy", { ...about, spent: this.spent, cost: this.cost + STARTING, left: left + (this.spent * open) / this.begun, share, isApart, fits: roomForMore() });
  }

  /** Whether it is for this worker to try the change with the test. */
  takes(test, own) {
    if (!this.board) return true;
    this.look(test, own);
    if (this.isOver) return false;
    const { id } = own;
    if (!this.isShared) {
      own.tried.push(id);
      return true;
    }
    if ((this.done?.test === test.id && this.done.ids.includes(id)) || this.board.has(`c/bad-${id}`)) return false;
    if (own.size === undefined) {
      this.board.put(`c/size-${test.id}`, Math.ceil(Math.min(PORTION / own.took, 64)), { isFirst: true });
      own.size = this.board.get(`c/size-${test.id}`);
    }
    const portion = Math.floor(id / own.size);
    if (!own.portions.has(portion)) own.portions.set(portion, this.board.take(`c/${test.id}-${portion}`));
    return own.portions.get(portion);
  }

  async onAfterRunSuite(suite) {
    if ("filepath" in suite) {
      const isFailing = suite.result?.state === "fail" && !this.isOver;
      if (isFailing) this.failBefore();
      for (const place of reachedApart()) run.outside.add(place);
      if (this.hasChildren) endLeftovers({ all: false });
      // One that had to stop can have been the last one with something to do.
      const isDone = this.isShared ? [...this.numbers.keys()].every(({ id }) => this.progress.read().over.has(id)) : !this.isOver;
      if (isDone && !isFailing && !this.board?.has("over")) {
        note("end", this.file, [...run.outside], this.config.name ?? "");
        this.board?.put("over");
      }
      this.leave();
    }
    return super.onAfterRunSuite(suite);
  }
}

/** How long a file may take to load, in milliseconds, for a loop in it not to count as one without an end. */
const LOADING = 500;

/** How long a file may take to load with changes on that takes this long without one, in milliseconds. A test that
 *  waits for too long ends by itself before that. */
const mostOf = (took, { testTimeout }) => took * 10 + Math.max(testTimeout || Infinity, 5000) + 1000;

/** The settings with that much more time for each test, in milliseconds, as others run beside it. */
const withPatience = (config, ms) => {
  const longer = (time) => (time > 0 ? time + ms : time);
  return { ...config, testTimeout: longer(config.testTimeout), hookTimeout: longer(config.hookTimeout) };
};

/** Whether what this worker waited for had to be ended since the last call. */
function wasEnded() {
  const mark = `${plan.claims}/ended-${worker}`;
  const isThere = fs.existsSync(mark);
  if (isThere) fs.rmSync(mark);
  return isThere;
}

/** What a test that is given up for that says of how long it took. */
const quietAfter = (since) => `Test timed out in ${Math.round(performance.now() - since)}ms, with nothing left to wait for.`;

/** Gives a test up that has nothing left to wait for with the changes that are on. */
class LoadedRunner extends Runner {
  async runTask(test) {
    const body = Runner.getTestFn(test);
    if (run.on.size === 0) return body();
    const since = performance.now();
    let stopLooking;
    const quiet = new Promise((_, reject) => {
      // Several changes are tried apart then, so that giving up too soon costs little. With one, what does not show
      // may take as long as the whole file does without it.
      const ms = run.on.size > 1 ? QUIET.first : Math.max(QUIET.again, run.usual.took * PATIENCE.times);
      stopLooking = whenQuiet(ms, () => reject(new Error(quietAfter(since))));
    });
    try {
      return await Promise.race([body(), quiet]);
    } finally {
      stopLooking();
    }
  }
}

/** Waits until the workers are there that load the file as it is at the same time, to see whether it passes beside
 *  itself, as it tells nothing when one of them does so after the other. Returns whether they are. `first` is how
 *  many load it before that, and `together` how many wait for each other at most. */
async function meet(file, project, { first = 0, together = Infinity } = {}) {
  const own = plan.pairs.flatMap(([ids, name], index) => (ids.length === 0 && name === file ? [index] : []));
  const board = new Board(`there-${own[0]}-${encodeURIComponent(project ?? "")}-`);
  let at = 0;
  while (!board.take(at)) at++;
  const most = Math.min(Number(fs.readFileSync(`${plan.claims}/workers`, "utf8")), together);
  const last = Math.min((Math.floor(at / most) + 1) * most, own.length - first) - 1;
  for (const since = performance.now(); !board.has(last) && performance.now() - since < OTHERS.most; ) await pause(1);
  return board.has(last);
}

/** Runs a test file with changes turned on from the start: one that the loading of the file can reach, or
 *  several at once that its tests pass with one by one. */
class LoadingRunner extends LoadedRunner {
  file = "";
  ids = [];
  /** The tests to leave out. */
  spare = [];
  /** As for the run. */
  usual;
  /** Whether what comes next says nothing more. */
  isOver = false;
  isNoticed = false;
  /** Whether the others loaded the file as it is at the same time, if any were to. */
  hasMet = true;
  /** What this took to load, and where it tells that this says nothing, so that it loads once more. */
  claimed;
  held;

  async onBeforeCollect(paths) {
    this.file = paths[0];
    this.ids = this.claim();
    // Nothing is left to try, so this ends here.
    if (!this.ids) throw new Error("maomao: nothing to try");
    // Several workers can load the file without a change, which only differ in this.
    this.label = this.ids.join() || `-${process.pid}`;
    note("try", this.file, this.label, this.ids.length > 0 && this.usual.took < Infinity ? this.usual.most : null);
    const caught = (error) => this.notice(undefined, error ?? new Error("rejected"));
    process.on("unhandledRejection", caught).on("uncaughtException", caught);
    run.reached = new Set();
    run.usual = this.usual;
    loadOthers(this);
    if (this.usual.took < Infinity) this.config = withPatience(this.config, this.usual.took * (this.ids.length > 1 ? 10 : PATIENCE.times));
    if (this.ids.length === 0) this.hasMet = await meet(this.file, this.config.name);
    turnOn(this.ids);
    return super.onBeforeCollect?.(paths);
  }

  /** Each worker takes others of the changes to try with its file, or none to load it as it is. */
  claim() {
    for (const [index, [ids, file, spare, took, rounds]] of plan.pairs.entries()) {
      const open = ids.filter(isOpen);
      if (file !== this.file || (ids.length > 0 && open.length === 0)) continue;
      try {
        const name = `${index}-${encodeURIComponent(this.config.name ?? "")}`;
        fs.closeSync(fs.openSync(`${plan.claims}/${name}`, "wx"));
        [this.claimed, this.held] = [`${plan.claims}/${name}`, `${plan.claims}/held-${name}`];
        // It loads the code too, which the time is not known of.
        [this.spare, this.usual] = [spare, { took: rounds === null ? Infinity : took + LOADING, rounds: rounds ?? 0, most: mostOf(took + LOADING, this.config) }];
        return open;
      } catch {}
    }
    return undefined;
  }

  notice(test, error) {
    if (this.isOver) return;
    this.isNoticed = true;
    if (wasEnded()) {
      const times = 1 + (fs.existsSync(this.held) ? JSON.parse(fs.readFileSync(this.held, "utf8")).times : 0);
      if (times < MOST_HELD) {
        this.isOver = true;
        fs.writeFileSync(this.held, JSON.stringify({ claim: this.claimed, file: this.file, project: this.config.name ?? "", times }));
        return;
      }
    }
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
    if (this.ids.length === 0 && !this.isNoticed && this.hasMet) note("unchanged", this.file);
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
class OnceMoreRunner extends LoadedRunner {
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
  /** The line of each test and suite, which takes Vitest as long as all the rest to find. So this only asks for
   *  them as long as they are not known. */
  lines;
  keyOf = (task) => `${task?.id} ${nameOf(task)}`;

  onBeforeCollect(paths) {
    run.reached = new Set();
    run.usual = this.usual;
    turnOn(this.ids);
    return super.onBeforeCollect?.(paths);
  }

  notice(test, error, isUncaught = false) {
    if (this.failure) return;
    const failure = failureOf(test, error);
    [this.failure, this.isUncaught] = [{ ...failure, line: failure.line || (this.lines?.[this.keyOf(test)] ?? 0) }, isUncaught];
  }

  onCollected(files) {
    if (!this.lines) {
      this.lines = {};
      const add = (task) => {
        if (task.location) this.lines[this.keyOf(task)] = task.location.line;
        task.tasks?.forEach(add);
      };
      files.forEach(add);
    }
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
    loadOthers(this);
    const only = fs.existsSync(`${plan.claims}/one-project`) ? undefined : paths[0];
    for (let next; !this.isSpoilt && (next = this.claim(only)); ) await (next === "wait" ? pause(OTHERS.look) : this.try(next));
    for (const file of this.unsettled.keys()) await this.settle(file);
    throw new Error("maomao: nothing to try");
  }

  nameOf = (kind, file) => `${plan.claims}/${kind}-${plan.pairs.findIndex((pair) => pair[1] === file)}-${encodeURIComponent(this.config.name ?? "")}`;
  /** Whether the file fails as it is, beside itself in other workers. */
  isFailing = (file) => fs.existsSync(this.nameOf("fails", file));

  /** Whether this worker is the first to take the pair. */
  take(index) {
    this.taken.add(index);
    try {
      fs.closeSync(fs.openSync(`${plan.claims}/${index}-${encodeURIComponent(this.config.name ?? "")}`, "wx"));
      return true;
    } catch {
      return false;
    }
  }

  /** The next load of a file without a change, beside itself in other workers. All of them go to the same file until
   *  enough came for it, as two that wait for others at different files would wait for each other. */
  claimBeside(only) {
    const queue = `${plan.claims}/beside-${encodeURIComponent(this.config.name ?? "")}${only ? `-${plan.pairs.findIndex(([, file]) => file === only)}` : ""}`;
    const files = [...new Set(plan.pairs.map(([, file]) => file))].filter((file) => !only || file === only);
    const isLeft = (file) => !this.besides.has(file) && this.usualOf(file) && !this.isFailing(file);
    const takeOf = (file) => {
      const [, ...indices] = plan.pairs.flatMap(([ids, name], index) => (ids.length === 0 && name === file ? [index] : []));
      const index = indices.find((index) => !this.taken.has(index) && this.take(index));
      if (index === undefined) this.besides.add(file);
      return index;
    };
    while (true) {
      const known = fs.existsSync(queue) ? fs.readFileSync(queue, "utf8").trim().split("\n").map(Number) : [];
      for (const file of known.map((at) => files[at]).filter(isLeft)) {
        const index = takeOf(file);
        if (index !== undefined) return { id: undefined, file, spare: plan.pairs[index][2], usual: this.usualOf(file) };
      }
      const next = files.findIndex((file, at) => !known.includes(at) && isLeft(file));
      if (next === -1) return undefined;
      // Another one can have come first, so look at it again.
      fs.appendFileSync(queue, `${next}\n`);
    }
  }
  /** The files that enough workers came to. */
  besides = new Set();

  /** The next load that no worker took, or "wait" while all that is left needs to know how its file does. */
  claim(only) {
    const beside = this.claimBeside(only);
    if (beside) return beside;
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
      if (!this.take(index)) continue;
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
    const label = id === undefined ? `-${worker}` : String(id);
    note("try", file, label, id === undefined ? null : mostOf(usual.whole.took, this.config));
    const hasMet = id !== undefined || !usual || (await meet(file, this.config.name, { first: 1, together: 2 }));
    const started = performance.now();
    const spare = [...notReaching, ...(usual?.slow ?? [])];
    const { failure, isUncaught, ran, reached, rounds, isEndless, tests, lines } = await this.load(file, {
      ids: id === undefined ? [] : [id],
      spare,
      ...this.within(id === undefined ? undefined : usual),
    });
    note("loaded", file, label);
    // It is over for those that wait for it, although it does not tell how the file does beside itself.
    if (!hasMet) return fs.appendFileSync(this.nameOf("done", file), ".");
    if (id === undefined) return this.learn(file, failure, usual ?? { ...usualWith(tests, performance.now() - started, rounds), reached: [...reached], lines, fits: roomForMore() });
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

  /** How long a load may take, which is known from the usual for a change. */
  within = (usual) => ({ usual: usual && { ...usual, most: mostOf(usual.took, this.config) }, patience: usual ? usual.took * PATIENCE.times : 60_000 });

  /** Tell the others how the file does as it is. */
  learn(file, failure, usual) {
    const name = this.nameOf(failure ? "fails" : "usual", file);
    fs.writeFileSync(`${name}+${worker}`, JSON.stringify({ ...usual, reached: [...usual.reached] }));
    fs.renameSync(`${name}+${worker}`, name);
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
    const label = `-${worker}`;
    note("try", file, label);
    const { failure } = await this.load(file, { ids: [], spare, most, patience: 60_000 });
    note("loaded", file, label);
    const wanted = plan.pairs.filter(([ids, name]) => ids.length === 0 && name === file).length;
    const done = this.nameOf("done", file);
    const count = () => (fs.existsSync(done) ? fs.statSync(done).size : 0);
    for (const since = performance.now(); count() < wanted && performance.now() - since < OTHERS.most; ) await pause(OTHERS.look);
    const isSure = !failure && !this.isFailing(file) && count() >= wanted;
    if (failure) this.isSpoilt = true;
    for (const { id, failure, spare } of found) {
      // It can have failed for what another worker did just then.
      const comesAgain = async () => staysInside() || (await this.load(file, { ids: [id], spare, ...this.within(this.usualOf(file)) })).failure;
      if (isSure && (await comesAgain())) note("noticed", file, id, failure);
      else fs.writeSync(noticed, Buffer.from([0]), 0, 1, id);
    }
  }

  async load(file, options) {
    wasEnded();
    let found = await this.loadOnce(file, options);
    for (let held = 1; held < MOST_HELD && found.failure && wasEnded(); held++) found = await this.loadOnce(file, options);
    return found;
  }

  async loadOnce(file, { ids, spare, usual, patience, most = Infinity }) {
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
    const lines = this.usualOf(file)?.lines;
    const config = { ...withPatience(this.config, patience), includeTaskLocation: !lines };
    const runner = Object.assign(new OnceMoreRunner(this.config), { ids, spare, usual, most, lines, _otel: this._otel, config });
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
    const found = { failure, isUncaught, ran, tests, lines: runner.lines, reached: run.reached, rounds: run.rounds, isEndless: isLate() };
    run.reached = undefined;
    turnOn([]);
    return found;
  }
}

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
    if (!this.role) {
      const found = await this.choose(paths[0]);
      if (found?.file !== paths[0]) {
        if (found) await this.runOther(found);
        throw new Error("maomao: nothing to try");
      }
      Object.assign(this, found);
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

  /** Take what is needed most, for the file of this worker if there is something, and wait while others can
   *  still leave something. */
  async choose(own) {
    const files = [own, ...plan.spread.files.filter((file) => file !== own)];
    const boards = files.map((file) => new Board(`${plan.spread.files.indexOf(file)}-`));
    const over = new Set();
    for (let [since, count] = [performance.now(), 0]; performance.now() - since < IDLE; await pause(50)) {
      const all = boards.map((board) => board.names());
      for (const [at, names] of all.entries()) {
        if (over.has(at)) continue;
        [this.board, this.isLate] = [boards[at], false];
        const found = names.has("failing") ? undefined : this.nextRole(names);
        if (found) return { ...found, file: files[at], board: boards[at] };
        // What a worker took is what it does until it says that it ended.
        const isGoingOn = (name) => /^(before|run|redo|again|lead)-/.test(name) && !names.has(`ended-${name}`);
        if (!names.has("failing") && (this.isLate || [...names].some(isGoingOn))) continue;
        over.add(at);
        note("over", files[at]);
      }
      if (over.size === files.length) return undefined;
      const now = all.reduce((sum, names) => sum + names.size, 0);
      if (now !== count) [since, count] = [performance.now(), now];
    }
    return undefined;
  }

  /** Each worker can run any of the files. */
  async runOther(found) {
    const { startTests } = await import("BROWSER");
    const runner = Object.assign(new SpreadRunner(this.config), found, { _otel: this._otel });
    Object.defineProperty(runner, "moduleRunner", { value: this.moduleRunner });
    runner.onTestAnnotate ??= (_, annotation) => annotation;
    await startTests([found.file], runner);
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
      beginWith(files, this.numbers, Math.floor(this.from * count));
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
    [run.rounds, run.next, run.since, run.used] = [0, ROUNDS.look, this.started, computed()];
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
      for (let held = 1; ; held++) {
        try {
          return await Promise.race([body(), late]);
        } catch (error) {
          // A process that the test still waits for when its time is over can hang by itself too.
          const isHeld = hasChildren() && /timed out/.test(String(error?.message));
          if (this.id === 0 || this.isCut || held >= (wasEnded() ? MOST_HELD : isHeld ? 2 : 0)) throw error;
          endLeftovers({ all: true });
          this.started = performance.now();
        }
      }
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
