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

## Cases

The run used a seeded sample (seed 20261205) of 12 from the 49 SymPy cases
(of 71 in SWT-Bench Lite) whose dataset test the local scorer sees fail
before and pass after the dataset fix. The other 22 failed that control
here. Nobody inspected the 12 gold patches. The lock that names the cases
is produced by the `qualify` step and is not kept in this repository: no
dataset content, case list or patch hash is committed for this run.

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

## Limits

- The issues are public and the model may know them. Selection keeps only
  cases that run locally, which favours newer SymPy.
- The shell rules are lexical. A test file that rewrites source when run,
  or an unusual write idiom, is not refused; the scorer would still report
  the changed non-test file. A comparison such as `a > b.c` inside
  `python -c` is refused as a redirect.
- Changed tests are called directly, without SymPy's own runner, and the
  rest of the suite is not rerun.
- Isolation is a uid change and a network namespace, not a container.
