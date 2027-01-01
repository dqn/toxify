import fs from "node:fs";
import path from "node:path";
import { describe, test } from "vitest";
import { Repo } from "./repo.ts";

const IMPORTS = `import { expect, test } from "vitest";\nimport { add } from "./add.ts";\n`;
const OLD_TEST = `test("adds", () => {\n  expect(add(1, 2)).toBe(3);\n});\n`;
const base = {
  "src/add.ts": "export const add = (a: number, b: number) => a + b;\n",
  "src/add.test.ts": IMPORTS + OLD_TEST,
};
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

describe.concurrent("karaburi report", () => {
  test("prints the help of each command for --help and -h", async ({ expect }) => {
    using repo = new Repo({});
    const help = async (...args: string[]) => {
      const { status, stdout, stderr } = await repo.run(args);
      expect([args, status, stderr]).toEqual([args, 0, ""]);
      return stdout;
    };
    const added = await help("--help");
    expect(added).toMatch(/^usage: karaburi \[options\] .*\n {7}karaburi lines \[options\] .*\n {7}karaburi report <log> /);
    expect(added).toContain("\nexit status:\n");
    expect(await help("-h")).toBe(added);

    const lines = await help("lines", "--help");
    expect(lines).toMatch(/^usage: karaburi lines \[options\] /);
    expect(lines).toContain("\nexit status:\n");
    expect(await help("lines", "-h")).toBe(lines);

    expect(await help("report", "--help")).toBe(added);
    expect(await help("report", "-h")).toBe(added);
  });

  test("explains wrong arguments", async ({ expect }) => {
    using repo = new Repo({});
    repo.write({ "a.jsonl": "", "b.jsonl": "", "--odd.jsonl": "" });
    const one = "report takes the file that --log wrote";
    for (const [args, message] of [
      [["--nope", "a.jsonl"], "Unknown option '--nope'."],
      [["--json", "a.jsonl"], "Unknown option '--json'."],
      [["--odd.jsonl"], "Unknown option '--odd.jsonl'."],
      [[], one],
      [["a.jsonl", "b.jsonl"], one],
      [["a.jsonl", "--", "b.jsonl"], one],
    ] as const) {
      const { status, stdout, stderr } = await repo.start(["report", ...args]).result;
      expect(stderr, args.join(" ")).toMatch(/^karaburi: .*\n\nusage: karaburi /);
      expect(stderr).toContain(`karaburi: ${message}`);
      expect([stdout, status]).toEqual(["", 2]);
    }
    const missing = await repo.run(["report", "missing.jsonl"]);
    expect(missing.stderr).toMatch(/^karaburi: cannot read missing\.jsonl: .*\n$/);
    expect(missing.status).toBe(2);

    expect(await repo.run(["report", "--", "--odd.jsonl"])).toEqual({ status: 0, stdout: NOTHING, stderr: "" });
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

    const { status, stdout, stderr } = await repo.run(["report", "log.jsonl"]);
    expect(stderr).toMatch(
      /^karaburi: left out, not a record that --log wrote: line\(s\) 2, 5, 7, 8 of log\.jsonl \(line 2: EOF while parsing a string at column \d+\)\n$/,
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
    const result = await repo.run(["--json", "HEAD"]);
    expect(JSON.parse(result.stdout)).toMatchObject({ tests: [] });
    repo.write({ "result.json": result.stdout, "empty.jsonl": "", "blank.jsonl": "\n\n" });

    const { status, stdout, stderr } = await repo.run(["report", "result.json"]);
    expect(stderr).toBe("karaburi: result.json is not a log that --log wrote: line 1: EOF while parsing an object at column 1\n");
    expect([stdout, status]).toEqual(["", 2]);

    for (const file of ["empty.jsonl", "blank.jsonl"]) {
      expect(await repo.run(["report", file]), file).toEqual({ status: 0, stdout: NOTHING, stderr: "" });
    }
  });
});
