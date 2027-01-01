/** A reporter for Vitest that writes what went wrong apart from the tests to a file beside this one. */
import fs from "node:fs";

const textOf = (value) => (typeof value === "string" ? value : (JSON.stringify(value) ?? String(value)));
const write = (errors = []) => fs.writeFileSync(new URL("karaburi-errors.json", import.meta.url), JSON.stringify(errors.map((error) => textOf(error?.message ?? error))));

export default class {
  onTestRunEnd = (_modules, errors) => write(errors);
  // Before Vitest 4.
  onFinished = (_files, errors) => write(errors);
}
