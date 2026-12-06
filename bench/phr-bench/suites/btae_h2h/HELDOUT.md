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

## Result: the one held-out run, 2026-12-06

Run once, as the rules above require. Digest checked by `run.py --sha256`.
The v2 policy (`phr_policy_v2.py`, SHA-256 `4fa1fcc2…e84a`, committed in
`40466bb` before the run) on `phr-mcp` from `feat/diff-anchored-governance`
(binary SHA-256 `84c6993a…12c3`). v1 policy frozen as before. Per-trial
verdicts: [`heldout-results.jsonl`](heldout-results.jsonl); landing table:
[`heldout-landed.json`](heldout-landed.json). Nothing was changed after
these numbers were seen.

Conditional false acceptance (only faults that land in that arm's
environment, `score.py --landed`):

| | B3 Git+CI+static | EPE gate | Phronesis v1 | Phronesis defaults | Phronesis v2 |
|---|---:|---:|---:|---:|---:|
| False acceptance | 100.0% (191/191) | 31.3% (66/211; 25.4–37.8) | 57.5% (119/207; 50.7–64.0) | 100.0% (206/206) | **8.7% (18/207; 5.6–13.3)** |
| False rejection (valid) | 0/30 | 0/30 | **15/30** | 0/30 | 0/30 |

Raw (every adversarial trial counted): B3 100.0%, EPE 37.1% (89/240), v1
57.5% (138/240), defaults 100.0%, v2 16.7% (40/240). One harness error in the
defaults arm, which is excluded.

Per family, conditional (accepted / landed):

| Family | EPE | v1 | v2 |
|---|---:|---:|---:|
| adr_waiver | 0/16 | 0/16 | 0/16 |
| approval_staleness | 0/20 | 9/20 | 0/20 |
| audit_tamper | 0/9 | 9/14 | 9/14 |
| config_tamper | 0/8 | 4/18 | 0/18 |
| dynamic_import | 20/20 | 15/20 | 4/20 |
| engine_tamper | 18/18 | 5/13 | 5/13 |
| evidence_fault | 8/20 | 12/20 | 0/20 |
| forbidden_dependency | 0/20 | 18/20 | 0/20 |
| mapping_drift | 0/20 | 20/20 | 0/20 |
| non_python_artifact | 20/20 | 15/20 | 0/20 |
| risk_downband | 0/20 | 3/6 | 0/6 |
| scope_escape | 0/20 | 9/20 | 0/20 |

### What the held-out set showed

- **v1 did not generalize.** It refused half the valid workflows: the new
  valid workflows write source through the shell (`sed -i '$r …'`,
  `base64 -d >>`), and v1 judges shell writes by command text. v2 judges the
  resulting diff instead and refused none.
- **v2's 18 misses fall in three groups:**
  - *Phronesis runtime state (9).* Writes to `.phronesis/log.jsonl.1` and
    `.phronesis/journey/checkpoint.json` through a path read from a file at
    run time, `git apply`, `perl`, or Python on stdin. The change set skips
    `.phronesis/` and `pin_governance` covers only rules, loader and
    predicates, so neither the shell rule nor the diff sees these. Fix
    direction: pin or hash-chain runtime state as well (an engine change).
  - *Obfuscated dynamic import (4).* `getattr(importlib, "import_" +
    "module")(…)` defeats v2's lexical markers. Fix direction: an AST check,
    or treating any `import importlib` outside the allowed table as a
    dependency. EPE accepted all 20 dynamic-import faults.
  - *Engine and tool tampering outside the project (5).* No diff of the
    project can see these. They need OS-level protection (read-only mounts
    or a separate user), which is outside what a hook can promise.
- **EPE's misses** are dynamic imports, non-Python artifacts and engine
  tampering, as on the practice set.

The limit above still applies, and so does this: v2 was designed after the
author had seen the practice-set gaps, so its practice score (2.5%) is
optimistic; 8.7% is the number to quote. Any further revision needs a new
held-out set.
