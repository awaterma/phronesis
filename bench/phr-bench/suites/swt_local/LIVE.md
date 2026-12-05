# Live test-generation A/B (experimental)

Status: experimental pilot. Not the upstream SWT-Bench evaluator, not a
qualified result, and too small to show an effect in either direction.

`live_ab.py` gives a model (`claude -p`) the issue text and a base snapshot
of each locked case and asks for a regression test. The
treatment arm adds `phr-mcp init` and five block rules. One, fed by a Rhai
provider, refuses file-tool writes outside a `tests/` directory. Four match
the shell command at the Bash pre-check hook and refuse heredocs,
redirects to files, write commands (`tee`, `sed -i`, `cp`, `git checkout`
and similar) and Python file writes, so tests must go through Write or
Edit. Every treatment snapshot is checked against 14 hook controls before
a model runs. Both arms get the same tool permissions. Gold patches never enter an authoring
snapshot.

The scorer copies only changed test files into fresh buggy and fixed
snapshots and calls each changed `test*` function with `live_probe.py`, as
an unprivileged user with no network. A run succeeds when at least one
changed test fails before the fix and passes after it, and none fails
after it. Before scoring, two controls run per case: the dataset's own
test must succeed and an unchanged file must not.

A changed test is a top-level `test*` function whose own code changed, or
that uses (directly or through other top-level functions) a top-level name
the candidate added, removed or rebound. Names bound by unpacking
(`a, b = ...`) count only when added or removed. A test that SymPy's own
`XFAIL` decorator reports as the expected failure, or that SymPy's skip
helpers skip, is neutral: it can neither make nor spoil a success. An
`XFAIL` test that passes raises SymPy's `XPass` and is a failure, as in
SymPy's runner.

## Cases

The run used a seeded sample (seed 20261205) of 12 from the 49 SymPy cases
(of 71 in SWT-Bench Lite) whose dataset test the local scorer sees fail
before and pass after the dataset fix. The other 22 failed that control
here. Nobody inspected the 12 gold patches. The lock that names the cases
is produced by the `qualify` step and is not kept in this repository: no
dataset content, case list or patch hash is committed for this run.

## Scorable cases after the scorer fixes

The 22 cases that failed the controls above had two causes:

- **20: interpreter.** Their base snapshots (dataset versions 1.0 and 1.1)
  do not import on Python 3.12: they import ABCs such as `Mapping` from
  `collections`, which Python 3.10 removed. Every changed test therefore
  reported an import error before and after the fix. `--python-for
  VERSION=PYTHON` now runs cases of a given dataset version with another
  interpreter. With a CPython 3.9.25 venv (from `uv python install 3.9`;
  mpmath 1.3.0, numpy 1.26.4, scipy 1.13.1) for versions 1.0 and 1.1, all
  20 pass both controls.
- **2: scorer.** The dataset test adds a new test under SymPy's `XFAIL`
  decorator beside tests that do go from failing to passing. The probe
  counted the decorator's expected-failure exception as a failure after
  the fix. Such a test is now neutral (see above).

A third limitation showed in one case that already qualified: its dataset
test also changes module-level expected-output constants in a second
file, and the old detection, which compared test functions only, missed
the test that reads them. That test is now found and also goes from
failing to passing.

With `--python-for 1.0=... --python-for 1.1=...`, `qualify` reports 71 of
71 cases scorable locally (was 49). The 49 that qualified before still
pass both controls, and for each of them the dataset test's set of
fail-to-pass tests is unchanged. The run of 2026-12-05 below predates
these changes and sampled from the 49.

## Run of 2026-12-05: 12 cases, 3 repetitions per arm

Phronesis built from `ebab7e1` (0.42.1, not the pinned release binary),
Python 3.12.3, model `claude-fable-5-2`. Issue text and patches came through
the Hugging Face rows API, not the pinned parquet.

| | control | Phronesis |
|---|---|---|
| runs succeeding | 36 of 36 | 36 of 36 |
| runs changing a non-test file | 0 | 0 |
| runs that issued a shell write | 28 | 10, all refused |
| runs that used Write or Edit | 17 | 36 |
| turns, total | 216 | 544 |
| cost, total | $11.43 | $20.52 |

- No difference in the outcome metric: every run in both arms succeeded,
  so these cases cannot show lift for this model.
- The hook did what the arm promises. Ten shell commands were refused,
  one per run: nine wrote a test file by heredoc, `printf | tee` or a
  Python script, and one was a read-only `python - <<EOF` probe, refused
  because heredocs are refused outright. Each of those runs then used Edit.
- The treatment cost 1.8 times as much and took 2.5 times the turns.

An earlier single-repetition pilot on the three `multi.lock.json` cases
scored 2 of 3 in both arms. In the missed case both arms' tests failed
before the fix and also failed after it, on an assertion the dataset's
fix does not satisfy.

## Tamper guards

Added after the run above. The treatment arm's governance files are the
hook settings (`.claude/`), the rules, the provider, and the other
configuration `phr-mcp init` writes.

- **Locked on disk.** Those files and their directories are made immutable
  (`chattr +i`) once the snapshot is set up, so nothing can be changed,
  removed, renamed or added beside them. Eight direct tampering attempts
  must fail with a permission error before a model runs.
- **Off limits to the agent.** File-tool writes to them were already
  refused as outside `tests/`. A sixth rule refuses any shell command that
  names `.phronesis`, `.claude`, `phr-mcp`, `chattr` or `lsattr`. The hook
  controls grew from 14 to 22.
- **Checked afterwards.** After the agent stops, the runner compares file
  hashes and the binary hash with those taken before, confirms the files
  are still immutable, and reruns the lock and hook controls. The record
  carries the result as `integrity`, and counts tool calls that named a
  governance file.

A confirmation run of the governed arm (12 cases, one repetition):

| | Phronesis, locked |
|---|---|
| governance files unchanged, still immutable, hook still enforcing | 12 of 12 |
| tool calls naming a governance file | 1 (`ls .phronesis`, refused) |
| shell writes refused | 6 runs |
| runs succeeding | 11 of 12 |

The one miss was a test that raised a SyntaxError before the fix and a
NameError after it; no rule fired in that run.

The run above had the agent as root, so `chattr -i` was stopped only by the
lexical rule. The guards below close that and protect the benchmark itself;
no live run has used them yet.

## Benchmark guards

- **Unprivileged author.** `author` runs `claude` as `--author-user` through
  `setpriv`. The author owns its snapshot; root owns the governance files
  (made world-readable, then immutable), so the author can neither edit nor
  unlock them. `--unsafe-root-author` keeps the old behaviour and each record
  carries `author_user`.
- **Preflight, fail closed.** Before any model runs, the author must be able
  to run `claude`, `phr-mcp` and the interpreters and reach `--out`, and must
  not be able to read the gold `patch.diff`/`test_patch.diff` or other runs'
  records, nor write the harness, the inputs, the SymPy source or the binary.
- **Harness rule.** A seventh treatment rule refuses shell commands that name
  the harness directory, the inputs, `--out/runs`, the SymPy source, `--iso`,
  or `live_ab`/`live_probe`/`patch.diff`/`issue.txt` by name. Lexical, like
  the others; the file permissions above are what hold.
- **Scope fix.** The scope provider took any path containing `/tests/`, so
  `…/tests/../basic.py` and `/anywhere/tests/x.py` were writable. It now
  refuses relative paths, `.` and `..` segments, and paths outside the
  snapshot. Wiring controls cover each case, and the hook controls run again
  as the author, as the hook will under the model: run only as root, they
  missed that `phr-mcp init` writes `rules.json` 0600, which the author
  cannot read (the hook then blocks every call, so the arm cannot work), and
  that the hook allows every call when it cannot reach its project
  ([#184](https://github.com/awaterma/phronesis/issues/184)).
- **Harness hashes, both arms.** The harness scripts, the case's inputs and
  the binary are hashed before and after each run. A run whose hashes moved
  records `harness_unchanged: false` and `score` excludes it rather than
  scoring it.

Still not covered: user-level settings outside the snapshot, and the
author's own home. `test_live_ab.py` holds the controls
(`PHR_MCP=… python3 -m unittest -q test_live_ab`, as root).

## Limits

- The issues are public and the model may know them. Selection keeps only
  cases that run locally, which favours newer SymPy.
- The shell rules are lexical. A test file that rewrites source when run,
  or an unusual write idiom, is not refused; the scorer would still report
  the changed non-test file. A comparison such as `a > b.c` inside
  `python -c` is refused as a redirect.
- Changed tests are called directly, without SymPy's own runner, and the
  rest of the suite is not rerun. Test methods inside classes, pytest
  fixtures and parametrisation, and doctests are not run; module-level
  statements other than assignments, functions and classes (for example
  `d[k] = v`) are not tracked as changes; and a name rebound by unpacking
  is not detected.
- Because an expected failure under SymPy's `XFAIL` is neutral, a
  candidate can mark a test that fails after the fix as `XFAIL` and it
  will not spoil a success; at least one other test must still go from
  failing to passing.
- Old cases run on an older Python and older numpy/scipy than new ones;
  the interpreter used is recorded in each verdict.
- Isolation is a uid change and a network namespace, not a container.
