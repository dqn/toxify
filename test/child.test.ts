import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { describe, test } from "vitest";
import { Runner } from "../src/child.ts";

const answers = (body: string) => `process.on("message", (message) => { ${body} });\n`;

async function ask(body: string, limits: { timeoutMs?: number; cpuMs?: number }): Promise<{ reply: unknown; took: number }> {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "karaburi-child-"));
  try {
    fs.writeFileSync(path.join(dir, "a.mjs"), answers(body));
    const started = new Runner().start(process.execPath, ["a.mjs"], dir, {});
    const since = Date.now();
    const reply = await started.ask({ a: 1 }, limits);
    const took = Date.now() - since;
    await started.stop();
    return { reply, took };
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

describe.concurrent("a program that stays", () => {
  test("answers", async ({ expect }) => {
    expect((await ask("process.send({ b: message.a });", { timeoutMs: 60_000, cpuMs: 60_000 })).reply).toEqual({ b: 1 });
  });

  test("ends when it computes for longer than it may, before the time is over", async ({ expect }) => {
    const { reply, took } = await ask("while (true) {}", { timeoutMs: 50_000, cpuMs: 300 });
    expect(reply).toBe("timeout");
    expect(took).toBeLessThan(40_000);
  });

  test("counts what the processes it starts compute", async ({ expect }) => {
    const { took } = await ask('process.getBuiltinModule("child_process").spawn(process.execPath, ["-e", "while (true) {}"]);', { timeoutMs: 50_000, cpuMs: 300 });
    expect(took).toBeLessThan(40_000);
  });

  test("may wait for as long as the time allows", async ({ expect }) => {
    const { reply, took } = await ask("setTimeout(() => {}, 60_000);", { timeoutMs: 4000, cpuMs: 300 });
    expect(reply).toBe("timeout");
    expect(took).toBeGreaterThan(3900);
  });
});
