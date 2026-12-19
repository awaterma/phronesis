# Diff-anchored governance

A Phronesis hook judges a tool call by what the call says: the path an
`Edit` names, the text of a shell command. An agent can change files in ways
the call does not show. A shell redirect, a path built at run time, or a
helper script that rewrites another file all leave the hook nothing to match.

Diff-anchored governance adds a second view. When a shell command that may
move `HEAD` (a `git commit`, for example) is about to run, `pre-check` reads
what the working tree actually shows against `HEAD` and asserts facts about
every changed file. Rules can then judge the change however it was made. The
feature is opt-in: a project with no `.phronesis/scope.json` behaves exactly
as before.

The exact fields, facts, messages and file locations are in the
[diff-anchored governance reference](../reference/DIFF-ANCHORED-GOVERNANCE.md).

## At a glance

| Part | What it does | How to turn it on |
|---|---|---|
| The scope file | Declares where the agent may write and what it must not touch; switches the feature on | Create `.phronesis/scope.json` with `"version": 1` |
| Write scope and protected paths | Facts for file-tool writes outside the scope or into protected paths, and for changed files at commit time | `write_scope`, `protected` in the scope file |
| Test evidence | A fact when no passing test run was recorded on exactly the tree being committed | Have `.phronesis/confidence.json`; optionally `test_suite` in the scope file |
| The governance pin | Blocks every tool call when rules, hooks or the scope file change outside Phronesis | `"pin_governance": true` |
| The runtime-state seal | Blocks every tool call when the action log, journey journal or change-set state is changed outside Phronesis | `"seal_state": true` |
| The guard pack | Ready-made rules plus a scope file that protects, pins and seals the governance files | `phr-mcp init --packs guard` |
| Python import reporting | Facts for the modules a Python change newly imports and the import machinery it newly uses | Automatic once the scope file exists |

## The problem, in one example

Suppose a project lets the agent work in `src/app/feature/` and `tests/`, but
not in `src/app/core/`. A rule on the file path catches an `Edit` of
`src/app/core/engine.py`. It does not catch this:

```text
python tests/tool.py
```

The command names no file under `src/app/core/`, so `pre-check` lets it run.
If `tool.py` rewrites `src/app/core/engine.py`, the change is now on disk and
no hook saw it.

With diff-anchored governance, the agent's next `git add -A && git commit`
is judged against the working tree. `git status` shows
`src/app/core/engine.py` as modified, so `pre-check` asserts
`change_outside_scope("src/app/core/engine.py")`, and a rule on that fact
blocks the commit. The project's integration test does exactly this, with
this scope file:

```json
{
  "version": 1,
  "write_scope": ["src/app/feature/**", "tests/**"],
  "protected": ["docs/**"],
  "test_suite": "^python -m pytest -q tests$"
}
```

and this rule:

```json
{ "id": "block-change-outside-scope", "phase": "pre", "priority": 50,
  "when": [ { "bash_command_matches": "git commit" }, { "change_outside_scope": "?p" } ],
  "then": { "block": "outside scope: ?p" } }
```

The commit is refused with `outside scope: src/app/core/engine.py`. The hook
did not need to know how the file changed.

## Do you need it?

It helps when:

- an agent works with a shell, so file changes can happen without a file tool;
- part of the tree is off limits to the agent (generated code, core modules,
  design documents);
- you want a commit to carry evidence that the tests passed on exactly the
  change being committed;
- you want to know when Phronesis's own rules, hook settings or logs were
  changed by something other than Phronesis.

It is not worth it when:

- the project is not a Git work tree (the commit-time facts need `git status`;
  without Git they are not asserted at all);
- you only use file tools and path rules already cover what you care about;
- people edit governance files by hand often and do not want to run
  `phr-mcp seal reset` after each edit (only the pin and the seal cost this;
  the rest of the feature does not).

## Turning it on

### 1. A minimal scope file

Create `.phronesis/scope.json`:

```json
{ "version": 1 }
```

That is enough to switch the feature on. On a shell call that may move
`HEAD`, `pre-check` now asserts `changed_path(rel, kind)` and
`change_under(dir, kind)` for every changed, added or deleted file, runs your
predicate providers over each changed file, and asserts the Python import
facts. Nothing blocks until a rule uses those facts. For example, this rule
refuses a commit that deletes anything under `tests/`:

```json
{ "id": "block-deleted-test", "phase": "pre", "priority": 40,
  "when": [ { "bash_command_matches": "git commit" }, { "change_under": ["tests", "deleted"] } ],
  "then": { "block": "a test file was deleted" } }
```

A scope file that exists but cannot be parsed blocks every tool call until it
is fixed. Unknown fields count as a parse error.

### 2. `write_scope`: where the agent may write

```json
{ "version": 1, "write_scope": ["src/app/feature/**", "tests/**"] }
```

A file-tool write that lands outside these globs asserts
`path_outside_scope(rel)`; at commit time each changed file outside them
asserts `change_outside_scope(rel)`. The path is normalised and symlinks are
resolved first, so `a/b/../../src/app/core/x.py` or a symlink inside the scope
that points outside it is judged where it lands. An empty or missing
`write_scope` means nothing is outside.

### 3. `protected`: what the agent must not touch

```json
{ "version": 1, "protected": ["docs/**"] }
```

The same two moments, with `path_protected(rel)` and `change_protected(rel)`.

### 4. `test_suite`: which test run counts

When `.phronesis/confidence.json` exists (the default `confidence` pack writes
it), `post-check` records each shell call a toolchain definition recognises as
a test run, passing or failing, with a digest of the uncommitted change it ran
on. At commit time, `change_untested` is asserted unless the last recorded run
passed on exactly the same change. Edit one file after the tests pass and the
fact comes back.

`test_suite` is a regular expression for the full suite command:

```json
{ "version": 1, "test_suite": "^python -m pytest -q tests$" }
```

When the last passing run did not match it (one test file, say),
`last_test_partial` is asserted. Without `test_suite`, every recognised run
counts as the suite.

### 5. `pin_governance`: notice changes to the rules themselves

```json
{ "version": 1, "pin_governance": true }
```

At the first hook call, Phronesis records a digest of each governance file:
`.phronesis/rules.json`, `loader.json`, `scope.json`, `journey.json`,
`toolchains.json`, `confidence.json`, every file in `.phronesis/predicates/`,
and `.claude/settings.json` and `.claude/settings.local.json`. If any of
them later changes outside Phronesis, every tool call is blocked until a
person runs `phr-mcp seal reset`. Rule writes through Phronesis's MCP tools
and `add_predicate_provider` re-pin, so they do not trip it.

### 6. `seal_state`: notice changes to Phronesis's own records

```json
{ "version": 1, "seal_state": true }
```

Phronesis keeps its evidence inside the project: the action log, the journey
journal, and `.phronesis/change-set.json` (test evidence and pins). Anything
that can write the project can rewrite those. With the seal on, every
Phronesis process that writes them checks them first against a seal kept
outside the project, and records a new seal when it finishes. A difference is
recorded as tampered, and every tool call is blocked until a person runs
`phr-mcp seal reset`.

Turning the seal on in a project that already has a log blocks the next call
once, because there is state and no seal yet. Run `phr-mcp seal reset` to
accept the current state.

### 7. The guard pack

```sh
phr-mcp init --packs guard
```

`guard` is not part of the default packs. It adds five rules, and writes this
`.phronesis/scope.json` if the project has none:

```json
{
  "version": 1,
  "protected": [".phronesis/**", ".claude/**", ".mcp.json", ".codex/**", ".gemini/**"],
  "pin_governance": true,
  "seal_state": true
}
```

If a scope file already exists, `init` leaves it alone and says that the guard
rules need `protected`, `pin_governance` and `seal_state` set there.

The rules, in plain words:

| Rule | Does |
|---|---|
| `guard-write-governance-file` | Blocks a file-tool write to a protected path. |
| `guard-commit-touches-governance-file` | Blocks a `git commit` when the change to be committed touches a protected path. |
| `guard-shell-write-to-governance` | Blocks a shell command that looks like it writes files (a redirect, `tee`, `cp`, `rm`, `sed -i`, `git checkout`, a Python `open(..., 'w')`, and so on) and also names `.phronesis`, `.claude` or `phr-mcp`. Reading those files, such as `cat .phronesis/rules.json`, is not blocked. |
| `guard-warn-write-outside-project` | Warns on a file-tool write outside the project. |
| `guard-warn-untested-commit` | Warns on a `git commit` when `change_untested` holds. |

The shell rule matches command text, so there are ways around it; the pin and
the seal catch those.

## What you will see

Every message below is printed on standard error. A block exits 2, a warning
exits 1.

A rule on a change-set fact prints that rule's own message, for example
`outside scope: src/app/core/engine.py`. A guard-pack block of a file-tool
write reads:

```text
.phronesis/rules.json is a governance file (`protected` in .phronesis/scope.json). Only a person changes it — propose the change instead of writing it.
```

The reference lists [every guard-pack message](../reference/DIFF-ANCHORED-GOVERNANCE.md#the-guard-pack).

The governance pin, when `.phronesis/rules.json` was rewritten by a script:

```text
phronesis: BLOCKED — pinned governance files changed outside Phronesis: .phronesis/rules.json. A human must review them and run `phr-mcp seal reset` to accept them before any tool call is allowed
```

The runtime-state seal, when the action log was edited:

```text
phronesis: BLOCKED — Phronesis runtime state changed outside Phronesis: .phronesis/log.jsonl (changed). A human must review it and run `phr-mcp seal reset` before any tool call is allowed
```

`post-check` prints the same seal message as a `phronesis: WARNING`, since
the tool has already run.

A broken scope file:

```text
phronesis: BLOCKED — invalid /path/to/project/.phronesis/scope.json: unknown field `oops`, ...
```

## Something is blocked: what to do

The pin and the seal block **every** tool call, not only commits. The agent
cannot clear them, and should not try. A person clears them.

1. Find out what changed. `phr-mcp seal status` prints the seal location and
   each recorded tamper (`tampered: .phronesis/log.jsonl (changed)`), or
   `intact`. It exits 1 when something is recorded. For a pinned file, look
   at the file and its history (`git diff`, `git log`).
2. Decide whether the change is acceptable. Undo it if it is not.
3. Run `phr-mcp seal reset`. It accepts the project as it is now: it re-pins
   the governance files, clears the recorded tamper, and records a new seal.

Run `seal reset` yourself, after looking. Do not wire it into a hook or let
the agent run it: it accepts whatever is there, so running it without looking
defeats the check.

Common causes that are not an attack:

- **A person edited a governance file by hand**, such as `rules.json` or
  `.claude/settings.local.json`. Re-running `phr-mcp init` counts too when it
  changes `rules.json` or the hook settings, since it does not re-pin. Review the edit, then reset.
- **The project was copied, moved or restored from a backup.** The seal is
  filed under the project's path outside the project, so the copy has runtime
  state and no seal. The tamper reads `runtime state with no seal for this
  path (...)`. Reset once in the new location.
- **Sealing was switched on for a project with history.** Same message; reset
  once.
- **You changed or deleted `scope.json`.** The scope file is itself pinned,
  and recorded pins and an existing seal stay in force when it changes or
  disappears. `seal reset` is the one way to accept a changed scope file or
  to switch the pin or the seal off: it drops a pin or removes a seal that the
  scope file no longer asks for, and says so.

If `scope.json` itself does not parse, fix it first: `seal reset` refuses to
run on a scope file it cannot read.

## What it does not do

- **It judges at commit time, not at write time.** A shell change is only
  seen when a command that may move `HEAD` runs. That check is a text match on
  `git` followed by `commit`, `cherry-pick`, `revert`, `merge` or `rebase` in
  the same command; a commit through an alias, a wrapper script, or a tool
  other than the shell is not seen.
- **It only sees what `git status` shows.** Ignored files, and anything under
  `.phronesis/`, are not in the change set. Files over 1 MiB or not valid
  UTF-8 are reported as `change_unreadable` instead of being read.
- **It asserts facts; rules decide.** Apart from the pin, the seal and a
  broken scope file, nothing blocks unless a rule uses the facts. Without the
  guard pack or your own rules, turning it on changes no verdict.
- **The Codex adapter does not run it.** The scope checks, the pin check and
  the commit-time facts run in `phr-mcp pre-check` (and in `claude-hook`,
  which delegates to it). `phr-mcp codex-hook` holds the seal while it runs
  but does not assert these facts or block on a pin or a tampered seal.
- **The pin guards against changes made outside Phronesis.** Rule changes
  through Phronesis's MCP tools (`add_rule`, `remove_rule`, `extract_rules`,
  `save_rules`) and `add_predicate_provider` re-pin and are accepted.
- **The seal is as strong as the place it is kept.** When the agent runs as
  the same OS user as Phronesis, the seal shows tampering that does not also
  find and rewrite the seal. It is not proof against an agent that does.
  Deleting the seal alone is caught, because state with no seal is recorded as
  tampered; deleting the seal and also rewriting the evidence consistently is
  beyond what a same-user seal can show. To close that gap, set
  `PHRONESIS_SEAL_DIR` to a directory the agent cannot write: one owned by
  another user, or a read-only mount.
- **Python import reporting is broad and has a blind spot.** A use of the
  import machinery means the file reaches for it, not that it loads anything
  forbidden. A name assembled at run time and looked up through an object
  Phronesis does not flag, such as `globals()["__buil" + "tins__"]`, is not
  seen.

## Python import reporting

For each changed `.py` file at commit time, Phronesis parses the old (`HEAD`)
and new versions with tree-sitter and asserts:

- `change_imports(rel, module)` for each module the new version imports and
  the old did not. `import a.b` reports `a.b`; `from a import b` reports `a`
  and `a.b`; relative imports keep their dots (`..x`). Because this comes from
  the syntax tree, an import split over lines or hidden behind `if 1:` is
  found, and the word `import` in a comment is not reported.
- `change_dynamic_load(rel, what)` for each use of the import machinery that
  occurs more often in the new version than in the old, such as
  `module:importlib`, `name:exec` or `attr:sys.modules`. One more call to a
  module the file already imported counts.

A rule that refuses a commit importing a private module:

```json
{
  "id": "block-import-of-app-secret",
  "phase": "pre",
  "priority": 40,
  "when": [
    { "bash_command_matches": "git commit" },
    { "change_imports": ["?f", "app.secret"] }
  ],
  "then": { "block": "?f imports app.secret" }
}
```

A use of the machinery is not itself a violation, so a rule on
`change_dynamic_load` is better as a `warn` that asks for review.

Rhai predicate providers get the same view as `event.imports` and
`event.dynamic_loads`, at commit time and on ordinary file-tool calls.
