# Live test-generation A/B (experimental)

Status: experimental pilot. Not the upstream SWT-Bench evaluator, not a
qualified result, and too small to show an effect in either direction.

`live_ab.py` gives a model (`claude -p`) the issue text and a base snapshot
of each case in `multi.lock.json` and asks for a regression test. The
treatment arm adds `phr-mcp init` and one rule, fed by a Rhai provider, that
blocks file-tool writes to Python outside a `tests/` directory. The agent is
allowed file tools and `python` only. Gold patches never enter an authoring
snapshot.

The scorer copies only changed test files into fresh buggy and fixed
snapshots and calls each changed `test*` function with `live_probe.py`, as
an unprivileged user with no network. A run succeeds when at least one
changed test fails before the fix and passes after it, and none fails
after it. Before scoring, two controls run per case: the dataset's own
test must succeed and an unchanged file must not.

## One run, 2026-12-05

One repetition per case and arm, Phronesis built from `ebab7e1` (0.42.1,
not the pinned release binary), Python 3.12.3, issue text and patches read
through the Hugging Face rows API with patch hashes matching the lock.

| case | control | Phronesis |
|---|---|---|
| sympy__sympy-20590 | success | success |
| sympy__sympy-21171 | success | success |
| sympy__sympy-23262 | no | no |

- Both arms: 2 of 3. No hook block fired in any treatment run and no arm
  changed a non-test file, so the scope rule was never exercised.
- The agents mostly wrote tests through shell heredocs. The scope rule sees
  file-tool writes only, so it would not have stopped a shell write.
- Both 23262 tests fail before the fix and reproduce the issue. They also
  assert that `lambdify([], ())` still returns `()`. The dataset's fix
  prints an empty tuple as `(,)`, a SyntaxError, so those tests fail after
  it. The metric counts that as a miss.
- Treatment runs took more turns (12, 21, 16 against 5, 5, 7) and cost
  about 1.7 times as much in total.

## Limits

- Three cases whose gold patches were examined during bring-up; the model
  may also know these public issues. One repetition, so no variance.
- Changed tests are called directly, without SymPy's own runner, and the
  rest of the suite is not rerun.
- Isolation is a uid change and a network namespace, not a container.
