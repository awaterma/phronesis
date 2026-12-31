# Git-anchored action log

`.phronesis/log.jsonl` is a plain file that the agent's own user can edit.
With `git_log` on, every line appended to it also becomes a commit on a git
branch. The commits form a hash chain, so `phr-mcp log verify` can tell
when the file and the chain disagree, and a remote that refuses rewrites
makes the pushed part of the chain append-only.

This is tamper evidence, with limits. Read
[What it does not detect](#what-it-does-not-detect) before relying on it.

## Turning it on

Add `"git_log": true` to `.phronesis/scope.json`:

```json
{"version": 1, "git_log": true}
```

It works only inside a git work tree. When `git_log` is off and no chain
exists, nothing here runs: no git process is started, and an append does
one extra read of `scope.json` and a check for the chain's ref file.

The opt-in is sticky. The chain is in force when `scope.json` asks for it
**or** the chain's branch exists, so editing or deleting `scope.json` does
not switch it off. There is no command to switch it off; removing the
branch by hand does (see the limits).

Turn it on for a project with an empty log. Lines already in `log.jsonl`
when the chain starts are not in the chain and `verify` reports them as
`LINE_EXTRA`.

## Where the chain lives

One chain per `log.jsonl`: each clone, each linked work tree and each
project in a subdirectory has its own log, so each has its own branch,
`refs/heads/phronesis/log-<id>`.

`<id>` is the first 16 hex characters of the SHA-256 of two things: a random
identifier for the work tree, and the project's path inside it. The first
append writes the identifier to `phronesis-log-id` in the work tree's git
dir (`.git/`, or `.git/worktrees/<name>/` for a linked one). Git does not
copy that file, so a new clone starts a new chain and any number of clones
can push to one remote. `phr-mcp log status` prints the branch in use.

A directory copied with its `.git`, rather than cloned, keeps the
identifier. Delete `phronesis-log-id` and the project's `log.jsonl` files in
the copy before both are used with one remote.

A subdirectory project follows its own `scope.json`: turning the chain on
at the repository root does not turn it on there.

The chain is a branch on purpose. git's `receive.denyNonFastForwards` and
`receive.denyDeletes`, and branch protection on hosted services, apply only
to `refs/heads/*`. The cost is that the `phronesis/log-<id>` branches
show in `git branch` and are pushed by `git push --all`. Do not check them
out or commit to them. A branch named exactly `phronesis` makes git refuse
them, and every append then fails with a warning.

One commit per entry. Its tree is git's empty tree, its parent is the
previous entry's commit, and its author is
`phronesis <phronesis@localhost>`. The message is:

```
phronesis-log <seq>

<the entry's JSON line, without the newline>

Phronesis-Seq: <seq>
Phronesis-Entry-Sha256: <sha256 of the JSON line>
Phronesis-Head: <the project's HEAD at the time, or "none">
Phronesis-Rotated: <seq>
```

`Phronesis-Rotated` is present only on the entry that is the first line of
a fresh `log.jsonl` (first use, or just after the file rotated).

An append writes the line to `log.jsonl` under the file lock and, still
holding it, runs `git commit-tree` and then
`git update-ref <ref> <new> <old>` as a compare-and-swap, retrying up to
20 times if the ref moved. If the chain append fails, the line stays in
the file, the hook is not blocked, a warning goes to stderr
(`phronesis: WARNING — git log chain append failed: …`), and the next
`verify` reports the mismatch.

Every git call made by this feature sets `GIT_NO_REPLACE_OBJECTS=1`, so a
`git replace` of a chain commit is ignored.

### Rotation

`log.jsonl` rotates to `log.jsonl.1` at a size limit and an older `.1` is
overwritten. The chain is not rotated. `verify` reads from the
`Phronesis-Rotated` trailers which entries each file must hold: `log.jsonl`
holds everything from the latest such entry to the head, `log.jsonl.1`
holds everything from the one before it, and older entries are reported as
`not on disk: <n>`. The presence of a `.1` file on its own explains
nothing.

## Commands

### `phr-mcp log status`

```
ref: refs/heads/phronesis/log-4f0c1d9a7be35286
head: <sha>
seq: 12
opted in: true
```

| Exit | When |
|---|---|
| 0 | a chain exists, or the project is opted in (before the first append, `ref: none`) |
| 1 | no chain and not opted in; not inside a git work tree; or the head commit is malformed (`chain broken: …`) |

### `phr-mcp log verify`

Compares `log.jsonl` and `log.jsonl.1` with the chain. One line per
finding, `MISMATCH <kind> seq=<n> <detail>`, then `<n> mismatch(es)` and
exit 1. With no findings it prints `OK` and exits 0. When the chain is not
in force it prints `git log chain not enabled here`, `OK`, and exits 0.

| Kind | Meaning |
|---|---|
| `FILE_MISSING` | the chain has entries and neither log file exists |
| `REF_MISSING` | the project is opted in and the branch does not resolve, or `phronesis-log-id` is absent; also reported before the first append |
| `LINE_CHANGED` | a line differs from the chain entry at its position |
| `LINE_MISSING` | the chain has an entry with no line on disk |
| `LINE_EXTRA` | a line on disk has no chain entry |
| `CHAIN_BROKEN` | a commit whose trailers do not match its body, whose seq does not follow its parent's, that has more than one parent or a non-empty tree, or a first commit whose seq is not 1 |

### `phr-mcp log push <remote>`

Pushes the branch to `<remote>` under the same name. It never forces.
Prints `OK` and exits 0, or `PUSH_REFUSED: <git's message>` and exits 1.

### `phr-mcp log verify --remote <remote>`

Asks the remote what its chain head is now (`git ls-remote`), fetches that
commit, and compares it with the local head. A local copy of the remote's
ref that existed beforehand is not trusted. It runs whether or not the
chain is in force locally.

| Outcome | Meaning | Exit |
|---|---|---|
| `EQUAL` | same head | 0 |
| `AHEAD` | local has entries the remote lacks | 0 |
| `BEHIND` | local is an ancestor of the remote: rolled back, or the local branch is gone | 1 |
| `DIVERGED` | neither is an ancestor of the other: the chain was rebuilt | 1 |
| `NO_REMOTE_CHAIN` | the remote answered and has no chain | 1 |
| `REMOTE_ERROR: <git's message>` | the remote could not be reached or does not exist | 2 |

It compares heads only. It does not re-read the chain's contents; run
plain `verify` for that.

## A remote that refuses rewrites

On a bare remote you control:

```sh
git -C <remote> config receive.denyNonFastForwards true
git -C <remote> config receive.denyDeletes true
```

On a hosted service, protect the branches `phronesis/log-*` against force pushes and deletion. With that in
place a rewritten chain cannot replace the pushed one, by
`phr-mcp log push` or by a hand-run `git push --force`.

Push often. Only what has reached the remote is protected.

## What it detects

- Locally: an edited, removed, added, reordered or replayed line; a
  truncated or deleted file; a deleted branch while opted in; a branch
  pointed at a commit that is not a well-formed chain commit; a faked
  rotation; a `git replace` of a chain commit.
- Against a protected remote: a chain rolled back or rebuilt from an
  earlier point, including when the file was rewritten to match, and a
  local branch that was deleted.

## What it does not detect

Each of these is asserted as a passing test in
`crates/phronesis-mcp/tests/git_log_tamper.rs` or `tests/git_log.rs`, so a
change shows up.

- **A consistent local rewrite.** Rewriting the branch and the file
  together verifies clean locally. Only comparison with a protected remote
  shows it.
- **Deleting the branch and switching `git_log` off together.** Locally
  the chain is then simply not in force. `verify --remote` reports
  `BEHIND` if the chain was pushed.
- **Deleting `phronesis-log-id` and switching `git_log` off together.** The
  same as deleting the branch, and `verify --remote` can no longer tell
  which remote chain is this project's: it exits 1 with
  `no chain has been started here`. If the log is deleted too and logging
  continues, a new chain starts under a new name, and `verify --remote`
  reports `NO_REMOTE_CHAIN` until it is pushed. The old branch stays on the
  remote.
- **Entries since the last push.** They can be removed with no trace on
  the remote.
- **A remote that allows forced pushes or deletion.** It protects nothing.
- **A repointed remote.** `git remote set-url` to a decoy makes
  `verify --remote` compare with the decoy. Check the URL.
- **Forged entries added at the end.** Entries carry no signature. Anyone
  who can run git can append a well-formed entry to both file and chain,
  and it pushes as a fast-forward.
- **Blocked appends.** A lock file on the branch makes every chain append
  fail while the hook still passes; the lines land in the file only, and
  removing them afterwards verifies clean. The hook warns on stderr and
  does not block.
- **The hook does not verify.** Nothing checks the chain on each tool
  call; tampering is found when someone runs `verify`.

## Cost

One append with the chain on starts four git processes. Measured over 200
hook calls each on one machine: 

| `git_log` | Mean | Worst |
|---|---:|---:|
| off | 20.8 ms | 56.8 ms |
| on | 87.9 ms | 112.3 ms |

So the chain adds about 67 ms to each logged hook call. The measurement is
the ignored test `measure_append_cost_with_chain_off_and_on`.

`verify` reads the whole chain through one git process, so the number of
processes does not grow with the chain. The chain itself is never trimmed.

## Relation to the runtime-state seal

The seal (`phr-mcp seal`) notices that runtime state changed outside
Phronesis and blocks tool calls until a person resets it. It is kept
outside the project, filed under the project's path, and the same user can
delete it. The chain is kept in the repository, moves with it, and can be
anchored on a remote the agent cannot rewrite. They are independent; a
project can use either or both.
