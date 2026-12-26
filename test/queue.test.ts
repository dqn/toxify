import { expect, test } from "vitest";
import { Queue } from "../src/queue.ts";

test("waits for what one that is not done can add", async () => {
  const queue = new Queue(["a"]);
  expect(await queue.take()).toBe("a");
  const waiting = [queue.take(), queue.take()];
  queue.done(["b"]);
  expect(await waiting[0]).toBe("b");
  queue.done([]);
  expect(await waiting[1]).toBe(undefined);
});

test("gives out nothing more once it is stopped", async () => {
  const queue = new Queue(["a", "b"]);
  await queue.take();
  await queue.take();
  const waiting = queue.take();
  queue.stop();
  expect(await waiting).toBe(undefined);
  queue.done(["c"]);
  expect(await queue.take()).toBe(undefined);
});
