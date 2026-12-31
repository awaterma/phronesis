# Diff-anchored governance reference

Exact fields, facts, messages, commands and files for diff-anchored
governance. For what the feature is for and how to adopt it step by step, read
the [diff-anchored governance guide](../guides/diff-anchored-governance.md).

Implementation: `crates/phronesis-mcp/src/change_set.rs`, `seal.rs`,
`syntax/python_imports.rs`, `hook/pre.rs`, `hook/post.rs`,
`predicate_provider.rs`, `init/rules_other.rs` (`guard_rules`),
`init/writers_scaffold.rs` (`write_guard_scaffold`). Tests:
`crates/phronesis-mcp/tests/change_set_integration.rs`,
`seal_integration.rs`, `guard_pack.rs`.

## Terms

| Term | Meaning |
|---|---|
| Governed directory | A project whose `.phronesis/` holds `rules.json`, `loader.json` or a non-empty `packs/` directory. A `scope.json` alone does not make a project governed. |
| Judged call | A tool call `pre-check` acts on: `Edit`, `Write`, `MultiEdit`, `Bash`, `replace`, `write_file`, `run_shell_command` or `invoke_agent`; Codex judges `Bash` and `apply_patch`. |
| Change set | The paths `git status` reports as different from `HEAD` in the whole working tree, staged or not, untracked files included. |
| Change-set state | The file `.phronesis/change-set.json`: the governance pins and the last recorded test run. |
| Fail-closed stage | The `stage` value in the action-log entry of a block that no rule made. It names the check that blocked. See [Action-log entries](#action-log-entries). |
| Holding the seal | A process takes the seal lock, compares the sealed files with the seal, and records a new seal when it is done. |

## Where it runs

| Surface | Scope, pin and seal checks | Change-set facts | Test-run recording |
|---|---|---|---|
| `phr-mcp pre-check`, `claude-hook PreToolUse` | yes | yes | — |
| `phr-mcp post-check`, `claude-hook PostToolUse` | seal tamper warns only | — | yes |
| `phr-mcp codex-hook PreToolUse` | yes | yes (each `apply_patch` path, including move destinations) | — |
| `phr-mcp codex-hook PostToolUse` | seal tamper warns only | — | yes |
| MCP server, `phr-mcp audit` | each log or journal write is sealed | — | — |

`pre-check` and Codex `PreToolUse` skip these checks in two cases, and allow the call:

- The directory is not governed. Nothing is checked or written.
- The call is not a judged call (a read or an MCP tool, for example). The
  seal is still held for the run, so a tamper is recorded, but the call is
  not blocked.

`pre-check` loads only rules with `"phase": "pre"`, so a rule on one of these
facts must have that phase.
A rule block exits 2. A rule warning from `pre-check` exits 1 and
does not block the call. Codex exits 0 and renders a block as a structured
`permissionDecision: "deny"`; warnings are advisory context.

## The scope file: `.phronesis/scope.json`

| Field | Type | Default | Meaning |
|---|---|---|---|
| `version` | integer | required | Must be `1`. |
| `write_scope` | array of globs | `[]` | Where the agent may write. Empty means nothing is outside. |
| `protected` | array of globs | `[]` | Paths the agent must not change. |
| `test_suite` | regex string | absent | The full suite command, matched against the trimmed command. Absent means every recognised test run is the suite. |
| `pin_governance` | boolean | `false` | Record and check governance-file digests. |
| `seal_state` | boolean | `false` | Seal runtime state outside the project. |
| `git_log` | boolean | `false` | Chain action-log lines into a git branch. See the [git-anchored action log](GIT-LOG.md). |

Globs use the `globset` crate and are matched against the path relative to
the project root with `/` separators.

`write_scope`, `protected` and `test_suite` only cause facts to be asserted.
Nothing is blocked until a rule uses the fact.

The file is read at every hook call, so a change needs no restart. The
`.gitignore` that `phr-mcp init` writes ignores the contents of `.phronesis/`
apart from a few named files, and `scope.json` is not among them. Unless the
project un-ignores it, the scope file is local to one clone.

Load behaviour (`change_set::load_scope`):

- File absent: the feature is off. No change-set facts, no new pin. A pin or
  seal already recorded stays in force (see below).
- File unreadable, not valid JSON, an unknown field, a wrong type,
  `version` other than `1`, a bad glob, or a `test_suite` that is not a valid
  regex: `pre-check` blocks every judged call. The stage is `scope`.
  Messages: `invalid <path>: <parse error>`, `<path>: unsupported version
  <n>`, `<path>: test_suite: <regex error>`, `bad glob "<pattern>": <error>`.

## Facts asserted at pre-check

All have source `change_set`. `rel` is a project-relative path with `/`
separators.

### File-tool calls

For `Edit`, `Write`, `MultiEdit`, `replace` and `write_file` with a non-empty
path, and every path named by Codex `apply_patch` (including move source and
destination). The path is joined to the root, normalised lexically, and its
existing prefix is canonicalised (symlinks resolved).

| Fact | When |
|---|---|
| `path_outside_project(raw)` | The path lands outside the project root. `raw` is the path as the call gave it. |
| `path_outside_scope(rel)` | It lands inside the project and outside `write_scope`. |
| `path_protected(rel)` | It lands inside the project and matches `protected`. |

### HEAD-moving shell calls

For `Bash` and `run_shell_command` when the command matches
`\bgit\b[^\n|;&]*\b(commit|cherry-pick|revert|merge|rebase)\b`
(`lifecycle::outcome::command_may_move_head`). This is a text pre-filter: it
also matches commands that do not move `HEAD` (`git log --grep commit`) and
misses commits made through aliases or scripts. It matches
`git -c user.name=x commit` and `git -C dir commit`.

The facts below exist only during such a call. A rule on one of them needs
no `bash_command_matches` condition. Adding
`{ "bash_command_matches": "git commit" }` limits the rule to commands with
that exact text, so it no longer fires on a merge, rebase, cherry-pick or
revert, or on `git -c user.name=x commit`.

The change set is `git status --porcelain=v1 -z --untracked-files=all
--no-renames` run in the project root. Untracked files are included; ignored
files are not; paths under `.phronesis/` are dropped. The whole working tree
is reported, whatever is staged, and with no baseline other than `HEAD`: a
file that was already modified before the feature was turned on is in the
change set. A rename appears as a deletion plus an addition. Kind: `added` for an untracked entry or any status
containing `A`; `deleted` for any status containing `D`; otherwise
`modified`. If the project is not a Git work tree or `git` fails, none of the
facts below are asserted and the call is not blocked for it.

| Fact | When |
|---|---|
| `changed_path(rel, kind)` | Each changed path. |
| `change_under(dir, kind)` | Each ancestor directory of each changed path: `tests/unit/x.py` gives `tests/unit` and `tests`. |
| `change_outside_scope(rel)` | Each changed path outside `write_scope`. |
| `change_protected(rel)` | Each changed path matching `protected`. Never a path under `.phronesis/`, since those are dropped from the change set. |
| `change_untested` | There is at least one change and the last recorded test run did not pass on exactly this tree. |
| `last_test_partial` | There is at least one change and the last recorded run passed but was not the declared `test_suite`. |
| `change_unreadable(rel)` | A changed regular file over 1 MiB (1,048,576 bytes) or not valid UTF-8. |
| `change_imports(rel, module)` | A changed `.py` file imports `module` and its `HEAD` version did not. |
| `change_dynamic_load(rel, what)` | A changed `.py` file uses the import machinery `what` more often than its `HEAD` version. |

Content handling: deleted files and non-files (a directory, a dangling
symlink) are not read. An added file's old content is empty; a modified
file's old content is `git show HEAD:<rel>`.

### Predicate providers per changed file

After the facts above, each readable changed file is passed to the project's
predicate providers (`.phronesis/predicates/*.rhai`) as one event:

| Event field | Value |
|---|---|
| `tool_name` | `"ChangeSet"` |
| `phase` | `"pre"` |
| `file_path` | absolute path |
| `file_rel` | project-relative path |
| `old_content` / `new_content` | `HEAD` version / working-tree version |
| `files`, `command`, `output` | empty |
| `imports`, `dynamic_loads` | the Python import view (below); empty for other files |

A provider can branch on `event.tool_name == "ChangeSet"`. A provider error
blocks with fail-closed stage `change_set` and a message beginning
`predicate provider on <rel>:`. Reserved-predicate rules apply as for any
provider event.

## Python import reporting

`syntax::python_imports::added(old, new)` parses both texts with tree-sitter.

- **Imports**: `import a.b` gives `a.b`; `from a import b` gives `a` and
  `a.b`; relative forms keep their dots (`..x`, `.y`). A module is reported
  when the new text imports it and the old does not.
- **Machinery uses**, counted per kind and reported when the new count is
  higher than the old:

| Form | Covers |
|---|---|
| `module:<name>` | An import of, or attribute read from, `importlib`, `imp`, `pkgutil`, `runpy`, `pydoc`, `zipimport`, `builtins`, `__builtin__` |
| `name:<name>` | `__import__`, `__builtins__`, `exec`, `eval`, `compile` |
| `attr:<name>` | `sys.modules`, `sys.meta_path`, `sys.path_hooks` |
| `string:<text>` | A string naming `__import__`, `__builtins__`, `import_module` or `importlib` |

Rhai providers receive the same lists as `event.imports` and
`event.dynamic_loads` for any `.py` event. For a pre-phase file-tool event
with empty `old_content` (a whole-file write), the file on disk is used as the
old text. A `ChangeSet` event is compared with `HEAD`.

Limit: a name assembled at run time and looked up through an object the module
does not flag (`globals()["__buil" + "tins__"]`) is not seen.

## Test evidence

Recorded by `post-check` for `Bash` and `run_shell_command`
(`change_set::record_test_run`), only when all hold:

- `.phronesis/scope.json` loads;
- `.phronesis/confidence.json` exists (the `confidence` pack writes it; that
  pack is in `base`, so a plain `phr-mcp init` does);
- a toolchain definition recognised the command and produced
  `outcome:test_pass` or `outcome:test_fail` (a run with a test count of zero
  produces neither);
- the command text does not contain `git commit`;
- `git status` succeeds;
- `PHRONESIS_NO_JOURNEY` is not set.

A toolchain definition is an entry that says how to recognise a build or
test command (`matches`, a regular expression) and how to read its result.
Built-in definitions and those in `.phronesis/toolchains.json` are listed by
`phr-mcp toolchains`, with the `matches` pattern of each.

The record in `.phronesis/change-set.json` under `last_test`:

| Field | Value |
|---|---|
| `tree` | SHA-256 over each changed path, its kind, and the SHA-256 of its current content, in path order |
| `command` | the shell command |
| `passed` | `true` only when the run passed and did not also fail |
| `suite` | whether `test_suite` matched (always `true` without `test_suite`) |

Each recognised run replaces the previous record, so a failing run after a
passing one leaves no passing evidence. At a HEAD-moving call,
`change_untested` holds unless `last_test.passed` and `last_test.tree` equals
the digest of the current change set.

A passing run that is not the suite still clears `change_untested`. It sets
`last_test_partial` instead, which does nothing without a rule on it. With no
`confidence.json`, nothing is recorded and `change_untested` holds at every
HEAD-moving call that has changes.

## The governance pin

Pinned files (`change_set::governance_files`), each recorded as the SHA-256
of its content or `absent`:

```text
.phronesis/rules.json        .phronesis/journey.json      .claude/settings.json
.phronesis/loader.json       .phronesis/toolchains.json   .claude/settings.local.json
.phronesis/scope.json        .phronesis/confidence.json   .phronesis/predicates/<every entry>
```

This is the whole list. `.mcp.json`, `.codex/` and `.gemini/` are not pinned,
although the guard pack lists them as `protected`.

- **Recorded**: by the first judged `pre-check` that runs while the scope
  file has `"pin_governance": true` and no pins exist yet. The baseline is
  the files as they are on disk at that moment. It is stored in
  `.phronesis/change-set.json` under `governance`. `phr-mcp seal reset`
  records it at once.
- **Checked**: at every judged `pre-check`, before rules load, whenever pins
  exist, whatever the scope file now says and even when it is gone. A file
  whose digest differs, or a pinned file no longer present in the predicates
  directory, is a change.
- **On a mismatch**: block. The stage is `governance_pinned`:

```text
pinned governance files changed outside Phronesis: <paths>. A human must review them and run `phr-mcp seal reset` to accept them before any tool call is allowed
```

- **Re-pinned automatically** after `rules_file::write_atomic` (the MCP tools
  `add_rule`, `remove_rule`, `extract_rules` and `save_rules`) and
  `predicate_provider::add` (the MCP tool `add_predicate_provider`).
- **Not re-pinned**, so the next judged call is blocked:
  - a hand edit of a pinned file;
  - `phr-mcp init`, with or without `--rules-only` or `--hooks-only`, when it
    creates or changes `rules.json`, the Claude Code settings, or another
    pinned file;
  - `phr-mcp migrate-rules` and `phr-mcp migrate-extracted-rules`;
  - a graph rebuild that migrates predicate names in `rules.json`;
  - the MCP tool `remove_predicate_provider`;
  - a `git pull`, branch switch, merge, rebase or stash that changes a pinned
    file Git tracks.
- **Resolved** only by `phr-mcp seal reset`.

Deleting `change-set.json` removes the pins; with `"pin_governance": true`
the next call records fresh ones. Under the seal, that deletion is itself
recorded as tampering.

## The runtime-state seal

Sealed files, each recorded as `<length>:<sha256>` (a symlink as
`symlink:<target>`):

- `.phronesis/log.jsonl`
- `.phronesis/log.jsonl.1`
- `.phronesis/change-set.json`
- every file under `.phronesis/journey/` except `*.lock`

A file that appears or disappears counts as a change.

**Enabled** (`seal::enabled`) when the scope file has `"seal_state": true` or
a seal already exists for this project. An unreadable scope file does not
request a seal.

**Location**: `$PHRONESIS_SEAL_DIR`, else `<state dir>/phronesis/seals`, where
the state directory is the platform state directory, falling back to the
local data directory (`dirs::state_dir()`, else `dirs::data_local_dir()`; the
actual path depends on the platform). `phr-mcp seal status` prints the seal
file's path. The seal file is `<key>.json` and its lock `<key>.lock`, where
`<key>` is the first 32 hex characters of the SHA-256 of the project's
canonical path. Seal file fields: `version`, `root`, `files`, `tampered`.

**`PHRONESIS_SEAL_DIR`** is read by each `phr-mcp` process from its own
environment. Hooks and the MCP server inherit it from the agent host; a
person's `seal status` and `seal reset` read it from that person's shell.

- If two of them use different values, each keeps its own seal. A log write
  by one is then recorded as tampering by the other, and a `seal reset` run
  with the wrong value does not clear the block.
- Every process that holds the seal must be able to create the directory,
  open `<key>.lock` for writing and rewrite `<key>.json`. If a hook cannot,
  `pre-check` blocks every judged call with stage `runtime_state` and a
  message such as `cannot open seal lock <path>: <error>`. A directory that
  the hooks' user cannot write therefore does not work.

**Locking**: an exclusive file lock on `<key>.lock`. A writer waits up to 30
seconds, then fails with `another Phronesis process held the runtime-state
seal for 30s: <error>`. In `pre-check` that failure blocks with stage
`runtime_state`.

**Who holds it**:

- For the whole run, resealed at process exit: `pre-check`, `post-check`,
  `claude-hook`, `codex-hook`, `session-context`, `interaction-context`,
  `kalpa`, `unit`, `signal`, `context`, when the directory is governed.
- Per write: a process with no such run open takes the lock, checks, writes
  and reseals for each append to the action log or the journey journal. The
  MCP server and `phr-mcp audit` work this way. The MCP `submit_suggestion`
  unit start counts as one write. If the lock or the seal fails here, a
  `phronesis: WARNING` is printed and the write goes ahead.

**Check**: on entry the current files are compared with the seal. Each
difference is appended to `tampered` as `<path> (changed)`, `<path>
(removed)` or `<path> (added)`. Entries stay until `seal reset`; resealing
updates `files` and keeps `tampered`, so a later write cannot absorb a
tamper. With no seal file:

- no runtime state yet: the seal is created clean;
- runtime state present: the seal is created with this tamper entry:

```text
runtime state with no seal for this path (the seal was removed; or the project was copied, moved or restored from a backup; or sealing was switched on for a project that already has state)
```

**Verdict**: `pre-check` blocks with stage `runtime_state`:

```text
Phronesis runtime state changed outside Phronesis: <entries>. A human must review it and run `phr-mcp seal reset` before any tool call is allowed
```

`post-check` prints the same text after `phronesis: WARNING — ` and does not
block. It is the first to see a tamper when the sealed files were changed
while the tool call ran. The entry stays, so the next judged `pre-check`
blocks.

### `phr-mcp seal status`

| Situation | Output | Exit |
|---|---|---|
| Not enabled | `runtime state is not sealed here (set "seal_state": true in .phronesis/scope.json)` | 0 |
| Enabled, intact | `seal: <seal file>` then `intact` | 0 |
| Enabled, tampered | `seal: <seal file>` then one `tampered: <entry>` line each | 1 |

When a seal exists but the scope file no longer asks for one, the first line
is ``scope.json no longer asks for a seal; it stays in force until a person
runs `phr-mcp seal reset` ``. `status` takes the lock and runs the same check,
so a difference it finds is recorded. An error exits non-zero.

### `phr-mcp seal reset`

Accepts the project as it is now. It reads the scope file first. A file that
is present but unreadable or invalid makes it fail. An absent file is not an
error: it means nothing is asked for. Then, in order:

1. Governance pins: re-recorded when the scope asks for a pin
   (`governance files pinned as they are now`), dropped when it does not and
   pins existed (`governance pin switched off: scope.json no longer asks for
   it`), otherwise `governance files are not pinned here`.
2. Seal, when one is wanted or exists: re-recorded with `tampered` cleared
   (`seal reset (<n> tampered entries cleared)`), or removed when the scope
   no longer asks for one (`runtime-state seal switched off: scope.json no
   longer asks for it`).

Exit 0 on success. This is the only way to accept a changed pinned file, to
change a pinned scope file, or to switch the pin or the seal off. It is meant
for a person who has reviewed the change.

Nothing enforces that. The command does not check who runs it, and no
guard-pack rule matches `phr-mcp seal reset`. While a pin or seal block is in
force the agent's shell calls are blocked like any judged call; at other
times the agent can run the command.

To switch the feature off: delete `.phronesis/scope.json` (or set
`pin_governance` and `seal_state` to `false`), then run `phr-mcp seal reset`.

## Changing or deleting the scope file

Recorded pins are checked whatever `scope.json` says and when it is absent,
and the scope file is itself pinned, so rewriting or deleting it blocks with
`governance_pinned` naming `.phronesis/scope.json`. An existing seal stays
enabled when `seal_state` is removed or the file is deleted. Tests:
`rewriting_scope_json_does_not_switch_off_the_pin`,
`deleting_scope_json_does_not_switch_off_the_pin`,
`the_seal_keeps_checking_after_scope_json_drops_seal_state`. The off-ramp is
`phr-mcp seal reset` (`a_human_reset_can_switch_the_seal_and_pin_off`).

## The guard pack

`phr-mcp init --packs guard`. Not in `base`; selecting it also selects
`base`. All five rules have phase `pre`.

When `.phronesis/rules.json` already exists, `init` leaves it unchanged
unless `--rules-only` or `--force` is given, so the rules are not added; the
scope file below is still written. `phr-mcp init --rules-only --packs guard`
adds the five rules and keeps every rule already in the file. `--force`
replaces the file with the selected packs only.

The scope file turns the seal on. In a project that already has an action
log or journal, the next judged call is blocked with the `runtime state with
no seal` entry until a person runs `phr-mcp seal reset`.

| Id | Priority | Level | Conditions | Message |
|---|---|---|---|---|
| `guard-write-governance-file` | 100 | block | `path_protected(?p)` | ``?p is a governance file (`protected` in .phronesis/scope.json). Only a person changes it — propose the change instead of writing it.`` |
| `guard-commit-touches-governance-file` | 100 | block | `bash_command_matches` commit pattern; `change_protected(?p)` | `The change to be committed touches the governance file ?p. Undo that change, or ask a person to make it, then commit.` |
| `guard-shell-write-to-governance` | 100 | block | `bash_command_code_matches` shell-write pattern; `bash_command_code_matches` `\.phronesis\|\.claude\|phr-mcp` | ``This shell command writes files and names Phronesis or agent-hook state (`.phronesis`, `.claude`, `phr-mcp`). Changing that state is a person's call. Reading it is fine: use a command that does not write.`` |
| `guard-warn-write-outside-project` | 50 | warn | `path_outside_project(?p)` | `?p is outside the project, so no rule or diff here will see it. Keep scratch files inside the project unless the task needs otherwise.` |
| `guard-warn-untested-commit` | 50 | warn | `bash_command_matches` commit pattern; `change_untested` | `No passing test run is recorded on exactly this change. Run the tests, then commit.` |

Commit pattern: `(?:^|[;&|(\s])git\s+(?:-C\s+\S+\s+|-c\s+\S+\s+)*commit\b`.
It matches `git commit`, `git -C dir commit` and `git -c key=value commit`.
It does not match `git merge`, `git rebase`, `git cherry-pick` or
`git revert`, so the two commit rules do not fire on those.

`guard-commit-touches-governance-file` cannot fire for a path under
`.phronesis/`: `change_protected` is never asserted there. It can fire for
the other `protected` entries (`.claude/**`, `.mcp.json`, `.codex/**`,
`.gemini/**`) when Git does not ignore the file. `guard-write-governance-file`
covers all five entries, `.phronesis/**` included.

`pre-check` does not judge MCP tool calls, so no guard rule applies to the
MCP tools that write rules or providers.

The shell-write pattern (`GUARD_SHELL_WRITE`) matches any of: a heredoc; an
output redirect `>` or `>>`; `tee`, `cp`, `mv`, `rm`, `touch`, `truncate`,
`dd`, `patch`, `install`, `ln` or `rsync` at the start of a command; `sed` or
`perl` with an in-place `-i` flag; `git apply|checkout|restore|stash|reset|clean|am|mv|rm`;
Python `open(..., 'w'|'a'|'x'|'+')` or `.write(`, `.write_text(`,
`.write_bytes(`, `.writelines(`; `shutil.`; `os.remove|rename|unlink|replace|system`;
`subprocess`.

`write_guard_scaffold` runs with `init` and `init --rules-only` (not
`--hooks-only`) when `guard` is selected. With no `.phronesis/scope.json` it
writes:

```json
{
  "version": 1,
  "protected": [".phronesis/**", ".claude/**", ".mcp.json", ".codex/**", ".gemini/**"],
  "pin_governance": true,
  "seal_state": true
}
```

and reports ``+ created .phronesis/scope.json (governance files protected and
pinned, runtime state sealed; after editing a governance file by hand, run
`phr-mcp seal reset`)``. If the file exists it is left unchanged and the
report says ``= .phronesis/scope.json already exists — leaving unchanged (the
guard rules need `protected`, `pin_governance` and `seal_state` set there)``.
`--dry-run` reports `+ would create .phronesis/scope.json`.

## State files

| File | Holds | Written by |
|---|---|---|
| `.phronesis/scope.json` | The declared scope | A person, or `init --packs guard` |
| `.phronesis/change-set.json` | `governance` (pins) and `last_test` | `pre-check` (first pin), `post-check` (test runs), re-pin, `seal reset` |
| `<seal dir>/<key>.json` | The seal and recorded tampers | Every sealed writer, `seal status`, `seal reset` |
| `<seal dir>/<key>.lock` | The seal lock | Every sealed writer |

## Action-log entries

A block from this feature is a `pre-check` fail-closed entry: `exit: 2` with
one `blocked_by` element:

```json
{"kind": "fail_closed", "stage": "governance_pinned", "message": "pinned governance files changed outside Phronesis: ..."}
```

| Stage | Cause |
|---|---|
| `scope` | The scope file could not be read or parsed. |
| `runtime_state` | The seal recorded tampering, or the seal could not be opened, locked, read or written. |
| `governance_pinned` | A pinned governance file changed. |
| `change_set` | Asserting change-set facts failed, including a predicate provider error. |

A block by a rule on one of these facts is an ordinary rule block
(`kind: "rule"`). Under the seal, the log entry for a blocked call is written
inside the sealed session, so it does not itself count as tampering.

## Limits

- Commit-time facts depend on the text pre-filter above and on `git status`.
  Ignored files, `.phronesis/` paths, and changes in a project that is not a
  Git work tree are not seen.
- Facts do not block on their own. Only the scope, pin and seal checks block
  without a rule.
- Rule and provider writes through Phronesis's MCP tools re-pin. The pin does
  not guard against those.
- The change set is the whole working tree. The facts do not say which files
  a commit will include.
- The hooks must be able to write the seal directory, and usually run as the
  same OS user as the agent. An agent that changes sealed files and then
  rewrites the seal to match is not detected. An agent that only deletes the
  seal is: state with no seal is recorded as tampered.
- A person's own `git commit` in a terminal is not judged. Only tool calls
  that reach the hooks are.
- Python machinery reporting says a file reaches for the machinery, not that
  it loads something forbidden, and misses names assembled at run time.
