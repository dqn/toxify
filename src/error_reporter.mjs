/** A reporter for Vitest that writes what went wrong apart from the tests to a file beside this one. */
import fs from "node:fs";

const textOf = (value) => (typeof value === "string" ? value : (JSON.stringify(value) ?? String(value)));
const found = new Set();

function write(errors = []) {
  for (const error of errors) found.add(textOf(error?.message ?? error));
  fs.writeFileSync(new URL("karaburi-errors.json", import.meta.url), JSON.stringify([...found]));
}

export default class {
  // Before Vitest 5, what a global setup throws ends the run without a word to the reporters, and Vitest prints it.
  onInit = ({ logger }) => {
    const print = logger?.printError;
    if (typeof print !== "function") return;
    logger.printError = (error, options) => {
      if (options?.type === "Unhandled Error") write([error]);
      return print.call(logger, error, options);
    };
  };
  onTestRunEnd = (_modules, errors) => write(errors);
  // Before Vitest 4.
  onFinished = (_files, errors) => write(errors);
}
