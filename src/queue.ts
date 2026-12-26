/** Things to do, where doing one can add others. */
export class Queue<T> {
  #items: T[];
  /** How many were taken and are not done. */
  #open = 0;
  #isStopped = false;
  #waiting: (() => void)[] = [];

  constructor(items: T[]) {
    this.#items = [...items];
  }

  /** The next one, or undefined when all are done. It waits while one that is not done can add others. */
  async take(): Promise<T | undefined> {
    while (!this.#isStopped && this.#items.length === 0 && this.#open > 0) await new Promise<void>((resolve) => this.#waiting.push(resolve));
    if (this.#isStopped || this.#items.length === 0) return undefined;
    this.#open++;
    return this.#items.shift();
  }

  done(more: T[]): void {
    this.#items.push(...more);
    this.#open--;
    this.#wake();
  }

  /** Give out nothing more, although some are not done. */
  stop(): void {
    this.#isStopped = true;
    this.#wake();
  }

  #wake(): void {
    for (const resolve of this.#waiting.splice(0)) resolve();
  }
}
