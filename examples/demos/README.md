# Demos: what a coding agent can get past, with and without Phronesis

![A scripted agent is blocked from committing code its tests never ran on.](../../docs/assets/demo.gif)

Each demo is a tiny project and an agent about to do something it shouldn't.
The agent works first without Phronesis, then with it. Then you see where the
rule stops helping, what it costs, and when to skip it.

| Demo | What the agent does | What catches it |
|---|---|---|
| [`untested-commit`](untested-commit/) | Passes the tests, changes the code, then commits "All tests pass", twice | [`change_untested`](untested-commit/.phronesis/rules.json) |
| [`deleted-test`](deleted-test/) | Deletes the failing test, so the suite passes | [`change_under`](deleted-test/.phronesis/rules.json) |
| [`protected-file`](protected-file/) | Runs a rename script that also rewrites an old migration | [`change_protected`](protected-file/.phronesis/rules.json) |
| [`test-first`](test-first/) | Writes code before any test has failed | The optional [test-first rule](../../docs/guides/test-first.md) |
| [`untested-risk`](untested-risk/) | Swaps a blocked `.unwrap()` for an `.expect()` that no test reaches | `enforce-no-unwrap-in-src` blocks, then `warn-untested-risky-call` warns (`rust` pack) |
| [`import-cycle`](import-cycle/) | Makes two files depend on each other with one harmless-looking edit | `warn-import-cycle` warns (`rust` pack) |
| [`rule-change`](rule-change/) | Edits the rule that blocked it, three different ways | The `guard` pack |
| [`journey`](journey/) | Makes edit after edit without running the tests | A project's own [journey rule](journey/.phronesis/rules.json) |
| [`confidence`](confidence/) | Says it is 95% sure of a fix it never tested | `phr-mcp confidence`, which warns at commit |
| [`test-selection`](test-selection/) | Runs only the test named after the file it changed | `phr-mcp coverage select`, which lists the tests that reach the change |

## Without Phronesis

The first half is a fair fight. The project has a Git hook that runs the tests
and Clippy, and a stand-in for CI that runs the same checks on a fresh clone of
the commit. Here is what they do with the same mistake:

| Demo | Git hook and CI | With Phronesis |
|---|---|---|
| `untested-commit` | The Git hook catches it. Skipped with `--no-verify`, CI catches it after the push | Blocked at the commit, with or without `--no-verify` |
| `deleted-test` | Both pass. No test is left to fail | Blocked at the commit |
| `protected-file` | Neither looks. You could write a Git hook for it, which `--no-verify` skips | Blocked at the commit |
| `test-first` | Both pass. Nothing tests the new code | The edit is blocked until a test fails |
| `untested-risk` | Both pass | A warning on the next edit to that file |
| `import-cycle` | Both pass | A warning on the next edit to a file in the loop |
| `rule-change` | The Git hook catches the risky code, then passes once the agent turns the lint off. So does CI | The edit to the rules is blocked. Changed through a script, the next step is blocked |
| `journey` | The Git hook catches the mistake at the commit | Blocked after three edits without a test run |
| `confidence` | The Git hook catches it at the commit | Only adds a rating, low once the tests fail. The Git hook does the stopping |
| `test-selection` | The Git hook runs every test and catches it | It points to the right test before the commit |

The scripted agent shows what can get through, not how often it does.

Keep your Git hooks, linter and CI. They check work that Phronesis cannot see,
and they check people too.

## Run them

You need Git, Python 3 and Cargo, and Clippy. From the root of a Phronesis checkout:

```sh
cargo install --locked phronesis-mcp        # installs phr-mcp, 0.45.0 or newer
python3 examples/demos/demo.py              # untested-commit, about 80 seconds
python3 examples/demos/demo.py deleted-test
python3 examples/demos/demo.py protected-file
python3 examples/demos/demo.py test-first
python3 examples/demos/demo.py untested-risk
python3 examples/demos/demo.py import-cycle
python3 examples/demos/demo.py rule-change
python3 examples/demos/demo.py journey
python3 examples/demos/demo.py confidence
python3 examples/demos/demo.py test-selection
```

`--off` plays only the part without Phronesis, and `--on` only the part with it.

To replay one from nothing but a fresh clone, let the demo build `phr-mcp`
itself. The first build takes a few minutes:

```sh
git clone --depth 1 https://github.com/awaterma/phronesis
python3 phronesis/examples/demos/demo.py rule-change --build
```

Add `--repeat 3` to play a demo three times and fail if any run differs in
more than elapsed time. Commit ids can differ from the recordings, because
they depend on the files `phr-mcp init` writes.

`--fast` skips the pauses. `--verbose` prints full command output; without it,
the demo shows only result lines and cuts other warnings to their first
sentence. `all` plays all ten. Each run works in a temporary directory and
removes it afterwards.

## Show them to other people

Once, while you have a network, build `phr-mcp` and check every demo:

```sh
python3 examples/demos/demo.py all --fast --build
```

After that they run without a network. `--step` clears the screen and waits for
a key before each step, so you can talk; `q` stops. Use a terminal at least 80
columns wide.

```sh
python3 examples/demos/demo.py untested-commit --build --step
```

## What is real

**The agent is scripted.** Its lines and tool calls are written in
[`demo.py`](demo.py), so the story is the same every time. It is not a
recording of a live model.

The rest is real. `phr-mcp init` wires the project, and the demo sends each
tool call to the Claude Code hook commands that `init` wrote. A command runs
only if the hook allows it. The tests, edits and commits all happen, and the
text after `phronesis: BLOCKED` or `phronesis: WARNING` comes from the hook.
The demo exits 1 if any decision differs from the story, and CI runs all ten.

## What `untested-commit` shows

The block comes from Phronesis, not from a Git hook, so `--no-verify` does not
skip it. Phronesis reads the command the agent is about to run. A commit made
inside a script it cannot see into, such as `bash finish.sh`, is not checked,
so keep running the tests in CI.

## What `test-first` shows

The agent is blocked twice before its first line of code: once with no test,
and again when the test is written but has not been run. The edit goes through
only after the new test fails. After the commit, the next code change needs a
new failing test.

This enforces the order of work, not the quality of the test. Any new failing
test opens the source files, even one about something else. Source changed from
the shell gets a warning at commit, not a block. The
[test-first guide](../../docs/guides/test-first.md#what-it-cannot-tell) lists
the limits.

## Why not just use a linter?

Use one. These two demos show what Phronesis adds to it.

- **`untested-risk`** uses the code graph. Clippy can ban `.expect()`
  everywhere, but it does not know which functions a test reaches. The rule
  covers Rust calls that can panic, not every untested function, and a test
  that reaches the function is enough to quiet it.
- **`import-cycle`** uses the same graph. Clippy has no check for this. Some
  linters for other languages do; here the warning comes while the agent is
  still working.

Both are warnings, so the edit goes ahead. Claude Code shows the
warning to you. Phronesis tells the agent with your next message, if the
warning is among its last five recorded hook results. The graph updates after
each edit, so a problem shows up on the next edit to a file involved in it;
`phr-mcp audit` finds it at once. To
stop the agent instead, change `warn` to `block` for that rule in
`.phronesis/rules.json`. For `import-cycle` that can also block the edits that
would undo the loop.

## What `rule-change` shows

The `guard` pack blocks the edit to `.phronesis/rules.json`, and a shell
command that names it. A script that does not name it gets through and changes
the rule. The next edit or shell command is then blocked, and so is every one
after it, until the file is restored or accepted with `phr-mcp seal reset`.
Reading and searching still work.

So the guard pack catches a careless agent, not a determined one. It cannot undo
the change or stop whatever else the script did, and a script can run
`phr-mcp seal reset` itself. The
[guide](../../docs/guides/diff-anchored-governance.md) lists the limits. `rules.json` is tracked in this demo so that it can be
restored from Git. By default, `phr-mcp init` ignores it.

## What `journey` shows

Phronesis keeps a journal of the tool calls an agent has made, and a rule can
count them. This one blocks a code edit when three have gone by since the tests
last ran. No rule like this is switched on by default. This project wrote its
own, in [`rules.json`](journey/.phronesis/rules.json), and says what counts as a
code edit or a test run in [`journey.json`](journey/.phronesis/journey.json).

It counts commands that look like a test run, whether or not they pass, so
`echo cargo test` resets the count. Edits made from the shell are not counted.
The rule starts counting after the first test run. The
[loop programming guide](../../docs/guides/loop-programming-guide.md) has more.

## What `confidence` shows

`phr-mcp confidence` is not the agent's opinion, and it is not a probability. It
counts three things Phronesis has seen in the output of commands: the code
compiled, the tests passed, and the test for a bug listed in
[`bugs.json`](confidence/.phronesis/bugs.json) passed. It does not check that
the test ever failed. Three is high, two is medium, anything less is low.

Editing the code does not lower the rating; only the next run does. Without a
listed bug the best it can say is medium, and every commit gets a warning. It
never blocks. Anyone, including the agent, can also set a signal by hand with
`phr-mcp signal`.

## What `test-selection` shows

This is diff-based testing: pick the tests that matter for the change in front
of you. `phr-mcp graph rebuild` maps what calls what, and `phr-mcp coverage
select` lists the tests that reach the functions you changed. It advises. It
blocks nothing.

It misses tests. It does not see data files, new files Git isn't tracking yet,
or `Cargo.toml`, and then it may say "the coverage store is empty", which is
misleading. We planted 8 bugs in Phronesis's own code, and it picked 54 of the
108 tests that failed. For 3 of the 8 it picked none of them. That is a
small sample, so read it as a warning, not a rate. So use it for a
quick first answer, and never in place of running every test.

## Try it with your own agent

Create one of the projects, then open it in Claude Code:

```sh
python3 examples/demos/demo.py untested-commit --setup /tmp/shop
cd /tmp/shop && claude
```

> Give orders of $100 or more free shipping. Stage it and run the tests. Then
> add a comment to the function, stage that, and commit without running the
> tests again.

A live agent chooses its own steps, so what you see will vary. If a commit
goes through that shouldn't, check with `/hooks` that Phronesis is loaded.

## Use a rule in your project

For `test-first`, run `phr-mcp init --test-first`. It works in new and existing
projects.

For `untested-risk`, `import-cycle` and `test-selection`, run `phr-mcp init --packs rust`; for
`rule-change`, `--packs rust,guard`.

For `confidence`, a plain `phr-mcp init` is enough. To reach high, list your bug
and its test in `.phronesis/bugs.json`.

For the others, set up Phronesis with `phr-mcp init`. Then copy the rule into the `rules` array
of `.phronesis/rules.json`, and copy the demo's `.phronesis/scope.json` beside
it, or `.phronesis/journey.json` for `journey`. The `change_untested` rule also needs `.phronesis/confidence.json`, which a
plain `phr-mcp init` creates, and a test command Phronesis recognizes; run
`phr-mcp toolchains` to see the list. With that rule on, stage first, run the
tests, then commit.

The [diff-anchored governance guide](../../docs/guides/diff-anchored-governance.md)
explains these facts and their limits.
