/** A failure to report as one message, for which the command exits with 2. */
export class ExitError extends Error {
  readonly status = 2;
}
