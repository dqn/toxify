/** The k-th of n parts, counted from 1. */
export type Batch = { k: number; n: number };

/** The items of one batch of about 1/n of the runs. Batch k of n holds batches (k-1)m+1 to km of nm. */
export function batchOf<T>(items: T[], runs: (item: T) => number, { k, n }: Batch): T[] {
  const total = items.reduce((sum, item) => sum + runs(item), 0);
  let before = 0;
  return items.filter((item) => {
    const index = Math.floor((before * n) / total);
    before += runs(item);
    return index === k - 1;
  });
}

/** The fewest batches that cut `batch` into ones of at most `most` runs, or none if an item has more. */
export function split<T>(items: T[], runs: (item: T) => number, { k, n }: Batch, most: number): string[] | undefined {
  if (items.some((item) => runs(item) > most)) return undefined;
  for (let m = 1; ; m++) {
    const parts = Array.from({ length: m }, (_, index) => ({ k: (k - 1) * m + index + 1, n: n * m }))
      .map((part) => ({ name: `${part.k}/${part.n}`, runs: batchOf(items, runs, part).map(runs) }))
      .filter((part) => part.runs.length > 0);
    if (parts.every((part) => part.runs.reduce((a, b) => a + b, 0) <= most)) return parts.map((part) => part.name);
  }
}
