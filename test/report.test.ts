import fs from "node:fs";
import path from "node:path";
import { describe, expect, test } from "vitest";
import { Repo } from "./repo.ts";

const IMPORTS = `import { expect, test } from "vitest";\nimport { add } from "./add.ts";\n`;
const OLD_TEST = `test("adds", () => {\n  expect(add(1, 2)).toBe(3);\n});\n`;
const base = {
  "src/add.ts": "export const add = (a: number, b: number) => a + b;\n",
  "src/add.test.ts": IMPORTS + OLD_TEST,
};
const CLAMPED = "export const add = (a: number, b: number) => Math.max(0, a + b);\n";
const PROVES = `test("clamps", () => {\n  expect(add(-1, 0)).toBe(0);\n});\n`;
const VACUOUS = `test("adds zero", () => {\n  expect(add(0, 0)).toBe(0);\n});\n`;

/** A line as --log writes it, for a run that judged one test. */
const record = (minute: number, name: string, verdict: string) =>
  `${JSON.stringify({
    at: `2026-01-01T00:0${minute}:00.000Z`,
    repository: "/none/.git",
    branch: "fix",
    directory: "",
    head: `head-${minute}`,
    tests: [{ file: "a.test.ts", name, verdict }],
    exit: verdict === "unproved" ? 1 : 0,
    ms: 4000,
  })}\n`;

const NOTHING = `0 added test(s) judged

Passed without the change, then changed to fail without it: 0
Passed without the change, then removed or renamed: 0
Still pass without the change: 0

0 run(s) that judged a test: median 0.0s, longest 0.0s, total 0.0s
  0 found a test that passes without the change, 0 could not tell, 0 were stopped
`;

describe.concurrent("maomao report", () => {
  test("lists the tests that came to fail without the change, those that still pass, and the time the runs took", async ({ expect }) => {
    using repo = new Repo(base);
    const log = path.join(repo.dir, ".git/maomao.jsonl");
    const vacuous = (name: string) => VACUOUS.replace("adds zero", name);
    repo.git("checkout", "-q", "-b", "fix");
    repo.commit({ "src/add.ts": CLAMPED, "src/add.test.ts": IMPORTS + OLD_TEST + PROVES + VACUOUS + vacuous("adds nothing") + vacuous("keeps zero") });
    expect((await repo.run(["tests", "--log", log])).status).toBe(1);
    repo.commit({ "src/add.test.ts": IMPORTS + OLD_TEST + PROVES + VACUOUS.replace("add(0, 0)", "add(-2, 1)") + vacuous("keeps zero") });
    expect((await repo.run(["tests", "--log", log])).status).toBe(1);

    const { status, stdout, stderr } = await repo.run(["tests", "report", log]);
    expect(stdout.replace(/\d+\.\ds/g, "<time>")).toBe(`4 added test(s) judged

Passed without the change, then changed to fail without it: 1
  fix  src/add.test.ts  adds zero
Passed without the change, then removed or renamed: 1
  fix  src/add.test.ts  adds nothing
Still pass without the change: 1
  fix  src/add.test.ts  keeps zero

2 run(s) that judged a test: median <time>, longest <time>, total <time>
  2 found a test that passes without the change, 0 could not tell, 0 were stopped
`);
    expect(stderr).toBe("");
    expect(status).toBe(0);

    repo.git("update-ref", "refs/remotes/origin/fix", "HEAD");
    expect((await repo.run(["tests", "report", log])).stdout).toContain("  fix  src/add.test.ts  keeps zero  (pushed anyway)\n");
  });

  test("explains wrong arguments", async ({ expect }) => {
    using repo = new Repo({});
    repo.write({ "a.jsonl": "", "b.jsonl": "", "--odd.jsonl": "" });
    const one = "maomao tests report takes the file that --log wrote";
    for (const [args, message] of [
      [["--nope", "a.jsonl"], "Unknown option '--nope'."],
      [["--json", "a.jsonl"], "Unknown option '--json'."],
      [["--odd.jsonl"], "Unknown option '--odd.jsonl'."],
      [[], one],
      [["a.jsonl", "b.jsonl"], one],
      [["a.jsonl", "--", "b.jsonl"], one],
    ] as const) {
      const { status, stdout, stderr } = await repo.start(["tests", "report", ...args]).result;
      expect(stderr, args.join(" ")).toMatch(/^maomao: .*\n\nusage: maomao /);
      expect(stderr).toContain(`maomao: ${message}`);
      expect([stdout, status]).toEqual(["", 2]);
    }
    const missing = await repo.run(["tests", "report", "missing.jsonl"]);
    expect(missing.stderr).toMatch(/^maomao: cannot read missing\.jsonl: .*\n$/);
    expect(missing.status).toBe(2);

    expect(await repo.run(["tests", "report", "--", "--odd.jsonl"])).toEqual({ status: 0, stdout: NOTHING, stderr: "" });
  });

  test("leaves out the lines that --log did not write, and says which they are", async ({ expect }) => {
    using repo = new Repo({});
    const inCharacter = (line: string) => Buffer.from(line).subarray(0, Buffer.from(line).indexOf("切") + 1);
    const lines = [
      record(0, "one", "unproved"),
      inCharacter(record(1, "切れた", "unproved")),
      "\n\n",
      record(2, "one", "proved"),
      "not a record\r\n",
      record(3, "two", "unproved").replace("\n", "\r\n"),
      '{"at":"2026-01-01T00:04:00.000Z"}\n',
      record(5, "three", "unproved").slice(0, 80),
    ];
    fs.writeFileSync(path.join(repo.dir, "log.jsonl"), Buffer.concat(lines.map((line) => Buffer.from(line))));

    const { status, stdout, stderr } = await repo.run(["tests", "report", "log.jsonl"]);
    expect(stderr).toMatch(
      /^maomao: left out, not a record that --log wrote: line\(s\) 2, 5, 7, 8 of log\.jsonl \(line 2: EOF while parsing a string at column \d+\)\n$/,
    );
    expect(stdout).toBe(`2 added test(s) judged

Passed without the change, then changed to fail without it: 1
  fix  a.test.ts  one
Passed without the change, then removed or renamed: 0
Still pass without the change: 1
  fix  a.test.ts  two

3 run(s) that judged a test: median 4.0s, longest 4.0s, total 12.0s
  2 found a test that passes without the change, 0 could not tell, 0 were stopped
`);
    expect(status).toBe(0);
  });

  test("takes a file for no log when none of its lines is a record, and an empty one for a log without runs", async ({ expect }) => {
    using repo = new Repo(base);
    repo.commit({ "src/add.test.ts": IMPORTS + OLD_TEST + VACUOUS });
    const result = await repo.run(["tests", "--json", "--commit", "HEAD"]);
    expect(JSON.parse(result.stdout)).toMatchObject({ tests: [] });
    repo.write({ "result.json": result.stdout, "empty.jsonl": "", "blank.jsonl": "\n\n" });

    const { status, stdout, stderr } = await repo.run(["tests", "report", "result.json"]);
    expect(stderr).toBe("maomao: result.json is not a log that --log wrote: line 1: EOF while parsing an object at column 1\n");
    expect([stdout, status]).toEqual(["", 2]);

    for (const file of ["empty.jsonl", "blank.jsonl"]) {
      expect(await repo.run(["tests", "report", file]), file).toEqual({ status: 0, stdout: NOTHING, stderr: "" });
    }
  });
});

test("each command prints its help for --help and -h", async ({ expect }) => {
  using repo = new Repo({});
  const help = async (...args: string[]) => {
    const { status, stdout, stderr } = await repo.run(args);
    expect([args, status, stderr]).toEqual([args, 0, ""]);
    expect(await repo.run([...args.slice(0, -1), "-h"])).toEqual({ status, stdout, stderr });
    return stdout;
  };
  const tests = await help("tests", "--help");
  expect(tests).toMatch(/^usage: maomao tests \[options\] .*\n {7}maomao tests report <log> /);
  expect(tests).toContain("\nexit status:\n");
  expect(await help("tests", "report", "--help")).toBe(tests);

  const run = await help("run", "--help");
  expect(run).toMatch(/^usage: maomao run \[options\] \[<path>\[:<lines>\]\.\.\.\] \[-- <command>\]\n/);
  expect(run).toContain("\nexit status:\n");
  const list = await help("list", "--help");
  expect(list).toMatch(/^usage: maomao list \[options\] /);
  expect(list).not.toContain("--budget");

  const all = await help("--help");
  expect(all).toMatch(/^usage: maomao <command> /);
  for (const command of ["run", "list", "tests", "tests report"]) expect(all).toContain(`\n  ${command} `);
});

test("prints its version", async ({ expect }) => {
  using repo = new Repo({});
  const version = /^version = "(.+)"$/m.exec(fs.readFileSync(path.resolve(import.meta.dirname, "../Cargo.toml"), "utf8"))![1];
  for (const option of ["--version", "-v"]) expect(await repo.run([option])).toEqual({ status: 0, stdout: `${version}\n`, stderr: "" });
});

test.each([
  ["nothing", [], "maomao: expected a command\n"],
  ["a path", ["src/a.ts:3"], "maomao: there is no command src/a.ts:3; to try lines, run maomao run src/a.ts:3\n"],
  ["a commit", ["HEAD"], "maomao: there is no command HEAD; to try lines, run maomao run HEAD\n"],
  ["an option of a command", ["--since", "main"], "maomao: Unknown option '--since'; it can be one of a command, as in maomao run --since\n"],
  ["what was a command", ["report", "log"], "maomao: there is no command report; it is maomao tests report\n"],
])("explains itself when it gets %s in place of a command", async (_, args, message) => {
  using repo = new Repo({});
  const { status, stdout, stderr } = await repo.run(args);
  expect(stderr).toContain(message);
  expect(stderr).toContain("usage: maomao <command> ");
  expect([status, stdout]).toEqual([2, ""]);
});
