# maomao

English | [日本語](https://github.com/dqn/maomao/blob/main/README.ja.md)

Mutation testing for a whole project, or for the lines you change.

`maomao` removes the lines of your code one at a time, runs the tests each time, and lists the lines they
pass without. In JavaScript and TypeScript it also changes one part of a line at a time, such as a
condition, an argument, or an `await`. What no test notices is where a test is missing.

- **Fastest of the four tools compared**: on all five libraries [measured](#speed), `@dqn/maomao` takes less
  time than `@stryker-mutator/core`, `@mizchi/mutator`, and `mootant`. The tests load once and try one change
  after another, each test only those that it reaches, so most changes need no new start of Vitest.
- **Light on memory**: most runs need one Vitest in one copy of the code, with small heaps.

```sh
npm install --save-dev @dqn/maomao
```

It runs on macOS and Linux, and needs Git and Node. It finds the tests to run with Vitest, or takes any
other command. To run it with `npx`, use `npx @dqn/maomao`: on npm, `maomao` is another package.

## Speed

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/dqn/maomao/main/docs/speed-dark.svg">
  <img src="https://raw.githubusercontent.com/dqn/maomao/main/docs/speed-light.svg" width="720" alt="Bar chart of the seconds in the table below: @dqn/maomao takes the least for each of the five libraries.">
</picture>

Seconds to test the whole `src` of a library without a cache, and in parentheses how many changes that tries:

|  | `@dqn/maomao` | [`@stryker-mutator/core`](https://stryker-mutator.io) | [`@mizchi/mutator`](https://github.com/mizchi/mutator) | [`mootant`](https://github.com/mootantjs/mootant) |
| --- | --- | --- | --- | --- |
| [defu](https://github.com/unjs/defu) | **0.9 s** (108) | 2.7 s (103) | 2.8 s (107) | 3.6 s (59) |
| [scule](https://github.com/unjs/scule) | **2.2 s** (193) | 2.8 s (81) | 5.3 s (154) | 7.9 s (126) |
| [cookie-es](https://github.com/unjs/cookie-es) | **3.6 s** (751) | 9.4 s (725) | 11.4 s (730) | 16.9 s (509) |
| [ufo](https://github.com/unjs/ufo) | **11.0 s** (1,336) | 15.4 s (1,017) | 26.8 s (1,136) | 29.5 s (864) |
| [pathe](https://github.com/unjs/pathe) | **56.5 s** (1,312) | 62.9 s (957) | 63.7 s (1,026) | stopped after 290 s |

Each is the median of three runs with the default options, one tool after another: `maomao run`,
`stryker run` with `@stryker-mutator/vitest-runner` on `src/**/*.ts`, `mutator`, and
`mootant run src --no-cache`, which ran only once on pathe. They ran in January 2027 with `@dqn/maomao` 0.2.1,
`@stryker-mutator/core` 10.3.0, `@mizchi/mutator` 0.5.15, `mootant` 0.7.0, Vitest 5.1.2, and Node 26 on an
Apple M3 Pro with 12 cores. The tools do not make the same changes, so the times compare whole runs, not
single changes. Other projects can turn out otherwise.

## Usage

Run it in the package that has the tests.

```sh
maomao run                         # all source files in the current directory
maomao run src/add.ts lib          # these files and directories
maomao run src/add.ts:2,10-20      # these lines
maomao run --since main            # what you changed since main, committed or not
maomao run --commit <commit>       # one commit, or a range as <base>..<head>
maomao run src -- go test ./...    # with any command, for any language
```

```text
 ✗ src/add.ts:2 if (strict && a > 1e15) {
     with `strict && a > 1e15` replaced by `a > 1e15` [21dd7dcc]
     with `>` replaced by `>=` [9dd0d463]
     with `1e15` replaced by `1000000000000001` [519cfad2]
 ✗ src/add.ts:5 if (b > 1e15 && strict) console.log("large"); [dad11d29]
 ✗ src/add.ts:6 return Math.max(a + b, -1e15);
     with `1e15` replaced by `1000000000000001` [f4e4157e]

3 line(s) tried: 2 needed, 1 not needed for the command to pass
12 change(s) inside a line: 8 noticed, 4 not noticed
```

Here the tests never call `add` with `strict` off, nothing checks line 5, and no test is at either
limit. Not every result is a missing test: a change that leaves the behavior as it was always passes.

After you change a test, try again only what it is for:

```sh
maomao list src/add.ts                   # what there is to try, with IDs, without running anything
maomao run src/add.ts --only 9dd0d463    # one of them, with the tests that fail

# After changing only the tests, what they no longer notice:
maomao run src/add.ts --json > before.json
maomao run src/add.ts --again before.json

# A change of your own, in any language:
maomao run ci.yml:3 --sub 'retries: \d' --to 'retries: 0' -- node check.mjs
```

A run can take minutes. `--budget <seconds>` limits it, and a command that runs only the tests that
matter makes it faster. `--shard 1/3` tries one of three parts, for several machines to share a run. Use
`--concurrency 1` when the tests cannot run beside themselves, such as when they need the same port, or
to take less memory. The other options are in `maomao run --help`.

## Check the added tests

A test written along with a fix can pass for the wrong reason: it never reaches the fixed code, or it
asserts something that was already true. `maomao tests` is a quick check for that: it runs the added
tests with the change and with all of its source files reverted, and lists the ones that pass both times.
It needs Vitest, and judges only what is committed.

```sh
maomao tests                      # what HEAD adds since its merge base with the default branch
maomao tests --since develop      # since its merge base with another one
maomao tests --commit <commit> -- --project unit   # one commit or a range, with arguments for Vitest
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

A `✗` is a question, not always a defect: a test can pin behavior that the change is meant to keep.
Only its author can tell the two apart, so do not make a run that has to pass out of this.

A test that the change edits is judged too, and marked `(edited)`. One that passes without the change
does not change the exit status. Added tests in an `e2e` directory run only with `--e2e`, since they may
act on real services. The other options are in `maomao tests --help`.

## What counts as source

Every file, except tests, test helpers and fixtures, Markdown, dotfiles, `package.json`, `tsconfig` files,
`*.config.*` files in JavaScript or TypeScript, and lockfiles. Correct that with `--source <path>` and
`--exclude <path>`, which count from the current directory, or else from the root of the repository. A file
that you name is always tried.

Without a change to go by, only files in JavaScript and TypeScript count unless you name a command, and
lines that hold only types are left out.

## Where it runs

`maomao` runs the tests in temporary copies, and never edits your checkout. But a copy links to the
installed packages, and to ignored files and directories that are too large to copy, so a test that
writes to those can write to the ones in your checkout.

The same test can run several times at once. Where it fails because of that, such as when it needs a fixed
port, `maomao` runs it alone instead.

What a run keeps for the next one is in `~/Library/Caches/maomao` on macOS and `~/.cache/maomao` on
Linux, or in `<dir>/maomao` with `MAOMAO_CACHE=<dir>`. It is safe to delete.

## In a hook or CI

`maomao tests` is quick enough for a pre-push hook. Tests that pin what a change keeps stop a push as
well. Where they are common, run it in the background with `--log <file>` instead, and sum up what it
finds with `maomao tests report <file>`.

In GitHub Actions, `--github` also prints a notice at the line of each `✗`, for both commands. Let the
step pass with one, and fail only when `maomao` cannot tell:

```yaml
- uses: actions/checkout@v7
  with:
    fetch-depth: 0 # to reach the merge base
# Set up Node, and install the packages.
- run: npx @dqn/maomao tests --github || [ $? -eq 1 ]
```

## Limitations

- `maomao tests` judges an edited test as a whole, so a new assertion in it that proves nothing goes
  unnoticed next to one that fails without the change.
- A test that reads build output instead of the source passes without the change, because nothing is
  rebuilt.
- `*.test-d.ts` files are not run.
- A submodule is an empty directory in the copy, so a test that reads its files fails there.
- The installed packages are the checkout's, whatever the commit's lockfile says.
- `maomao` does not undo what a command other than Vitest writes, so have such a command clean up
  after its tests.

## Development

`cargo test` runs the unit tests, and `pnpm test` those and the ones in `test`, which run the program on
small repositories. To run those with another Vitest, install the packages of `package.json` with that
version elsewhere, and name the `node_modules` there in `MAOMAO_TEST_MODULES`.

The chart above is drawn by `node docs/speed.mjs`, from the numbers in that file.

A tag such as `v0.1.0`, which names the version in `Cargo.toml`, publishes the npm packages.

## License

MIT
