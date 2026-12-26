import { describe, expect, test } from "vitest";
import { batchOf, split } from "../src/batch.ts";

const items = (...runs: number[]) => runs.map((runs, index) => ({ index, runs }));
const batch = (all: { index: number; runs: number }[], k: number, n: number) => batchOf(all, (item) => item.runs, { k, n }).map((item) => item.index);

describe("batchOf", () => {
  test("cuts the items into runs of about the same work, each in one batch", () => {
    const all = items(1, 1, 1, 1, 4, 1, 1, 2);
    expect([1, 2, 3].map((k) => batch(all, k, 3))).toEqual([[0, 1, 2, 3], [4], [5, 6, 7]]);
    expect(batch(all, 1, 1)).toEqual([0, 1, 2, 3, 4, 5, 6, 7]);
  });

  test("holds the same items when each batch is cut again", () => {
    const all = items(3, 1, 4, 1, 5, 9, 2, 6);
    for (const k of [1, 2, 3]) expect([...batch(all, 2 * k - 1, 6), ...batch(all, 2 * k, 6)]).toEqual(batch(all, k, 3));
  });
});

describe("split", () => {
  const runs = (item: { runs: number }) => item.runs;

  test("finds the fewest batches of at most so many runs, and leaves out empty ones", () => {
    expect(split(items(1, 1, 1, 1), runs, { k: 1, n: 1 }, 2)).toEqual(["1/2", "2/2"]);
    expect(split(items(1, 1, 1, 1), runs, { k: 2, n: 2 }, 1)).toEqual(["3/4", "4/4"]);
    expect(split(items(5, 1), runs, { k: 1, n: 1 }, 5)).toEqual(["1/2", "2/2"]);
    expect(split(items(1, 8, 1), runs, { k: 1, n: 1 }, 8)).toEqual(["1/10", "2/10", "10/10"]);
  });

  test("finds none when one item is too much by itself", () => {
    expect(split(items(1, 3), runs, { k: 1, n: 1 }, 2)).toBeUndefined();
  });
});
