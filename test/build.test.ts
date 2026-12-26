import { expect, test } from "vitest";
import { buildError } from "../src/build.ts";

test.each([
  ["go test", "# x [x.test]\n./a.go:6:3: undefined: sum\n./a.go:8:2: undefined: sum\nFAIL\tx [build failed]\nFAIL\n", "./a.go:6:3: undefined: sum"],
  ["go test, for a syntax error", "# x\na.go:3:1: syntax error: unexpected }\nFAIL\tx [setup failed]\nFAIL\n", "a.go:3:1: syntax error: unexpected }"],
  [
    "cargo test",
    "   Compiling x v0.1.0 (/x)\nerror[E0425]: cannot find value `sum` in this scope\n --> src/lib.rs:3:9\n\nerror: could not compile `x` (lib test) due to 1 previous error\n",
    "error[E0425]: cannot find value `sum` in this scope",
  ],
  ["a failed Go test", "--- FAIL: TestAdd (0.00s)\n    a_test.go:7: no\nFAIL\nFAIL\tx\t0.2s\nFAIL\n", undefined],
  ["a failed Rust test", "test adds ... FAILED\n\nerror: test failed, to rerun pass `--lib`\n", undefined],
])("tells whether the code of %s built", (_, output, error) => {
  expect(buildError(output)).toBe(error);
});
