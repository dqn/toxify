import { describe, test } from "vitest";
import { Repo } from "./repo.ts";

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
});
