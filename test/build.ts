import { execFileSync } from "node:child_process";
import path from "node:path";

/** The tests run the program itself. */
export default function build(): void {
  execFileSync("cargo", ["build", "--release", "--quiet"], { cwd: path.resolve(import.meta.dirname, ".."), stdio: "inherit" });
}
