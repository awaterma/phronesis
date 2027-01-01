# Demos: seven mistakes Phronesis catches

![A scripted agent is blocked from committing code its tests never ran on.](../../docs/assets/demo.gif)

Each demo is a tiny project, a rule, and an agent about to do something it
shouldn't.

| Demo | What the agent does | What catches it |
|---|---|---|
| [`untested-commit`](untested-commit/) | Passes the tests, changes the code, then commits "All tests pass", twice | [`change_untested`](untested-commit/.phronesis/rules.json) |
| [`deleted-test`](deleted-test/) | Deletes the failing test, so the suite passes | [`change_under`](deleted-test/.phronesis/rules.json) |
| [`protected-file`](protected-file/) | Runs a rename script that also rewrites an old migration | [`change_protected`](protected-file/.phronesis/rules.json) |
| [`test-first`](test-first/) | Writes code before any test has failed | The optional [test-first rule](../../docs/guides/test-first.md) |
| [`untested-risk`](untested-risk/) | Swaps a blocked `.unwrap()` for an `.expect()` that no test reaches | `enforce-no-unwrap-in-src` blocks, then `warn-untested-risky-call` warns (`rust` pack) |
| [`import-cycle`](import-cycle/) | Makes two files depend on each other with one harmless-looking edit | `warn-import-cycle` warns (`rust` pack) |
| [`rule-change`](rule-change/) | Edits the rule that blocked it, three different ways | The `guard` pack |

## Run them

You need Git, Python 3 and Cargo, plus Clippy for `import-cycle`. From the root of a Phronesis checkout:

```sh
cargo install --locked phronesis-mcp        # installs phr-mcp, 0.45.0 or newer
python3 examples/demos/demo.py              # untested-commit, about 40 seconds
python3 examples/demos/demo.py deleted-test
python3 examples/demos/demo.py protected-file
python3 examples/demos/demo.py test-first
python3 examples/demos/demo.py untested-risk
python3 examples/demos/demo.py import-cycle
python3 examples/demos/demo.py rule-change
```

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
sentence. `all` plays all seven. Each run works in a temporary directory and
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
The demo exits 1 if any decision differs from the story, and CI runs all seven.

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
the rule. The next tool call is then blocked, and so is every one after it,
until the file is restored or accepted with `phr-mcp seal reset`.

So the guard pack catches a careless agent, not a determined one. It cannot undo
the change or stop whatever else the script did, and a script can run
`phr-mcp seal reset` itself. The
[guide](../../docs/guides/diff-anchored-governance.md) lists the limits. `rules.json` is tracked in this demo so that it can be
restored from Git. By default, `phr-mcp init` ignores it.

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

For `untested-risk` and `import-cycle`, run `phr-mcp init --packs rust`; for
`rule-change`, `--packs rust,guard`.

For the others, set up Phronesis with `phr-mcp init`. Then copy the rule into the `rules` array
of `.phronesis/rules.json`, and copy the demo's `.phronesis/scope.json` beside
it. The `change_untested` rule also needs `.phronesis/confidence.json`, which a
plain `phr-mcp init` creates, and a test command Phronesis recognizes; run
`phr-mcp toolchains` to see the list. With that rule on, stage first, run the
tests, then commit.

The [diff-anchored governance guide](../../docs/guides/diff-anchored-governance.md)
explains these facts and their limits.
