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
| ? | `inconclusive` | not judged: it did not run without the change, such as when a new test file imports a module the change adds, or it fails only sometimes then |
| ! | `broken` | fails with the change too, or does not run then because a `beforeAll` fails |
| - | `skipped` | is skipped with the change |

A row that the change adds to a table, such as that of a `test.each` or a loop, is an added test too.
A test that was there before is judged as well, and marked `(edited)`, when the change adds a line to
its function, or when it fails without the change. Many edits are not meant to change what a test
shows, so an edited test that passes without the change does not change the exit status.

A test on a line that the change adds was there before when its file had as many tests with its title
before the change, at least. So a test that the change moves, puts into a suite, or makes `async` is an
edited one, and a test that it renames is an added one.

A `✗` is a question, not always a defect: a test can pin behavior that the change is meant to keep, and
in a change with thorough tests most of them do. Only its author can tell the two apart: a test that
is meant to show the change has to fail without it, and one that pins what the change keeps can stay as
it is. There is no comment to allow a test, so do not make a run that has to pass out of this.

A test that passes at runtime still counts as `✓` when it uses `expectTypeOf`, `assertType`, or
`@ts-expect-error` and has a type error only without the change. With no such assertion it is `~`:
the type error can be what the test checks, or only come from calling what the change adds. Each
test is checked with the `tsconfig.json` nearest it, and a test in JavaScript only where that allows
JavaScript. When tsc stops at an error before it checks a file, such as for types that are not
installed, `karaburi` prints that error, and no type error counts.

What fails without the change runs once more that way, since a test can fail for another reason, such
as the time it takes. If it passes then, it is `?`.

A test file from before the change can fail to load without a module that the change adds. It then runs
again with the files that the change adds in place, and what fails is `✓`. What passes there stays `?`,
since it can be a test of those files.

When a change fixes a loop without an end, its tests do not end without it. The run stops once it has
computed far longer than with the change, and the files then run one after another. The tests of a file
that does not end are `?`, since nothing tells which of them it is.

A `?` says nothing about the test. Take `karaburi lines` for the files the change adds.

Added tests in an `e2e` directory run only with `--e2e`, since they may act on real services, and
`karaburi` runs each test two or three times.

A test file that Vitest runs no test of, since its config or the arguments after `--` leave it out, is
named and not judged. That is no failure, since the file can be for another test runner. When
something else keeps Vitest from running any test, the run ends with what went wrong.

To save its start, those runs share one Vitest (Vitest 4 or later). A run that this could mislead has a
new one: when the config or a global setup can load a reverted file, or a plugin gives a reverted file
as it was before.

Options and exit statuses are in `karaburi --help`.

## Line by line

Reverting the whole change shows that a test notices the change, not that it notices each part of
it. `karaburi lines` removes the lines the change adds to source files one at a time, runs a command
each time, and lists the lines the command passes without. In JavaScript and TypeScript it also
changes one part at a time of the lines the command needs, such as a condition, an argument, or an
`await`, and lists the changes the command passes with.

```sh
karaburi lines                       # with the tests it finds, in Vitest
karaburi lines <commit> -- go test ./...
karaburi lines --source .github HEAD -- node --test scripts/workflow.test.js
karaburi lines src/add.ts:2,10-20    # these lines, changed or not
```

Without a command, it runs the tests the change adds or edits, and those that use the changed code
themselves or through one other module, going by the names each module imports. A file in another
language, such as a `.vue` file, counts as using all of what it imports. When those are many, the others
only try what the tests of the change do not notice. Tests that use the code through more modules
seldom notice what those of the change and the nearer ones do not, so they are left out, and the output
says how many there are: `--far` tries what survives with them too. When the change edits no tests, or
you name the lines, the nearer tests alone miss more, so every test that uses the code tries what
survives, without that option too. If no test runs a line, the result says `(no test runs it)`. Tests
that fail without a change are left out, and so are tests in an `e2e` directory, which can act on real
services. Where it cannot tell what uses the code, or the tests cannot try one change after another (see
below), it takes the tests that import the file instead, itself or through other files, and run the
line. That can take minutes, so give it a `--budget`, or name a command.

Unlike `karaburi`, it is for use while you work: without a commit or a range, it also tries what you
have not committed, staged or not. `--since <commit>` takes the merge base with that commit instead
of the default branch. Given lines are those of the file as it is in your checkout. Name the file from
the current directory, or the way a result names it, from the root of the repository.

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
limit.

Removing lines works for any language, since the command decides. Blank lines, comments, and lines a
JavaScript or TypeScript file does not parse without are skipped, and so are lines that Go or Rust
code does not build without, going by the output of `go test` or `cargo`. A line or a change in a
TypeScript file that only the type check notices is not listed. That check covers the file and the
changed files that import it, tests included. It notices the condition of a `?:` when both `true ? a : b`
and `a` alone are wrong, since either can have an error that says nothing of the condition. A line that
the change only moves is marked `(moved)`. A line without which the command does not finish in time
counts as needed. In a JavaScript or TypeScript file that does not parse as it is, only whole lines are
tried, and the run says so. A file with a NUL byte, such as an image, is left out, and so is a file that
is not UTF-8, which the run names.

A comment is what the parser reads as one in JavaScript and TypeScript, with the braces around it in
JSX. In other languages, and in a file that does not parse, it is a line that starts with `//`, or with
`/*` and the lines up to the `*/` (Go, Rust, Java, Kotlin, Swift, C, C++, C#), or with `#` (shell, YAML,
TOML, Python, Ruby, Terraform, a `Dockerfile`, a `Makefile`). Any other comment, such as one in CSS or
SQL, is tried as code is.

These are the changes in JavaScript and TypeScript, one at a time:

| Code | Changed to |
| --- | --- |
| `a > b`, `a >= b`, and the like | the same with, or without, the boundary; `false` and `a != b`, or `true` and `a == b` |
| `a === 1`, `a !== 1`, and the like | `false`, `a <= 1`, and `a >= 1`; `true`, `a < 1`, and `a > 1` |
| another comparison, `!a`, a call of `has`, `includes`, or `test` | `true`, and `false` |
| the condition of an `if` or a `?:` | `true`, and `false` |
| `a && b`, `a \|\| b`, `a ?? b` | `a`, and `b`; as a condition also `false` for `&&` and `true` for `\|\|` |
| `a ?? b`, `a \|\| b` for a default value | `a \|\| b`, `a ?? b` |
| `+`, `-`, `*`, `/`, `%`, `**`, `&`, `\|`, `^`, `<<`, `>>`, `>>>`, the same with `=`, `++`, `--` | its opposite, or a like operator |
| `&&=`, `\|\|=`, `??=` | `=` |
| `a++` where its value is used | `++a` |
| `-a`, `await a` | `a` |
| `"a" + b` | `"a"` |
| `a?.b` | `a.b` |
| `true`, `1`, `1n`, `"a"`, `` `a${b}` ``, `""` | `false`, `2`, `2n`, `""`, ` `` `, `"karaburi"` |
| an argument of a call or a `new` | the next argument of the same syntax kind; the last, the one before it |
| `a.b(c)` | `a` |
| `some`, `startsWith`, `min`, `floor`, `padStart`, `trimStart`, `toUpperCase`, and what is opposite to each | the other one |
| `[a, b]`, `{ a, b }` | `[b]`, and `[a]`; the same for an object |
| `[]`, `[...a]`, `{ ...a }` | `[undefined]`, `a`, `a` |
| `/^a\|b/i` | `/a\|b/i`, `/b/i`, `/^a/i`, and `/^a\|b/` |
| `/[a-z]\d?c*/`, `a.replace(/b/g, c)` | `[^]` for a class, no `?`, `+` for `*`; no `g` |
| what a function returns | `""`, `0`, `[]`, or `true` and `false` by its type, and otherwise `undefined` |
| a statement that takes several lines or shares one | nothing |

What a loop waits for is not settled, and the update of a `for` keeps its operators, as the loop would
not end. A change that another one stands for is left out, such as `===` to `!==` beside `true` and
`false`.

Text for people to read is left alone: the message of a thrown error, and a string that reads as an
English phrase. So are strings that name something, such as the module of an `import`.
The options of an `import()` keep their properties too.

A change can also stop a test from checking a line it leaves as it is. `--around` tries the other
lines of the functions the change adds to as well. The result only counts those and says where they
are; `--json` has them in full.

After you change a test, try again only what it is for. `--list` shows what there is to try without
running anything, and `--only` takes an ID from the list or from a result, which stays the same when
other lines move. It then shows each test that fails, when the command is Vitest:

```sh
karaburi lines --list
karaburi lines --only 9dd0d463 --only 519cfad2
```

```text
 ✓ src/add.ts:2 if (strict && a > 1e15) {
     with `>` replaced by `>=` [9dd0d463]
       src/add.test.ts:9 adds up to the limit: Error: too large
```

When you change the tests alone, such as to fold two into one, keep a result from before and try again
what it noticed. This lists what the tests no longer notice:

```sh
karaburi lines --json src/add.ts:1-9 > before.json
karaburi lines --again before.json src/add.ts:1-9
```

To try changes of your own instead, in any language, give a regular expression, as JavaScript has them,
and what to put in place of its matches:

```sh
karaburi lines ci.yml:3 --sub 'retries: \d' --to 'retries: 0' -- node check.mjs
karaburi lines src/add.ts:1-9 --sub ' && strict' -- vitest run src/add.test.ts   # without it
karaburi lines src/add.ts:1-9 --sub '(\w+), (\w+)' --to '$2, $1' -- vitest run src/add.test.ts
karaburi lines src/add.ts:1-9 --sub-literal 'a[0]' --to 'a[1]' -- vitest run src/add.test.ts
```

Each match is one change. `--sub` can be repeated, and `--to` belongs to the one before it. `^` and
`$` match at each line, and a match can span lines. Apart from `$1`, `$<name>`, `$&`, and `$$`, `--to`
is taken as it is, so write a line break as a line break, not as `\n`.

Vitest (4 or later) stays running, and its tests load once with the code of every change in the file.
Then each test tries the changes that it reaches one after another, and runs once more without the change
after each that it notices. So does what it runs in processes of its own, which `KARABURI_RUN` in their
environment tells the change. A test leaves out a change that gave it the same values as the code without
it, as `n >= 1` does for `n > 1` unless `n` is 1. This is told where the code calls and sets nothing. A
test has to end in three times what it takes without a change and two seconds more, or it notices the
change. When the tests take long, what the type check finds wrong is left out as they go on.

A test that passes with a change can do so for what an earlier one left, such
as in a cache, and code that runs as a module loads has run by then. So what survives counts only after
the test files that reach it load with the change on from the start, in workers of their own. Of the
files that take more than a second, only the one that runs the most of the code does so, without the
longest of its tests that do not reach the change. A file first loads with all of those changes on at
once, and with each one only where that fails or one change hides another. What fails there has to fail
again with all of its tests, since a test can need the ones before it, and with nothing else running,
since a test file can fail for running beside itself. When many do, each file first loads four times at
once without a change, and if that passes, they fail again beside each other.

Tests of a file that imports `child_process` mostly wait for other processes. So many workers share them,
up to the `maxWorkers` of your config: each loads the file with one change on from the start, and runs one
of the tests, or several quick ones. What a test notices there only counts when it also passes without the
change as the only test of its worker, while another worker runs it too. When a test fails that way, as one
does that needs a port or another test before it, the file runs in one worker as above. Meanwhile, the
other test files that use the code run in a second copy, unless there is a `--budget`.

With a change, a process of such a test can go on for good and take more and more memory. So a test that
takes longer than without the change also notices it once its processes take twice the memory and 128 MiB
more, or 512 MiB when it is too quick to tell what they take.

What the tests reach stays for the next run. As long as nothing but test files changes, that leaves out
the test files known to reach none of the changes, and of a file that takes long, the longest of the
tests that reach none. It says how many files it leaves out. This is for the tests that it finds by
itself, not for those of a command. A test that fails without others that were left out runs again with
them. A test file counts as changed with its own text and its snapshots, not with that of another test
file that it reads. A change to the environment counts only in these variables: `NODE_ENV`,
`NODE_OPTIONS`, `CI`, `TZ`, `LANG`, `LC_ALL`, and those whose names start with `VITEST` or `VITE_`. So a
test that another variable turns on or off, such as `DATABASE_URL`, is remembered as it was. To start
anew, delete what the runs keep (see below), which is safe.

Most memory goes to Vitest, its workers, and what the tests start. `--jobs 1` leaves out the second copy,
and a lower `maxWorkers` in your config, or in `VITEST_MAX_WORKERS`, runs fewer tests at once. Both take
less memory and longer.

What needs a run of its own is tried by itself: a change to what the config or a global setup can load,
to what a test runs in a process that does not get its environment, or where the tests use a runner or a
`vm` pool of their own. So is
everything with another command, so name one that runs only the tests that matter.
One that runs no test at all, such as for a mistake in `-t`, is an error when it is Vitest.
Those runs of Vitest go on in two copies at once, or three, when they take long, and any other command
runs in one; `--jobs <n>` changes that. When tests fail only because another copy runs them too, such as
those that need the same port, it goes on with one copy and tries again what seemed to be noticed. It
can miss that when they fail so only in some runs, and run the changed line themselves: use
`--jobs 1` then.

They too use a Vitest that stays running in each copy. What passes there runs once more in a new one when
that could tell more: when the config or a global setup can load the changed file, or as long as
nothing has shown that the running one sees changes to it. At the end the tests that failed have to
pass there without a change; otherwise those changes are tried again, each in a new Vitest.
`--fresh` tries every change by itself, and starts a new Vitest for every run.

The type check takes what the tests pass with all at once, and what it finds wrong needs no more runs. It
keeps one TypeScript running up to version 6, as the one of `karaburi` does.

`--skip <file>:<lines>` leaves lines out. With `--budget <seconds>`, `karaburi lines` stops before
runs that would take longer. For a command it then names the parts to run one after another, such as
`--batch 1/3`. Without one, it keeps the result of the tests the change adds or edits, and says so.

Not every change is a missing test: one that leaves the behavior as it was, such as dropping a check
that only saves time, always passes. `--whole-lines` turns them off. For more kinds of changes, use a
mutation testing tool for your language.

## What gets reverted

Every changed file, except tests, test helpers and fixtures, Markdown, dotfiles, `package.json`,
`pnpm-workspace.yaml`, `tsconfig` files, `*.config.*` files that are JavaScript or TypeScript, and the
lockfiles it knows, such as `pnpm-lock.yaml` and `Cargo.lock`. A setup file of the tests, such as
`vitest.setup.ts`, is a helper too. A `mocks` directory with tests of its own is not a
helper. Each run prints both lists to stderr. Correct them with `--source <pathspec>` and
`--keep <pathspec>`. A pathspec counts from the root of the repository, also when you run `karaburi` in
a package: `--source packages/app/src/test-helpers`.

## Where it runs

`karaburi` checks the commit out into a temporary directory, runs the tests there, and has a process
delete it that goes on for a moment after the result is there. On macOS, it clones the files that your
checkout has as they are in the commit, which is faster and takes no space. It never edits your
checkout. Uncommitted changes take part only in `karaburi lines`, when it is not given a commit. The
copy links to the installed packages, and has copies of everything else Git ignores, such as build
output, so what a test writes there is gone with it. An ignored file or directory of more than 200 MB or
2,000 entries is linked to instead, and each run names those. A link to something of the same
repository, such as one of its packages, points to the copy, so a change to that is reverted too. Files
have the times they have in your checkout, so a test or a tool that compares them with those of build
output finds what it finds there.

What runs in a copy gets a temporary directory of its own in `TMPDIR`, which goes with the copy. So a
test that names its temporary files itself does not get in the way of the same test in another copy.

What a run keeps for the next one is in `~/Library/Caches/karaburi`, or `~/.cache/karaburi` on Linux:
which tests reach which changes, and, for Vitest 5, what it makes of the files that no run changed.
Vitest finds that by the path of a file, so the copies of a repository are in the same places each time.
It is the cache that Vitest has by itself, in a place of its own, so `fsModuleCache: false` in your
config turns it off here too. What is a month old is deleted. `KARABURI_CACHE=<dir>` keeps all of it in
`<dir>/karaburi` instead, and so does `XDG_CACHE_HOME=<dir>` when the first is not set, on macOS too. A
`<dir>` that is not a full path is not used. The `karaburi` directory is safe to delete.

After each run of Vitest, the copy gets back the files it had before: what the tests created is
deleted, and what they changed or deleted is restored, apart from `node_modules`. So what one run
leaves does not decide the next. `karaburi lines` does not do this for another command, which can need
what it built before to be fast, such as `cargo test`: have such a command clean up after its tests.

## In a pre-push hook

Other jobs can run at the same time. With [Lefthook](https://lefthook.dev):

```yaml
pre-push:
  parallel: true
  jobs:
    - name: karaburi
      run: karaburi
```

It does not suit pre-commit, since it judges commits and runs the tests more than once. Tests that pin
what a change keeps stop a push as well, so where they are common, run it before a review instead, or
only record what it finds, behind the push:

```yaml
      run: nohup karaburi --log ~/karaburi.jsonl </dev/null >/dev/null 2>&1 &
```

To see how it does over time, add `--log <file>`. Each run appends a line of JSON with the verdicts on
the added tests, the time it took, and why a test is `inconclusive`. It leaves out the messages of
failed tests. `karaburi report <file>` then lists the tests that turned out to need a change, the ones
that still pass without it, and the time the runs took. A run that is stopped while it writes can leave
a cut line: `report` leaves such lines out, and says which they are.

## In GitHub Actions

`--github`, which `karaburi lines` takes too, also prints a notice for each `✗`. GitHub shows up to ten
for a step, each at its line in the pull request. Since a `✗` is a question, let the step pass with one,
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
- A table row that the change edits, but that keeps its name, counts only when it fails without the
  change.
- A test file that the change renames counts as a new one, so each of its tests is an added one.
- Only the Vitest that the runs share tells which tests a `beforeAll` kept from running when it failed.
  With a new one for each run, as always with Vitest 3, the tests of a `describe` with such a
  `beforeAll` are `-`, and not `!`. When the `beforeAll` is that of the whole file, its tests are `!`,
  also those that were to be skipped anyway.
- A test whose title is computed, such as `test(name, ...)`, is an added one when the change adds the
  line it is declared on. So is each test of one title on such a line when the file has more of them
  than before.
- A test that reads build output instead of the source passes without the change, because nothing is
  rebuilt.
- `*.test-d.ts` files are not run.
- Without the change, a test can leave a process running that the change would have stopped.
  `karaburi` stops what a command leaves. On macOS, it does not find a program of the system, such as
  `/bin/sleep`, that a test started in a group of its own.
- A test that writes to `node_modules`, or to an ignored directory that is too large to copy, can
  write to the one in your checkout.
- A submodule is an empty directory in the copy, and so is another repository inside your checkout,
  unless Git ignores it. A test that reads their files fails there, with the change too.
- The installed packages are the checkout's, whatever the commit's lockfile says. pnpm does not
  reinstall them when a test or command runs a script.
- Not tried on Windows.

## Development

`cargo test` runs the unit tests, and `pnpm test` those and the ones in `test`, which run the program on
small repositories. The `.mjs` files in `src` are part of the program: it has Node run them, to keep
Vitest and TypeScript running, the tests in Vitest to try one change after another, and Vitest to
report what goes wrong apart from the tests.

The repositories get the `node_modules` of this project. To run the tests with another Vitest,
install the packages of `package.json` with that version elsewhere, and name the `node_modules` there
in `KARABURI_TEST_MODULES`. The tests of what only a later Vitest can do fail then.
