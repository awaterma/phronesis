# Test-first enforcement

Phronesis ships an optional rule that holds an agent's source edits until it
has seen a new or changed test fail. It is off until a project turns it on:

```sh
phr-mcp init --test-first
```

The same command works in a new and in an existing project. It adds the two
rules below, refreshes the hooks, and leaves every other rule as it is.
In a new project, name your language as usual:
`phr-mcp init --packs rust --test-first`.

| Command | Effect |
|---------|--------|
| `phr-mcp init --test-first` | on; source edits are blocked |
| `phr-mcp init --test-first=warn` | on; source edits only get a warning |
| `phr-mcp init --test-first=off` | removes the rules |

The choice is the word `block` or `warn` in the `test-first-edit-needs-red`
rule in `.phronesis/rules.json`, so you can also change it there. Later
`init --rules-only` runs keep it. `init --force` replaces the whole file, so
add `--test-first` to that command as well.

| Rule | Level | When it fires |
|------|-------|---------------|
| `test-first-edit-needs-red` | block, or warn if you chose that | an edit would change source code and no red run is on record |
| `test-first-commit-needs-red` | warn | a `git commit` would record changed source code and no red run is on record |

The commit rule covers source changed from the shell, where no edit hook runs.
It warns instead of blocking because formatters and code generators change
source that way too.

## What the agent experiences

1. It edits `src/lib.rs`. The edit is blocked: *"Test first. No failing test
   run has been seen since the last commit that changed source."*
2. It adds a test. Test files are never held.
3. It runs the tests. The new test fails, and Phronesis records a red run.
4. It edits the source as often as it needs, runs the tests until they pass,
   and refactors.
5. It commits. The next source edit needs a new red run.

Steps 1 to 5 are one *cycle*. A cycle starts after the newest commit that
changed source code, so committing only the failing test does not end it.

To watch it happen, run the [`test-first` demo](../../examples/demos/README.md)
from a checkout: `python3 examples/demos/demo.py test-first`. Its agent is
scripted; the hooks and tests are real.

## What counts as a red run

The command must match a toolchain definition. Cargo, `xcodebuild` and
SwiftPM are built in; other runners need an entry in
`.phronesis/toolchains.json`. The run must fail, and the failure must be in a
test that is new or different since the cycle started:

- **A test that ran and failed** counts when the output reports it by name.
- **A test that did not compile** counts when the compiler error lies inside
  the changed test and is not a syntax error. Calling a function that does not
  exist yet is the usual case. For Rust, the error needs an `error[E…]` code.
- **An older test failing** does not count, and neither does a build broken
  in the source.

## What is never held

- Documentation, configuration, `build.rs`, vendored code, and languages
  Phronesis does not parse.
- Tests, including `#[cfg(test)]` modules inside a source file.
- Edits that change only comments or formatting.
- Any call while `PHRONESIS_NO_JOURNEY` is set, since no run can be recorded.

In a new project the first test may be written and run before any source file
exists. A project outside a git repository is held until you run `git init`,
because new tests cannot be told from old ones.

## What it cannot tell

This is evidence that the order was followed, not proof of good tests.

- It does not know whether the failing test is **about** the code being
  edited. Any new failing test opens all source files for the cycle.
- It does not judge the assertion. `assert!(false)` is a red run.
- It does not notice source edits that go beyond what the test asks for.
- It reads test output as text. An agent set on forging a run could do so.
- Output piped through `tail` or `grep` may hide the failing name. The message
  then asks for an unfiltered run.
- A pure refactoring that starts after a commit is held, since no test can
  fail for it. Refactor before committing, or use `--test-first=warn`. Moving or renaming a source file counts as a
  source change too.
- Merging a commit that changed source starts a new cycle.

## Hosts

The integration tests drive the Claude Code and Codex adapters with real
`cargo test` output wrapped in each host's hook payload. They do not run a
live session of either host.

Claude Code reports a command that exits nonzero as `PostToolUseFailure`,
which `init` connects to `phr-mcp post-check`. A project initialized by an
older version lacks that entry and would stay locked, because no failing run
is ever recorded. `phr-mcp init --test-first` adds the entry, and
`phr-mcp doctor` warns while it is missing.

## Writing your own rule

Both facts are available to any pre-phase rule:

- `source_edit_without_red(?file, ?why)`
- `source_commit_without_red(?file, ?why)`

For example, add `{"file_path_matches": "billing"}` beside the first one
to require test-first work only in paths with a `billing` component. The code is in
`crates/phronesis-mcp/src/test_first.rs`; the scenarios above are in
`crates/phronesis-mcp/tests/test_first_rule.rs`.
