# Diff-anchored governance

A Phronesis hook judges a tool call by what the call says: the path an
`Edit` names, the text of a shell command. An agent can change files in ways
the call does not show. A shell redirect, a path built at run time, or a
helper script that rewrites another file all leave the hook nothing to match.

Diff-anchored governance adds a second view. When a shell command that may
move `HEAD` (a `git commit`, for example) is about to run, `pre-check` asks
Git which files in the working tree differ from `HEAD` and asserts facts about
each one. Rules can then judge the change however it was made. The feature is
opt-in: a project with no `.phronesis/scope.json` behaves exactly as before.

The exact fields, facts, messages and file locations are in the
[diff-anchored governance reference](../reference/DIFF-ANCHORED-GOVERNANCE.md).

## Words used on this page

- **Change set**: every file `git status` reports as different from `HEAD`
  when the check runs. That is the whole working tree: modified, deleted and
  new untracked files, staged or not. Git-ignored files and a small
  allowlist of untracked generated Phronesis runtime outputs are left out.
  Tracked policies and tracked runtime files remain in scope.
- **Kind**: how a file in the change set differs. It is `added`, `modified`
  or `deleted`. A rename shows as one `deleted` and one `added`.
- **Change-set fact**: a fact `pre-check` asserts about the change set, such
  as `change_outside_scope("src/app/core/engine.py")`. A rule can use it like
  any other fact.
- **Change-set state**: the file `.phronesis/change-set.json`. Phronesis
  writes it. It holds the last recorded test run and the governance pins.
- **HEAD-moving command**: a shell command whose text contains `git` followed
  by `commit`, `cherry-pick`, `revert`, `merge` or `rebase`. Change-set facts
  are asserted only for these.
- **Judged call**: a tool call `pre-check` acts on. These are the file tools
  (`Edit`, `Write`, `MultiEdit`, `replace`, `write_file`), the shell tools
  (`Bash`, `run_shell_command`) and `invoke_agent`. Any other tool, including
  a read or an MCP tool, passes through untouched.

## At a glance

| Part | What it does | How to turn it on |
|---|---|---|
| The scope file | Switches the feature on. Asserts facts about every changed file at a HEAD-moving command | Create `.phronesis/scope.json` with `"version": 1` |
| Write scope and protected paths | Extra facts for a file-tool write, or a changed file, outside the scope or inside a protected path | `write_scope`, `protected` in the scope file |
| Test evidence | A fact when no passing test run was recorded on exactly the change set being committed | Have `.phronesis/confidence.json`; optionally `test_suite` in the scope file |
| The governance pin | Blocks every judged call when a pinned file (rules, loader, scope, journey, toolchain and confidence settings, predicate providers, Claude Code settings) changes outside Phronesis | `"pin_governance": true` |
| The runtime-state seal | Blocks every judged call when the action log, the journey journal or the change-set state is changed outside Phronesis | `"seal_state": true` |
| The guard pack | Five ready-made rules plus a scope file that protects, pins and seals the governance files | `phr-mcp init --packs guard` |
| Python import reporting | Facts for the modules a Python change newly imports and the import machinery it newly uses | Automatic once the scope file exists |

Only the first row is needed. The first three rows and the last assert facts
and block nothing by themselves: a rule has to use the fact. The pin and the
seal block without a rule.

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
blocks the commit. Phronesis's own integration test
(`crates/phronesis-mcp/tests/change_set_integration.rs`) runs this scenario
with this scope file:

```json
{
  "version": 1,
  "write_scope": ["src/app/feature/**", "tests/**"],
  "protected": ["docs/**"],
  "test_suite": "^python -m pytest -q tests$"
}
```

and a rule like this one in `.phronesis/rules.json`:

```json
{ "id": "block-change-outside-scope", "phase": "pre", "priority": 50,
  "when": [ { "change_outside_scope": "?p" } ],
  "then": { "block": "outside scope: ?p" } }
```

The commit is refused with `outside scope: src/app/core/engine.py`. The hook
did not need to know how the file changed.

The scope file alone would not have blocked anything. It makes the fact
appear; the rule does the blocking.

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

There is one switch, a few independent options, and a shortcut.

| Step | Needed? | What you get |
|---|---|---|
| Create `.phronesis/scope.json` with `"version": 1` | Yes. This is the switch | Change-set facts at every HEAD-moving command |
| Add `write_scope`, `protected`, `test_suite` | Optional, any mix | More facts |
| Add rules that use the facts | Needed before anything is blocked | Blocks and warnings |
| Add `pin_governance`, `seal_state` | Optional, either or both | Blocks without a rule when governance files or records change |
| `phr-mcp init --packs guard` | A shortcut for one common setup | A scope file with `protected`, the pin and the seal, plus five rules |

Three things to know first:

- **The project must already be set up for Phronesis.** `pre-check` does
  nothing in a project that has no `.phronesis/rules.json` (or `loader.json`,
  or installed packs), even if `scope.json` is there. Run `phr-mcp init` first
  if you have not.
- **No restart is needed for the scope file or the rules.** Each hook call
  reads them fresh.
- **The scope file is local by default.** `phr-mcp init` writes a `.gitignore`
  that ignores the contents of `.phronesis/` apart from a few named files, and
  `scope.json` is not one of them. So the scope file is not committed, and a
  teammate's clone does not have the feature on unless they create the file
  too. To share it, add `!.phronesis/scope.json` on a line after
  `.phronesis/*` in `.gitignore` and commit the scope file. The pins and the
  seal are always per clone; they are never shared.

**Which route?** The two routes below protect different things.

- The guard pack keeps the agent out of Phronesis's own files and the agent
  host's settings.
- A `write_scope` with a rule keeps the agent's commits inside the
  directories you name. This is the example at the top of this page.

Most projects want both. Run the guard pack first, then add `write_scope` and
its rule by hand to the files the pack wrote. Those files are pinned, so run
`phr-mcp seal reset` after you edit them.

### The guard pack

This is the shortest route. It protects Phronesis's own files from the agent.
It does **not** set a `write_scope` and has no rule for changes outside one,
so it does not cover the example above. Add that by hand (next section).

On a new project:

```sh
phr-mcp init --packs guard
```

On a project that already has a `.phronesis/rules.json`:

```sh
phr-mcp init --rules-only --packs guard
phr-mcp seal reset
```

Why the two differ:

- Without `--rules-only`, `init` leaves an existing `rules.json` unchanged. It
  still writes the scope file. You would get the pin and the seal but none of
  the five rules.
- `--rules-only` adds the guard rules and keeps every rule already in the
  file, including rules from packs you chose earlier. It writes the scope
  file too, if the project has none. To also update those
  packs to their current versions, name them as well, for example
  `--packs rust,guard`. `--force` is different: it replaces `rules.json` with
  only the packs you name.
- `phr-mcp seal reset` is needed when the project already has a log or
  journal. The scope file turns the seal on, and state with no seal counts as
  tampered, so the next judged call is blocked until you reset. On a project
  with no history the reset is harmless.

`guard` is not part of the default packs. Naming it also includes the default
packs, as naming any pack does. `init` writes this `.phronesis/scope.json` if
the project has none:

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

**Commit what `init` wrote before the agent's first commit.** `init` creates
host settings such as `.mcp.json`, `.codex/` and `.gemini/settings.json`, and
it may change `.gitignore`. Until a person commits them they are new files in
the change set. They are protected paths, so
`guard-commit-touches-governance-file` blocks every agent commit that still
has them uncommitted, and a `write_scope` rule reports them as outside scope.
Commit them yourself from a terminal, where no hook runs:

```sh
git add .mcp.json .codex .gemini .gitignore
git commit -m "Set up Phronesis"
```

Adjust the list to what `git status` shows.

The five rules, in plain words:

| Rule | Does |
|---|---|
| `guard-write-governance-file` | Blocks a file-tool write to a protected path. |
| `guard-commit-touches-governance-file` | Blocks a `git commit` when the change set holds a protected path. |
| `guard-shell-write-to-governance` | Blocks a shell command that looks like it writes files (a redirect, `tee`, `cp`, `rm`, `sed -i`, `git checkout`, a Python `open(..., 'w')`, and so on) and also names `.phronesis`, `.claude` or `phr-mcp`. Reading those files, such as `cat .phronesis/rules.json`, is not blocked. |
| `guard-warn-write-outside-project` | Warns on a file-tool write outside the project. |
| `guard-warn-untested-commit` | Warns on a `git commit` when `change_untested` holds. |

Limits of these rules:

- `guard-commit-touches-governance-file` can never fire for a path under
  `.phronesis/`, although `.phronesis/**` is in the `protected` list. Those
  paths are left out of the change set. It fires for `.claude/**`,
  `.mcp.json`, `.codex/**` and `.gemini/**`, and only when Git does not
  ignore the file. Changes under `.phronesis/` are caught by the other two
  blocking rules and by the pin.
- The two commit rules match `git commit`, with an optional `-C <dir>` or
  `-c <key=value>` before `commit`. They do not fire on `git merge`,
  `git rebase`, `git cherry-pick` or `git revert`.
- The shell rule matches command text, so there are ways around it. The pin
  and the seal catch those.
- No guard rule stops the agent from running `phr-mcp seal reset` or from
  calling Phronesis's MCP tools. See
  [Who may run `seal reset`](#who-may-run-seal-reset).

### By hand: the scope file

Create `.phronesis/scope.json`. This is enough to switch the feature on:

```json
{ "version": 1 }
```

Every other field is optional and independent of the rest. A complete file
with all of them looks like this:

```json
{
  "version": 1,
  "write_scope": ["src/app/feature/**", "tests/**"],
  "protected": ["docs/**"],
  "test_suite": "^python -m pytest -q tests$",
  "pin_governance": true,
  "seal_state": true
}
```

A scope file that exists but cannot be parsed blocks every judged call until
it is fixed. Unknown fields count as a parse error.

The parts below take the fields one at a time. Each shows the rule that
makes the field do something. Rules go in the `rules` array of
`.phronesis/rules.json` and must have `"phase": "pre"`. If you plan to turn
the pin on, add your rules first: see
[Adding a rule while the pin is on](#adding-a-rule-while-the-pin-is-on).

#### The switch: `"version": 1`

On a HEAD-moving command, `pre-check` now asserts two facts for every file
in the change set:

- `changed_path(rel, kind)`, for example
  `changed_path("tests/unit/test_x.py", "deleted")`;
- `change_under(dir, kind)`, once for each directory above the file. The
  file `tests/unit/test_x.py` gives `change_under("tests/unit", "deleted")`
  and `change_under("tests", "deleted")`.

It also runs your predicate providers over each changed file and asserts the
[Python import facts](#python-import-reporting).

Nothing is blocked until a rule uses these facts. This rule refuses a commit
that deletes anything under `tests/`:

```json
{ "id": "block-deleted-test", "phase": "pre", "priority": 40,
  "when": [ { "change_under": ["tests", "deleted"] } ],
  "then": { "block": "a test file was deleted" } }
```

**The whole working tree is judged, not what is staged.** If you stage only
in-scope files, an unrelated modified or untracked file elsewhere in the tree
is still in the change set and still produces its facts. Files that were
already modified before you turned the feature on count too: there is no
starting baseline other than `HEAD`. Commit, stash, delete or ignore such
files before you expect a clean result.

**You do not need a `bash_command_matches` condition.** Change-set facts
exist only during a HEAD-moving command, so a rule on one of them already
fires only then. Adding `{ "bash_command_matches": "git commit" }` narrows
the rule to commands containing that exact text. It would then miss
`git merge`, `git rebase`, `git cherry-pick`, `git revert` and
`git -c user.name=x commit`, although the facts are asserted for all of them.

#### `write_scope`: where the agent may write

```json
{ "version": 1, "write_scope": ["src/app/feature/**", "tests/**"] }
```

This asserts two facts and blocks nothing by itself:

- `path_outside_scope(rel)` when a file tool is about to write outside these
  globs;
- `change_outside_scope(rel)` for each file in the change set outside them.

The rules that act on them:

```json
{ "id": "block-write-outside-scope", "phase": "pre", "priority": 50,
  "when": [ { "path_outside_scope": "?p" } ],
  "then": { "block": "write outside scope: ?p" } }
```

```json
{ "id": "block-change-outside-scope", "phase": "pre", "priority": 50,
  "when": [ { "change_outside_scope": "?p" } ],
  "then": { "block": "outside scope: ?p" } }
```

For a file-tool write, the path is normalised and symlinks are resolved
first. So `a/b/../../src/app/core/x.py`, or a symlink inside the scope that
points outside it, is judged where it lands. An empty or missing
`write_scope` means nothing is outside.

#### `protected`: what the agent must not touch

```json
{ "version": 1, "protected": ["docs/**"] }
```

The same two moments, with `path_protected(rel)` for a file-tool write and
`change_protected(rel)` for a file in the change set. Again these are only
facts. The rules:

```json
{ "id": "block-write-protected", "phase": "pre", "priority": 50,
  "when": [ { "path_protected": "?p" } ],
  "then": { "block": "write to protected path: ?p" } }
```

```json
{ "id": "block-change-protected", "phase": "pre", "priority": 50,
  "when": [ { "change_protected": "?p" } ],
  "then": { "block": "protected: ?p" } }
```

A `protected` glob under `.phronesis/` applies to both the file tool and
the commit-time change set for tracked policies and other non-runtime changes.
Untracked generated runtime files have a narrow exclusion for an index-only
commit; staging them makes them ordinary tracked changes. If your project
is inside a larger Git repository, the scope globs still apply relative to
the project and a change elsewhere in the repository is outside its scope
(and cannot be certified by that project's local test receipt).

#### Test evidence and `test_suite`

Test evidence needs `.phronesis/confidence.json`. A plain `phr-mcp init`
writes it, because the `confidence` pack is one of the default packs.

How a run is recorded:

- After each shell call, `post-check` checks the command against the
  toolchain definitions. A toolchain definition is an entry that tells
  Phronesis how to recognise a build or test command and how to read its
  result. Some are built in; a project adds its own in
  `.phronesis/toolchains.json`.
- An eligible, allowed pre-check records the candidate identity and
  governance-file digests. The corresponding post-check must match the
  same host, session, tool call and input, and observe the same identity.
  A legacy host without call IDs can use a single unambiguous matching
  invocation. A recognized test output alone is not a receipt.
- A new declared-suite attempt supersedes older suite evidence, even
  when the new attempt reports zero executions or no result. An
  unrelated empty diagnostic with no recognized test outcome does not
  by itself invalidate a qualified suite. Nonzero/ambiguous test failures
  still withdraw older evidence. A post-only record from an older version is historical evidence,
  not eligible for the strict candidate gate.

To check that your test command is recognised, run `phr-mcp toolchains`. It
lists each active definition with the pattern it matches commands against.

At a HEAD-moving command with at least one change, `change_untested` is
asserted unless the last passing receipt matches the proposed commit identity.
Stage the files first, run the tests on the clean staged candidate, then use
a literal-message index commit. The receipt binds the HEAD parent, index
tree, changed-file content and modes, and governance-file digests.
Changing the candidate during or after testing or using unsupported
commit syntax prevents acceptance; a passing
dirty-working-tree run cannot attest different staged bytes.

Literal multi-line messages, repeated `-m` or `--message` options, and
quiet/signoff/signing flags are supported, for example:

```sh
git commit -m 'Title

Body' -s
```

Other forms (pathspecs, amend, shell substitution, `git -C`, or arbitrary
compound commands) also assert `change_commit_form_unsupported(reason)`
so a rule can give actionable diagnostics. Rerunning tests cannot make
an unsupported form eligible. The legacy literal
`git add -A && git commit -m work` is accepted only in a constrained
non-normalizing, unmixed tree case; do not use it when generation produces
untracked runtime files. Stage only the intended files separately instead.
Without `confidence.json` no run is ever recorded, so `change_untested`
holds at every HEAD-moving command that has changes.

```json
{ "id": "block-untested-change", "phase": "pre", "priority": 40,
  "when": [ { "change_untested": true } ],
  "then": { "block": "No matching tested candidate. Stage and test the intended files; use a supported literal commit form." } }
```

`test_suite` is a regular expression for the full suite command:

```json
{ "version": 1, "test_suite": "^python -m pytest -q tests$" }
```

It has no visible effect without a rule. A passing run of one test file
can clear `change_untested` only if the candidate checks above succeed.
What `test_suite` adds is a second fact,
`last_test_partial`, asserted when the last passing run did not match the
expression. To insist on the full suite, add a rule on that fact:

```json
{ "id": "block-partial-test-run", "phase": "pre", "priority": 40,
  "when": [ { "last_test_partial": true } ],
  "then": { "block": "the last passing test run was not the declared suite" } }
```

Without `test_suite`, every recognised run counts as the suite.

#### `pin_governance`: notice changes to the rules themselves

```json
{ "version": 1, "pin_governance": true }
```

Phronesis records a digest of each pinned file. If one later changes outside
Phronesis, every judged call is blocked until a person runs
`phr-mcp seal reset`. Once the person accepts the changes, run a fresh
suite: the reset also discards earlier test receipt authority.

The pinned files are exactly these:

```text
.phronesis/rules.json        .phronesis/journey.json      .claude/settings.json
.phronesis/loader.json       .phronesis/toolchains.json   .claude/settings.local.json
.phronesis/scope.json        .phronesis/confidence.json   every file in .phronesis/predicates/
```

Nothing else is pinned. In particular `.mcp.json`, `.codex/` and `.gemini/`
are not, although the guard pack lists them as `protected`.

When the baseline is taken: at the first judged `pre-check` after
`pin_governance` is set and no pins exist yet. The baseline is whatever is on
disk at that moment. To take it at a moment you choose, run
`phr-mcp seal reset` yourself right after you finish editing.

What re-pins (accepted, no block):

- the MCP tools `add_rule`, `remove_rule`, `extract_rules` and `save_rules`;
- the MCP tool `add_predicate_provider`;
- `phr-mcp seal reset`.

What does not re-pin (the next judged call is blocked):

- any hand edit of a pinned file;
- `phr-mcp init`, in any form, when it creates or changes `rules.json`, the
  Claude Code settings, or another pinned file;
- `phr-mcp migrate-rules` and `phr-mcp migrate-extracted-rules`, which
  rewrite `rules.json`;
- the MCP tool `remove_predicate_provider`;
- **a `git pull`, branch switch, merge, rebase or `git stash` that changes a
  pinned file.** This is the most likely cause in daily work. It applies to
  any pinned file that Git tracks, such as `.claude/settings.json`.

In each of those cases, look at the change, then run `phr-mcp seal reset`.

#### `seal_state`: notice changes to Phronesis's own records

```json
{ "version": 1, "seal_state": true }
```

Phronesis keeps its evidence inside the project: the action log, the journey
journal, and the change-set state. Anything that can write the project can
rewrite those. The seal is a record of what those files looked like when
Phronesis last wrote them. It is kept outside the project.

With the seal on, each Phronesis process that writes those files first
compares them with the seal. When it finishes, it records a new seal. A
difference is recorded as tampered. The record stays, and every judged call
is blocked, until a person runs `phr-mcp seal reset`.

**Run `phr-mcp seal reset` once after turning the seal on in a project that
already has a log.** There is state and no seal yet, and that counts as
tampered. Otherwise the next judged call is blocked.

Where the seal is kept: run `phr-mcp seal status`. Its first line is
`seal: <path to the seal file>`. The default is a `phronesis/seals` folder
in your platform's state or local data directory.

`PHRONESIS_SEAL_DIR` moves it. Two things to get right:

- **Set it the same everywhere.** The hooks, the MCP server and your own
  `phr-mcp seal status` and `phr-mcp seal reset` each read the variable from
  their own environment. Set it where the agent host is started (the hooks
  and the server inherit it) and in the shell where you run the `seal`
  commands. If they disagree, each side keeps a separate seal. A write by
  the server then looks like tampering to the hooks, and your `seal reset`
  clears a seal the hooks do not use, so the block stays.
- **The hooks must be able to write the directory.** Each hook creates and
  locks a file there and rewrites the seal. If it cannot, `pre-check` blocks
  every judged call with a message such as `cannot open seal lock ...`. So
  a directory owned by another user, or a read-only mount, does not work
  when the hooks run as the agent's user.

#### Adding a rule while the pin is on

`rules.json` is pinned, so a hand edit blocks the next judged call. With the
guard pack the agent cannot write the file either. The intended order:

1. **Before the pin is on**: add your rules, then turn the pin on. The
   baseline includes them.
2. **After the pin is on**: a person edits `.phronesis/rules.json`, then runs
   `phr-mcp seal reset` in the project. Done before the agent's next call,
   nothing is blocked. Done after, the reset clears the block.

The agent should propose the rule and leave the edit to a person.

### Check that it works

No restart of the agent session is needed. You can run a hook by hand. It
only judges; it does not run the command or write the file.

For the guard pack, from the project root:

```sh
echo '{"session_id":"check","tool_name":"Write","tool_input":{"file_path":".phronesis/rules.json","content":"{}"}}' | phr-mcp pre-check
echo "exit $?"
```

Expect the `is a governance file` message and `exit 2`.

For a `write_scope` with the `block-change-outside-scope` rule, first leave a
modified or new file outside the scope, then:

```sh
echo '{"session_id":"check","tool_name":"Bash","tool_input":{"command":"git commit -m check"}}' | phr-mcp pre-check
echo "exit $?"
```

Expect `phronesis: BLOCKED — outside scope: <your file>` and `exit 2`.

For the seal, `phr-mcp seal status` should print the seal path and `intact`.

If you see a pin or seal message instead, something changed since the
baseline (your own edits, most likely). Run `phr-mcp seal reset` and try
again. If you set `PHRONESIS_SEAL_DIR` for the hooks, set it for these
commands too.

## Python import reporting

This needs only the scope file. For each changed `.py` file at a HEAD-moving
command, Phronesis parses the old (`HEAD`) and new versions with tree-sitter
and asserts:

- `change_imports(rel, module)` for each module the new version imports and
  the old did not. `import a.b` reports `a.b`; `from a import b` reports `a`
  and `a.b`; relative imports keep their dots (`..x`). This is read from the
  syntax tree. An import split over lines or hidden behind `if 1:` is found.
  The word `import` in a comment is not reported.
- `change_dynamic_load(rel, what)` for uses of the import machinery, such as
  `module:importlib`, `name:exec` or `attr:sys.modules`. Phronesis counts
  each kind of use in the old and the new version, and reports a kind when
  the new version has more of it. So one more `importlib` call is reported
  even in a file that already imported `importlib`.

A rule that refuses a commit importing a private module:

```json
{
  "id": "block-import-of-app-secret",
  "phase": "pre",
  "priority": 40,
  "when": [
    { "change_imports": ["?f", "app.secret"] }
  ],
  "then": { "block": "?f imports app.secret" }
}
```

A use of the machinery is not itself a violation, so a rule on
`change_dynamic_load` is better as a `warn` that asks for review.

Rhai predicate providers (project scripts in `.phronesis/predicates/*.rhai`
that emit facts of their own) get the same view as `event.imports` and
`event.dynamic_loads`, at commit time and on ordinary file-tool calls.

## What you will see

Every message below is printed on standard error.

- A **block** exits 2. The tool call does not run.
- A **warning** from `pre-check` exits 1. Phronesis does not stop the call.
- `post-check` only warns, since the tool has already run.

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

`post-check` prints the same seal message as a `phronesis: WARNING`. That
happens when the records were changed while the tool call itself was
running, after `pre-check` had passed it. The tamper is recorded, so the
next judged call is blocked by `pre-check`.

A broken scope file:

```text
phronesis: BLOCKED — invalid /path/to/project/.phronesis/scope.json: unknown field `oops`, ...
```

## Something is blocked: what to do

First read the message. There are two different cases.

### A rule blocked a commit

The message is the rule's own, such as `outside scope: src/app/core/x.py`,
`protected: docs/design.md`, or the guard pack's
`The change to be committed touches the governance file ...`.

Only that one command was refused. Nothing else is blocked, and
`phr-mcp seal reset` is not involved. The change is still on disk.

- **If the change should not be there**, undo it. The agent can do this
  itself, for example by restoring the file from `HEAD`. The next commit
  attempt is judged afresh.
- **If the change is legitimate**, a person decides. Either a person commits
  it from their own terminal, or a person widens `write_scope` (or removes
  the path from `protected`) in `scope.json`. If the pin is on, follow a
  scope edit with `phr-mcp seal reset`. Once the file is committed it is no
  longer in the change set.
- Remember the whole working tree is judged. The file named may have
  nothing to do with what the agent staged.

A person's own commits are not subject to any of this. Phronesis runs when
the agent host calls its hooks for a tool call. It installs no Git hook, so
`git commit` typed in your own terminal is not judged.

### The pin or the seal blocked everything

The message says `pinned governance files changed outside Phronesis` or
`Phronesis runtime state changed outside Phronesis`. Every judged call is
blocked, not only commits. A person clears it:

1. Find out what changed. `phr-mcp seal status` prints the seal location and
   each recorded tamper (`tampered: .phronesis/log.jsonl (changed)`), or
   `intact`. It exits 1 when something is recorded. For a pinned file, look
   at the file and its history (`git diff`, `git log`).
2. Decide whether the change is acceptable. Undo it if it is not.
3. Run `phr-mcp seal reset`. It accepts the project as it is now: it re-pins
   the governance files, clears the recorded tamper, and records a new seal.

Common causes that are not an attack:

- **A `git pull`, branch switch, merge, rebase or stash changed a pinned
  file** that Git tracks. Review what came in, then reset.
- **A person edited a governance file by hand**, such as `rules.json` or
  `.claude/settings.local.json`. Review the edit, then reset.
- **`phr-mcp init` was run again** and changed `rules.json` or the hook
  settings. `init` does not re-pin. Reset.
- **The project was copied, moved or restored from a backup.** The seal is
  filed outside the project under the project's path, so the copy has
  runtime state and no seal. The tamper reads `runtime state with no seal for
  this path (...)`. Reset once in the new location.
- **Sealing was switched on for a project with history.** Same message; reset
  once.
- **You changed or deleted `scope.json`.** The scope file is itself pinned.
  A pin and a seal that were already recorded stay in force when the file
  changes or disappears. Reset to accept the new scope file.
- **`PHRONESIS_SEAL_DIR` differs** between the hooks and the shell where you
  ran `seal reset`. Set it the same and reset again.

If `scope.json` exists but does not parse, fix it first: `seal reset` refuses
to run on a scope file it cannot read. A missing scope file is fine; it reads
as "feature off".

### Who may run `seal reset`

`seal reset` accepts whatever is there. Running it without looking defeats
the check. Run it yourself, after looking. Do not wire it into a hook.

Nothing in Phronesis enforces that only a person runs it:

- The command has no check for who is calling it.
- While a pin or seal block is in force, the agent's shell tool is blocked
  like every other judged call, so the agent cannot run it that way.
- When no block is in force, nothing stops it. No guard-pack rule matches
  `phr-mcp seal reset`. An agent could change a file and reset in the same
  shell command.

If that matters to you, add a rule of your own. It is a text match, so it has
ways around it too:

```json
{ "id": "block-agent-seal-reset", "phase": "pre", "priority": 100,
  "when": [ { "bash_command_code_matches": "phr-mcp\\s+seal\\s+reset" } ],
  "then": { "block": "Only a person runs phr-mcp seal reset." } }
```

## Switching it off

1. Delete `.phronesis/scope.json`. To switch off only the pin or only the
   seal, set that field to `false` or remove it instead.
2. Run `phr-mcp seal reset`.

Step 2 is needed only if the pin or the seal was on. Without it, the
recorded pin sees the scope file change and blocks, and the existing seal
keeps checking. The reset drops a pin and removes a seal that the scope file
no longer asks for, and prints a line for each, such as
`governance pin switched off: scope.json no longer asks for it`.

Deleting the file is safe for the reset: an absent scope file is not an
error. Only a file that is present and unreadable or invalid stops it.

Rules that use change-set facts can stay in `rules.json`. With no scope file
the facts are never asserted, so those rules never fire.

## What it does not do

- **It judges at commit time, not at write time.** A shell change is only
  seen when a HEAD-moving command runs. That check is a text match on `git`
  followed by `commit`, `cherry-pick`, `revert`, `merge` or `rebase` in the
  same command. A commit through an alias, a wrapper script, or a tool other
  than the shell is not seen.
- **It only sees what `git status` shows.** Ignored files, and anything under
  `.phronesis/`, are not in the change set. Files over 1 MiB or not valid
  UTF-8 are reported as `change_unreadable` instead of being read.
- **It judges the whole working tree.** It cannot tell which files a commit
  will include.
- **It asserts facts; rules decide.** Apart from the pin, the seal and a
  broken scope file, nothing blocks unless a rule uses the facts. Without the
  guard pack or your own rules, turning it on changes no verdict.
- **It does not judge people.** Only tool calls that reach the hooks are
  judged.
- **The pin accepts changes made through Phronesis.** The MCP tools
  `add_rule`, `remove_rule`, `extract_rules`, `save_rules` and
  `add_predicate_provider` re-pin. `pre-check` does not judge MCP tool calls,
  so no rule here stops the agent from calling them.
- **The pin and the seal do not stop reads or MCP tools.** They block judged
  calls: file tools, shell tools and `invoke_agent` on the direct/Claude path;
  `Bash` and `apply_patch` on Codex.
- **The seal is as strong as the place it is kept.** The hooks must be able
  to write the seal directory, and they usually run as the same user as the
  agent. An agent that rewrites the log and then rewrites the seal file to
  match leaves nothing for the seal to show. An agent that only deletes the
  seal is caught, because state with no seal is recorded as tampered.
- **Python import reporting is broad and has a blind spot.** A reported use
  of the import machinery means the file reaches for it. It does not mean
  the file loads anything forbidden. And one route is not seen at all: a
  name put together at run time and looked up through an object Phronesis
  does not watch, such as `globals()["__buil" + "tins__"]`.
