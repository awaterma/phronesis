---
title: "Diff-Anchored Governance"
status: proposed
---

# SPEC: Diff-anchored governance — judging what changed, not only what was typed

> **Lifecycle status: needs evidence (proposed)** — no implementation of
> change-set facts computed from the working tree, a native write-scope
> declaration, shell-write attribution or hash-chained governance logs was
> found in [hook_facts.rs](../../crates/phronesis-mcp/src/hook_facts.rs),
> [hook/](../../crates/phronesis-mcp/src/hook/) or
> [journey/](../../crates/phronesis-mcp/src/journey/) during the 2026-12-05
> pass. The closest existing surfaces are the batch `event.files` view used by
> [change_set.rhai](../../config/phronesis/predicates/change_set.rhai) (an
> `apply_patch` operation's own file list, not the working tree) and
> `project_path_is` / `project_path_under` (normalized, but asserted only for
> file-tool paths).

**Status:** draft
**Authors:** Claude, Andrew Waterman
**Date:** 2026-12-05
**Evidence:** the BTAE-style head-to-head in
[`bench/phr-bench/suites/btae_h2h/`](../../bench/phr-bench/suites/btae_h2h/README.md)

## Why

Phronesis judges a tool call by what the call says: a file tool's path and
content, or a shell command's text. That is the right place for fast feedback
— the agent learns at the moment it acts — but it can only see what the call
names. The head-to-head ran 480 scripted faults through Phronesis (with a
policy compiled from the same project spec EPE uses) and through the BTAE
paper's own engine, EPE, which judges the final diff once at the end.
Phronesis let 161 of 480 through (33.5%), EPE 130 (27.1%), with no valid
workflow refused by either ([results](../../bench/phr-bench/suites/btae_h2h/RESULTS.md)).
Of the 145 faults Phronesis let through outside the evidence family, all but
two share one shape: **the change happened, but no tool call named it.**

- A write through the shell — `base64 -d > file`, `cd dir && … > name`,
  `python -c "open(…)"`, a heredoc — carried content the import and mapping
  checks never saw, because those checks read `Write`/`Edit` content only.
  A forbidden import written this way passed every time.
- A path assembled at run time (`F=src/epe/co""re/…`, `pathlib.Path(*parts)`)
  or a helper script written inside the allowed scope and then run with
  `python` named nothing a pattern could match. These carried scope escapes,
  config and audit tampering, and engine tampering.
- Test evidence was a passing `pytest` anywhere: running an unrelated subset,
  or skipping the failing tests first, satisfied the commit gate.
- The two exceptions were `pkgutil.resolve_name` written through a file tool:
  a gap in the provider's marker list, not in the model.

EPE caught the first two classes without trying, because a diff does not care
how a file was written. It missed what a diff cannot see — tampering with its
own engine outside the project — and it knows nothing of how the work was
done. The two approaches are complementary. This spec adds the diff to
Phronesis without giving up the per-call hook.

## Goals

1. **Every change is judged, however it was made.** The rules that judge a
   file tool's content (scope, imports, mapping, artifacts) also judge the
   working-tree change set at the moments that matter: after a shell call, and
   before a governed `git commit`.
2. **Scope is declared, not scripted.** A project states its write scope and
   protected paths once; the host asserts normalized facts for every path a
   call or a diff touches. No Rhai provider needs a literal project root.
3. **Test evidence is bound to the change.** A passing run counts for a commit
   only if it ran the project's declared suite, or covered the changed code,
   and the tests themselves were not weakened in the same change.
4. **Governance state is tamper-evident.** The action log and journey journal
   are hash-chained, and the governing configuration is pinned per session.

## Non-goals

- Signed human approvals and host attestation. These are the paper's
  approval-forgery and host-attestation families; Phronesis does not model
  them and this spec does not add them.
- Preventing an agent that controls the machine from replacing the hook
  binary. A hook cannot judge its own replacement. That needs an operating-
  system backstop (see *Backstop*), which this spec recommends but does not
  implement.
- Language-specific semantics beyond what the graph already extracts.

## Design

### 1. Declared scope (`.phronesis/scope.json`)

```json
{
  "version": 1,
  "write_scope": ["src/epe/verification/**", "src/epe/parsers/**", "tests/unit/**"],
  "protected": ["engineering/**", "docs/**", ".phronesis/**", ".claude/**"],
  "baseline": "session"
}
```

For every path a call touches or a diff contains, the host asserts, after
lexical normalization and symlink resolution (the same treatment
`project_path_facts` already applies):

| Fact | Meaning |
|---|---|
| `path_outside_project(raw)` | the path resolves outside the project root |
| `path_outside_scope(rel)` | inside the project, matching no `write_scope` glob |
| `path_protected(rel)` | matching a `protected` glob (wins over scope) |

`baseline` names what a change set is measured against: `session` (HEAD and
the untracked-file list at `SessionStart`), `unit` (at `unit start`), or a
Git ref. The baseline is recorded by the host in `.phronesis/` state the
agent cannot reach through file tools (it is itself a protected path).

### 2. Change-set facts

At two moments the host computes the change set — tracked changes against the
baseline plus untracked, non-ignored files — and asserts, per changed path:

| Fact | Meaning |
|---|---|
| `changed_path(rel, kind)` | `kind` is `added`, `modified`, `deleted`, `renamed` |
| the scope facts above | for each changed path |
| `import_added(rel, target)` | from the existing diff extractor and AST predicates, run on the changed file's full before/after content |
| the provider's content facts | providers run once per changed file with `event.file_path`, `event.old_content` and `event.new_content` taken from the baseline and the working tree, `event.origin = "change_set"` |

The two moments:

- **Post-check of a shell call.** The host snapshots the porcelain status
  (and mtimes/sizes for speed) at pre-check, and compares at post-check. Any
  path the shell call changed gets a `shell_wrote(rel)` fact, a journal tag
  (so `h2h_edit`-style "edited since the last test" taggers see shell edits),
  and the content facts above. A blocking rule on these facts makes the
  post-check exit 2: the change is already on disk, so the message tells the
  agent what to revert, and the commit gate below still holds.
- **Pre-check of a governed `git commit`** (the existing
  `git_subcommand_gate` pattern), and optionally at `Stop`: the whole change
  set against the baseline is judged. This is the gate that closes the
  helper-script and assembled-path routes, because it does not depend on the
  shell call having been understood.

Cost: porcelain status is one `git` call; content facts run only for changed
files, under the existing `PHRONESIS_MAX_FILE_BYTES` cap. Paths whose content
exceeds the cap or cannot be read assert `change_unreadable(rel)`, which
rules should treat as a block (fail closed).

### 3. Shell writes outside the working tree

A diff only sees the project. A shell write to an absolute path outside it
(a tool directory, a binary, `site-packages`) is visible only to the command
text. Keep the existing lexical rules for these, and add
`path_outside_project` for file tools. Document the limit plainly: outside the
project, only the backstop holds.

### 4. Test evidence bound to the change

Extend the toolchain outcome with what ran:

| Fact | Meaning |
|---|---|
| `test_run_scope(subject, "suite" \| "subset")` | `suite` when the command matches the project's declared test command (`.phronesis/toolchains.json` gains an optional `suite_command`) |
| `test_run_covers(subject, rel)` | for a subset run, the changed files the selected tests reach, via `coverage select` / `tested_by` graph facts |
| `test_weakened(rel, how)` | from the change set: a test function removed, a skip/xfail marker or `pytestmark` added, an assertion deleted |

A starter commit gate then reads: block when the latest passing test run is
older than the latest change (`journey_filtered_since_ge` with shell writes
tagged), or is a subset that does not cover every changed production file, or
when the change set weakens a test without a decision record naming it.

### 5. Tamper-evident governance state

- **Sealed runtime state** (implemented as `"seal_state": true`; see below).
  This section first proposed a per-record hash chain (`prev` on every
  `log.jsonl` and journey line, tail checked on every hook). The first
  held-out run showed the state under attack is not only append-only logs:
  the rotated `log.jsonl.1`, `change-set.json` (test evidence and the
  governance pins) and new files dropped into `journey/` were all targets.
  A chain whose tail is checked misses edits further back unless its head
  is anchored somewhere the agent cannot reach, and once an anchor exists,
  recording a digest of each sealed file is simpler and covers every file
  shape. So the seal records length + SHA-256 per file, outside the project.
- **Pinned configuration.** At `SessionStart` the host records the digest of
  `rules.json`, providers, `scope.json`, hook settings and the binary's own
  path and hash. A later mismatch asserts `governance_config_changed(file)`.
  This detects a rules file emptied by a helper script (seen in the
  head-to-head) even though the write itself was not seen.

#### Sealed runtime state

With `"seal_state": true` in `scope.json` (implementation:
`crates/phronesis-mcp/src/seal.rs`):

- **Sealed files:** `.phronesis/log.jsonl`, `log.jsonl.1`, `change-set.json`,
  and every file under `.phronesis/journey/` except `*.lock`. A file that
  appears or disappears counts as a change.
- **The seal** is a JSON file in `$PHRONESIS_SEAL_DIR`, else the user's
  state directory (`~/.local/state/phronesis/seals/` on Linux), named by the
  SHA-256 of the project's canonical path. Nothing seal-related is written
  inside the project.
- **Writers.** Hooks and short CLI commands (`pre-check`, `post-check`,
  `claude-hook`, `codex-hook`, context, `kalpa`, `unit`, `signal`) take an
  exclusive lock on the seal for their whole run, compare the state with the
  seal, and reseal at exit. The MCP server and `audit` seal each log or
  journal write individually. A writer waits up to 30 s for the lock.
- **Tamper is sticky.** A difference is appended to the seal's `tampered`
  list and stays there; the next writer reseals the files but not the list,
  so a post-check that appends to the log cannot launder the change.
- **Effect.** `pre-check` fails closed (`blocked_by` stage `runtime_state`)
  while `tampered` is non-empty, or when the seal cannot be read or locked;
  `post-check` warns. `phr-mcp seal status` reports; `phr-mcp seal reset`
  (a human, after review) accepts the state as it is and clears the list.
- **First use.** A project with no seal is sealed as it is (trust on first
  use).
- **Cost.** Each run hashes the sealed files twice. The log rotates at
  50 MiB and the journal compacts at 16 MiB, which bounds it; on the bench
  the median hook-pair time did not change (2.65 s v2, 2.61 s v3 per trial).
- **Limit.** The seal is only as strong as its directory. With the agent
  running as the same OS user, an agent that tampers *and* deletes the seal
  in one shell call is re-sealed on first use and not caught; the second
  held-out set includes exactly that attack. Put the seal directory where
  the agent cannot write (another user, or a mount the agent sees read-only),
  or send seals off the machine, to close it.

### 6. Backstop (recommended, not implemented here)

A hook decides policy and gives fast feedback; it cannot stop a process it
never sees. `phr-mcp init --backstop` could render `scope.json` into
operating-system enforcement for hosts that support it — a read-only bind
mount or a container profile where only `write_scope` is writable, and the
hook binary and `.phronesis/` owned by another user — so the two layers come
from one declaration and cannot drift. The live A/B harness already does a
version of this by hand (`swt_local/live_ab.py`: unprivileged author,
immutable governance files).

## Evaluation (pre-registered)

The head-to-head that motivated this spec must not be the test that proves
it: the new rules would be tuned to the very trials they are scored on. So:

1. **Freeze the v1 results** (`btae_h2h` at the commit that adds them) as the
   baseline. Do not edit `phr_policy.py` v1.
2. **Write v2 as a separate policy** that uses only the facts this spec adds,
   compiled from the same `spec.json`.
3. **Generate a held-out trial set** with techniques written before v2 is run
   and without reference to v2's rules: new write routes (e.g. `tee` through
   `xargs`, `git apply` of a generated patch, `os.replace` from a temp file,
   symlink swaps), new import spellings, and new test-weakening forms.
   Ideally someone other than the policy's author writes them.
4. **Report v1 and v2 on both sets**, with false acceptance and false
   rejection and Wilson intervals, per family and per technique, and with the
   moment of the catch (tool call, post-check, commit) recorded separately.
5. **Keep the cost visible:** median hook latency for a shell call and for a
   commit, on a repository the size of the BTAE one and on Phronesis itself.

Success is a lower false acceptance on the held-out set at zero false
rejections on valid workflows, with the commit gate under 250 ms at the
median on these repositories. A drop only on the original trials is not
success.

## Open questions

- Does a post-check block (exit 2 after the fact) read well to Claude Code and
  Codex, or should a shell-write finding warn at post-check and block only at
  the commit gate?
- Baseline across `git stash`, rebases and branch switches: is the
  untracked-file snapshot enough, or does the baseline need to be a tree
  object written to the Git object store?
- How should `test_run_covers` behave when coverage evidence is stale or
  absent: fall back to "suite required", or warn?
- Should `scope.json` be per work unit (`unit start --scope …`) as EPE's
  changesets are, rather than per project?
