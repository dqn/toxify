# karaburi

Find the tests a change adds that pass without the change.

*Karaburi* (空振り) is Japanese for a swing and a miss.

A test written along with a fix can pass for the wrong reason: it never reaches the fixed code, or it
asserts something that was already true. `karaburi` runs the added tests with the change and with its
source files reverted, and lists the ones that pass both times.

This is a prototype. It supports Vitest only and is not published. From a checkout of this repository,
`cargo install --path .` installs it.

## Usage

Run it in the package that has the tests, with the change committed. It needs Git, Node, and the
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
| ? | `inconclusive` | not judged: it did not run without the change, or fails only sometimes then |
| ! | `broken` | fails with the change too |
| - | `skipped` | is skipped with the change |

A test that uses `expectTypeOf`, `assertType`, or `@ts-expect-error` is also `✓` when it has a type
error only without the change.

A `✗` is a question, not always a defect: a test can pin behavior that the change is meant to keep.
Only its author can tell the two apart, so do not make a run that has to pass out of this.

A test from before the change is judged too, and marked `(edited)`, when the change edits it or when it
fails without the change. One that passes without the change does not change the exit status.

Added tests in an `e2e` directory run only with `--e2e`, since they may act on real services.

Options and exit statuses are in `karaburi --help`.

### What gets reverted

Every changed file, except tests, test helpers and fixtures, Markdown, dotfiles, `package.json`,
`tsconfig` files, `*.config.*` files in JavaScript or TypeScript, and lockfiles. Each run prints both
lists to stderr. Correct them with `--source <pathspec>` and `--keep <pathspec>`, which count from the
root of the repository.

## Line by line

Reverting the whole change shows that a test notices the change, not that it notices each part of
it. `karaburi lines` removes the lines the change adds to source files one at a time, runs the tests
each time, and lists the lines they pass without. In JavaScript and TypeScript it also changes one part
of a line at a time, such as a condition, an argument, or an `await`.

```sh
karaburi lines                       # with the tests it finds, in Vitest
karaburi lines <commit> -- go test ./...   # with any command, for any language
karaburi lines src/add.ts:2,10-20    # these lines, changed or not
```

```text
 ✗ src/add.ts:2 if (strict && a > 1e15) {
     with `strict && a > 1e15` replaced by `a > 1e15` [21dd7dcc]
     with `>` replaced by `>=` [9dd0d463]
     with `1e15` replaced by `1000000000000001` [519cfad2]
 ✗ src/add.ts:5 if (b > 1e15 && strict) console.log("large"); [dad11d29]
 ✗ src/add.ts:6 return Math.max(a + b, -1e15);
     with `1e15` replaced by `1000000000000001` [f4e4157e]

3 added line(s) tried: 2 needed, 1 not needed for the command to pass
12 change(s) inside a line: 8 noticed, 4 not noticed
```

Here the tests never call `add` with `strict` off, nothing checks line 5, and no test is at either
limit. Not every result is a missing test: a change that leaves the behavior as it was always passes.

It is for use while you work: without a commit or a range, it also tries what you have not committed.
After you change a test, try again only what it is for:

```sh
karaburi lines --list                # what there is to try, with IDs, without running anything
karaburi lines --only 9dd0d463       # one of them, with the tests that fail

# After changing only the tests, what they no longer notice:
karaburi lines --json src/add.ts:1-9 > before.json
karaburi lines --again before.json src/add.ts:1-9

# A change of your own, in any language:
karaburi lines ci.yml:3 --sub 'retries: \d' --to 'retries: 0' -- node check.mjs
```

A run can take minutes. `--budget <seconds>` limits it, and a command that runs only the tests that
matter makes it faster. Use `--jobs 1` when the tests cannot run beside themselves, such as when they
need the same port, or to take less memory. The other options are in `karaburi lines --help`.

## Where it runs

`karaburi` runs the tests in a temporary copy, and never edits your checkout. But the copy links to the
installed packages, and to ignored files and directories that are too large to copy, so a test that
writes to those can write to the ones in your checkout.

What a run keeps for the next one is in `~/Library/Caches/karaburi` on macOS and `~/.cache/karaburi` on
Linux, or in `<dir>/karaburi` with `KARABURI_CACHE=<dir>`. It is safe to delete.

## In a hook or CI

`karaburi` judges commits, so it suits pre-push, not pre-commit. Tests that pin what a change keeps stop
a push as well. Where they are common, run it in the background with `--log <file>` instead, and sum up
what it finds with `karaburi report <file>`.

In GitHub Actions, `--github` also prints a notice at the line of each `✗`. Let the step pass with one,
and fail only when `karaburi` cannot tell:

```yaml
- uses: actions/checkout@v7
  with:
    fetch-depth: 0 # to reach the merge base
# Set up Node, and install the packages and karaburi.
- run: karaburi --github || [ $? -eq 1 ]
```

## Limitations

- An edited test is judged as a whole, so a new assertion in it that proves nothing goes unnoticed next
  to one that fails without the change.
- A test that reads build output instead of the source passes without the change, because nothing is
  rebuilt.
- `*.test-d.ts` files are not run.
- A submodule is an empty directory in the copy, so a test that reads its files fails there.
- The installed packages are the checkout's, whatever the commit's lockfile says.
- `karaburi lines` does not undo what a command other than Vitest writes, so have such a command clean up
  after its tests.
- Not tried on Windows.

## Development

`cargo test` runs the unit tests, and `pnpm test` those and the ones in `test`, which run the program on
small repositories. To run those with another Vitest, install the packages of `package.json` with that
version elsewhere, and name the `node_modules` there in `KARABURI_TEST_MODULES`.
