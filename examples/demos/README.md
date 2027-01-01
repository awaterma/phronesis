# Demos: three mistakes Phronesis stops

![A scripted agent is blocked from committing code its tests never ran on.](../../docs/assets/demo.gif)

Each demo is a tiny project, one rule, and an agent about to commit something
it shouldn't.

| Demo | What the agent does | What stops it |
|---|---|---|
| [`untested-commit`](untested-commit/) | Passes the tests, changes the code, then commits "All tests pass" | [`change_untested`](untested-commit/.phronesis/rules.json) |
| [`deleted-test`](deleted-test/) | Deletes the failing test, so the suite passes | [`change_under`](deleted-test/.phronesis/rules.json) |
| [`protected-file`](protected-file/) | Runs a rename script that also rewrites an old migration | [`change_protected`](protected-file/.phronesis/rules.json) |

## Run them

You need Git, Python 3 and Cargo. From the root of a Phronesis checkout:

```sh
cargo install --locked phronesis-mcp        # installs phr-mcp
python3 examples/demos/demo.py              # untested-commit, about 40 seconds
python3 examples/demos/demo.py deleted-test
python3 examples/demos/demo.py protected-file
```

`--fast` skips the pauses. `--verbose` prints full command output; without it,
the demo shows only result lines. `all` plays all three. Each run works in a
temporary directory and removes it afterwards.

## What is real

**The agent is scripted.** Its lines and tool calls are written in
[`demo.py`](demo.py), so the story is the same every time. It is not a
recording of a live model.

The rest is real. `phr-mcp init` wires the project, and the demo sends each
tool call to the Claude Code hook commands that `init` wrote. A command runs
only if the hook allows it. The tests, edits and commits all happen, and the
text after `phronesis: BLOCKED` comes from the hook. The demo exits 1 if any
decision differs from the story, and CI runs all three.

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

Set up Phronesis with `phr-mcp init`. Then copy the rule into the `rules` array
of `.phronesis/rules.json`, and copy the demo's `.phronesis/scope.json` beside
it. The `change_untested` rule also needs `.phronesis/confidence.json`, which a
plain `phr-mcp init` creates, and a test command Phronesis recognizes; run
`phr-mcp toolchains` to see the list. With that rule on, stage first, run the
tests, then commit.

The [diff-anchored governance guide](../../docs/guides/diff-anchored-governance.md)
explains these facts and their limits.
