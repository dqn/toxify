/** What `go test` and Cargo print when the code does not compile, and how they start an error. */
const FAILURES: [failed: RegExp, error: RegExp][] = [
  [/^FAIL\s+\S+ \[(build|setup) failed\]$/m, /^\S+\.go:\d+:\d+: .+$/m],
  [/^error: could not compile /m, /^error(\[E\d+\])?: .+$/m],
];

/** The first compile error in the output of a command that failed because the code does not build. */
export function buildError(output: string): string | undefined {
  for (const [failed, error] of FAILURES) {
    const found = failed.exec(output);
    if (found) return (error.exec(output) ?? found)[0];
  }
  return undefined;
}
