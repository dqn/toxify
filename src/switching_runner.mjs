/** Runs each test with one change after another turned on, in the worker that loaded it once. karaburi
 *  puts the runner of Vitest and the file of the plan in place of the names in capitals. */
import fs from "node:fs";
import * as vitest from "VITEST";

const { performance, setImmediate, setTimeout, clearTimeout, process } = globalThis;
const Runner = vitest.TestRunner ?? vitest.VitestTestRunner;
const plan = JSON.parse(fs.readFileSync("PLAN", "utf8"));
const log = fs.openSync(plan.log, "a");
/** A byte for each change, which is 1 once a test noticed it, and 2 when it is not to be tried. */
const noticed = fs.openSync(plan.noticed, "r+");

const note = (...entry) => fs.writeSync(log, `${JSON.stringify(entry)}\n`);
const byte = Buffer.alloc(1);
const isOpen = (id) => fs.readSync(noticed, byte, 0, 1, id) === 1 && (byte[0] === 0 || (byte[0] === 1 && plan.every));

/** What the code of the files with changes asks, at each place that it reaches. */
const run = (globalThis.__karaburi_run ??= {
  /** The change that is on, and its place. */
  on: 0,
  place: 0,
  /** The places that the test has reached, or undefined while none runs. */
  reached: undefined,
  /** The places that something reached while no test ran, such as the loading of the module. */
  outside: new Set(),
  /** How often the change may be reached, which a loop without an end soon is. */
  left: 0,
  /** What the constants are with the change on, by the number of the change. */
  values: new Map(),
  reach(place) {
    if (this.reached === undefined) this.outside.add(place);
    else this.reached.add(place);
    if (place !== this.place) return 0;
    if (this.left-- < 0) throw new Error("karaburi: reached too often");
    return this.on;
  },
});

/** Where the processes that this worker starts note the places that they reach. */
const apart = `${plan.log}-${process.pid}-${process.env.VITEST_WORKER_ID ?? 0}`;

/** Tell the processes that start from now on which change is on. */
function tell(on, place) {
  process.env.KARABURI_RUN = JSON.stringify([on, place, apart]);
}

/** The places that they reached since the last call. */
function reachedApart() {
  if (!fs.existsSync(apart)) return [];
  // One can note more meanwhile.
  fs.renameSync(apart, `${apart}-read`);
  return fs.readFileSync(`${apart}-read`, "utf8").split("\n").filter(Boolean).map(Number);
}
tell(0, 0);

/** How much longer than without a change a test may take, in milliseconds. */
const PATIENCE = { times: 3, more: 2000 };
const MOST = 1e6;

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
    if (this.isSpoilt) {
      test.mode = "skip";
      return;
    }
    // The test itself ends the loop.
    test.repeats = Number.MAX_SAFE_INTEGER;
    test.retry = 0;
    this.test = { step: "before", queue: [], limit: undefined, started: 0, took: 0 };
  }

  onBeforeTryTask(test, options) {
    test.result.errors = undefined;
    if (test.result.attempts) test.result.attempts.length = 0;
    super.onBeforeTryTask(test, options);
    const { step, id } = this.test;
    this.uncaught = undefined;
    // What something reached that a test did not start.
    if (step === "before") for (const place of reachedApart()) run.outside.add(place);
    [run.reached, run.values] = [new Set(), new Map()];
    [run.on, run.place, run.left] = step === "change" ? [id, plan.places[id], MOST] : [0, 0, 0];
    tell(run.on, run.place);
    this.test.started = performance.now();
  }

  async runTask(test) {
    const body = Runner.getTestFn(test);
    const { step, limit } = this.test;
    if (step !== "change") return body();
    let timer;
    const late = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(`Test timed out in ${Math.round(limit)}ms.`)), limit);
    });
    try {
      return await Promise.race([body(), late]);
    } finally {
      clearTimeout(timer);
    }
  }

  async onAfterRetryTask(test, options) {
    await super.onAfterRetryTask?.(test, options);
    await settled();
    const { reached } = run;
    for (const place of reachedApart()) reached?.add(place);
    if (run.on > 0 && run.left < 0) note("late", this.file, run.on);
    [run.on, run.place, run.reached] = [0, 0, undefined];
    tell(0, 0);
    const { result } = test;
    if (result.pending || result.state === "skip") return;
    const isFailed = this.uncaught !== undefined || (result.state === "fail") !== Boolean(test.fails);
    this.next(test, isFailed, reached);
    if (this.test.step === "over") result.pending = true;
  }

  /** Go on after a run of the test. */
  next(test, isFailed, reached) {
    const own = this.test;
    if (own.step === "before") {
      own.took = performance.now() - own.started;
      own.limit = own.took * PATIENCE.times + PATIENCE.more;
      note("test", this.file, Math.round(own.took), [...reached]);
      if (isFailed) {
        note("failing", this.file);
        own.step = "over";
        return;
      }
      own.queue = [...reached].filter((place) => !run.outside.has(place)).flatMap((place) => plan.changes[place] ?? []);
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
      note("end", suite.filepath, [...run.outside]);
    }
    return super.onAfterRunSuite(suite);
  }
}

/** Runs a test file with one change turned on from the start, for one that the loading of it reaches. */
class LoadingRunner extends Runner {
  file = "";
  id = 0;
  /** Whether what comes next says nothing more. */
  isOver = false;
  isNoticed = false;

  onBeforeCollect(paths) {
    this.file = paths[0];
    this.id = this.claim();
    // Nothing is left to try, so this ends here.
    if (this.id === 0) throw new Error("karaburi: nothing to try");
    note("try", this.file, this.id);
    const caught = (error) => this.notice(undefined, error ?? new Error("rejected"));
    process.on("unhandledRejection", caught).on("uncaughtException", caught);
    [run.on, run.place, run.left, run.reached] = [this.id, plan.places[this.id], MOST, new Set()];
    tell(run.on, run.place);
    return super.onBeforeCollect?.(paths);
  }

  /** Each worker takes another one of the changes to try with its file. */
  claim() {
    for (const [index, [id, file]] of plan.pairs.entries()) {
      if (file !== this.file || !isOpen(id)) continue;
      try {
        fs.closeSync(fs.openSync(`${plan.claims}/${index}-${encodeURIComponent(this.config.name ?? "")}`, "wx"));
        return id;
      } catch {}
    }
    return 0;
  }

  notice(test, error) {
    if (this.isOver) return;
    this.isNoticed = true;
    this.isOver = !plan.every;
    note(run.left < 0 ? "late" : "noticed", this.file, this.id, failureOf(test, error));
    fs.writeSync(noticed, Buffer.from([1]), 0, 1, this.id);
  }

  onCollected(files) {
    for (const { result } of files) if (result?.state === "fail") this.notice(undefined, result.errors?.[0]);
    return super.onCollected?.(files);
  }

  async onBeforeRunTask(test) {
    await super.onBeforeRunTask(test);
    if (this.isOver) test.mode = "skip";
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
    for (const place of reachedApart()) run.reached.add(place);
    if (!this.isNoticed) note("passed", this.file, this.id, run.reached.has(run.place));
    this.isOver = true;
  }
}

export default plan.pairs.length > 0 ? LoadingRunner : SwitchingRunner;
