/** A failure to report as one message, for which the command exits with 2. */
export class ExitError extends Error {
  readonly status = 2;
}

/** Tell the person who runs it, apart from the result, which goes to stdout. */
export const log = (message: string) => process.stderr.write(`karaburi: ${message}\n`);
