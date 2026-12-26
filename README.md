# karaburi

Find the tests a change adds that pass without the change.

*Karaburi* (空振り) is Japanese for a swing and a miss.

A test written along with a fix can pass for the wrong reason: it never reaches the fixed code, or it
asserts something that was already true. `karaburi` runs the added tests twice, with the change and
with its source files reverted, and lists the ones that pass both times.

This is a prototype. It supports Vitest only and is not published to npm.

## Usage

Run it in the package that has the tests, with the change committed. It needs Git and the
Vitest installed there.

```sh
karaburi                      # what HEAD adds since its merge base with the default branch
karaburi <commit>             # one commit, or a merged pull request by its merge commit
karaburi <base>..<head>       # a range
karaburi <commit> -- --project unit   # pass arguments to Vitest
```

```text
 ✓ src/add.test.ts:6 clamps
     AssertionError: expected -1 to be +0 // Object.is equality
 ✗ src/add.test.ts:9 adds zero
     passes without the change

2 added: 1 fail without the change, 1 pass
```

| Mark | JSON `verdict` | Meaning |
| --- | --- | --- |
| ✓ | `proved` | fails without the change |
| ✗ | `unproved` | passes without the change |
| ~ | `type-only` | passes without the change, but has a type error then |
| = | `ignored` | passes without the change, and a comment says why |
| ? | `inconclusive` | did not run without the change, such as when the file imports a module the change adds |
| ! | `broken` | fails with the change too |
| - | `skipped` | is skipped with the change |

A `✗` is a question, not always a defect: a test can pin behavior that the change is meant to keep.
Say so in a comment above the test, and it no longer fails the run. The reason is required.

```ts
// karaburi-ignore: clamping must keep sums that are not negative
test("adds zero", () => {
  expect(add(0, 0)).toBe(0);
});
```

A test that passes at runtime still counts as `✓` when it uses `expectTypeOf`, `assertType`, or
`@ts-expect-error` and has a type error only without the change. With no such assertion it is `~`:
the type error can be what the test checks, or only come from calling what the change adds.

Added tests in an `e2e` directory run only with `--e2e`, since they may act on real services, and
`karaburi` runs each test twice.

Options and exit statuses are in `karaburi --help`.

## Line by line

Reverting the whole change shows that a test notices the change, not that it notices each part of it.
`karaburi lines` removes the lines the change adds to source files one at a time, runs a command
each time, and lists the lines the command passes without.

```sh
karaburi lines                       # with the tests the change adds or edits, in Vitest
karaburi lines <commit> -- go test ./...
karaburi lines --source .github HEAD -- node --test scripts/workflow.test.js
```

```text
 ✗ src/add.ts:3 if (a > 1e15) throw new Error("too large");

2 added line(s) tried: 1 needed, 1 not needed for the command to pass
```

It works for any language, since the command decides. Blank lines, comments, and lines a JavaScript
or TypeScript file does not parse without are skipped. A line of a TypeScript file that only the type
check needs is not listed. A line without which the command does not finish in time counts as needed.

It only removes whole lines, so it does not tell whether the tests check both sides of a condition.
For that, use a mutation testing tool for your language.

## What gets reverted

Every changed file, except tests, test helpers and fixtures, Markdown, dotfiles, package manifests,
lockfiles, and `tsconfig` and `*.config.*` files. Each run prints both lists to stderr. Correct them
with `--source <pathspec>` and `--keep <pathspec>`.

## Where it runs

`karaburi` checks the commit out into a temporary directory, runs both times there, and deletes it.
It never edits your checkout, and uncommitted changes do not take part. The copy links to the
installed packages and to everything else Git ignores, such as build output. A link to a package of
the same repository points to the copy, so a change to that package is reverted too.

## In a pre-push hook

Other jobs can run at the same time. With [Lefthook](https://lefthook.dev):

```yaml
pre-push:
  parallel: true
  jobs:
    - name: karaburi
      run: karaburi
```

It does not suit pre-commit, since it judges commits and runs the tests twice.

To see how it does over time, add `--log <file>`. Each run appends a line of JSON with the verdicts,
the reasons given in comments, and the time it took, and leaves out the messages of failed tests.
From a checkout of this repository, `node scripts/report.ts <file>` then lists the tests that turned
out to need a change, the ones allowed by a comment, and the time spent waiting.

In CI, fetch enough history to reach the merge base (`fetch-depth: 0` with `actions/checkout`).

## Limitations

- Only tests declared on an added line are judged. A changed assertion in an existing test, or a row
  added to an existing `test.each` table, is not.
- A test that reads build output instead of the source passes without the change, because nothing is
  rebuilt.
- `*.test-d.ts` files are not run.
- A test that writes to an ignored directory, such as `dist`, writes to the one in your checkout.
- The installed packages are the checkout's, whatever the commit's lockfile says. pnpm does not
  reinstall them when a test or command runs a script.
- Not tried on Windows.
