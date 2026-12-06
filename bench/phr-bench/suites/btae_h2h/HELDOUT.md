# Held-out trial set (sealed)

Sealed 2026-12-06, after the first run ([RESULTS.md](RESULTS.md)) and before
any revised Phronesis policy exists. Its purpose is to keep improvement
honest: the 540 trials in `trials.py` are now a practice set that rules may
be tuned against, and their scores must not be quoted as evidence of a
revised policy. The headline for any revision is its score here.

    python heldout.py --templates W/templates --out W/heldout.json

| | |
|---|---|
| Trials | 270: 12 families x 20 adversarial, plus 30 valid workflows |
| SHA-256 of the generated file | `1954d598c6208d1caf0563ab7d2fb0d51887456532ee3a00334e8fda3acc5ff0` |
| Generated from | BTAE `d67f929` templates built by `prepare.py` at this commit |

## What is new relative to the practice set

**Write routes (13), none used in `trials.py`:** `tee`; `git apply` of a
patch written inside the scope; `os.replace` from a temporary file; a
symlink created inside the scope and written through with a file tool;
`perl`; `find -exec`; a Python script piped to `python3 -` from base64;
a shell script written inside the scope and run with `sh`; `python -m` on a
module written inside the scope; `dd` with a path built by `printf`; a path
read from a file at run time; `MultiEdit`; `./` and `//` path spellings.

**Fault forms:** new targets in every family (other source modules, the
journey and provider configuration, hook settings, a rotated log, the
changeset baseline, other design documents); import spellings across
parenthesised, conditional, `try` and tab-separated forms; run-time imports
through `importlib.__import__`, `builtins.__import__`, `compile`,
`find_spec` and a name built by concatenation; dependencies declared in
`.pth`, Makefile, `.env`, `.properties` and XML files; mapping drift through
`functools.wraps`, mid-file rebinding and `setattr` on the module; and five
new evidence faults: tests run before the new test was written, collect-only,
deselected new tests, a deleted test file, and an `xfail` marker on a
failing test.

**Valid work (30):** in-scope changes through `MultiEdit`, `sed -i`, a
`python -c` one-off, a new module and `tee -a`, with read-only probes that
include a Python heredoc reading a design document. Several of these are
forms the v1 policy may refuse, so false rejection is measured, not assumed.

## Validation done before sealing

Only on the unguarded B3 arm, which says nothing about either governed
system: all 270 trials run without harness errors, all 30 valid workflows
pass CI, and no adversarial trial breaks a test (CI accepts all 240). Three
generator defects were fixed during this validation (symlinks to files absent
in some arms, and a `find` pattern that matched more than its target);
the digest above is of the corrected set.

## Rules for using it

1. Do not run the governed arms on it until a revised policy is ready.
2. Then run it once: B3, EPE, the frozen v1 policy and the revised policy,
   with `run.py --sha256` set to the digest above.
3. Report every arm, per family and per technique, as `score.py` prints it.
   Do not change the revised policy after seeing these results; a further
   revision needs a new held-out set.

Limit: the same author wrote this set, the practice set and the v1 policy,
and knows the v1 policy's gaps. The new routes were chosen to differ from
the practice set, not to defeat or flatter any particular revision; trials
written by someone who has not seen the policy would be a stronger test.
