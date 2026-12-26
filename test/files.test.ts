import { expect, test } from "vitest";
import { fileKind } from "../src/files.ts";

test.each([
  ["src/a.ts", "source"],
  ["packages/x/src/schema.json", "source"],
  ["src/commands/test.ts", "source"],
  ["src/latest/fixture-loader.ts", "source"],
  ["src/a.test.ts", "test"],
  ["src/a.spec.tsx", "test"],
  ["test/a.test.mjs", "test"],
  ["src/a.test-d.ts", "support"],
  ["test/repo.ts", "support"],
  ["src/test-helpers.ts", "support"],
  ["src/test-helpers/client.ts", "support"],
  ["src/__test_fixtures__/a.ts", "support"],
  ["src/__mocks__/fs.ts", "support"],
  ["src/__snapshots__/a.test.ts.snap", "support"],
  ["package.json", "other"],
  ["pnpm-lock.yaml", "other"],
  ["vitest.config.ts", "other"],
  ["tsconfig.build.json", "other"],
  ["docs/guide.md", "other"],
  [".github/workflows/ci.yml", "other"],
])("%s is %s", (name, kind) => {
  expect(fileKind(name)).toBe(kind);
});
