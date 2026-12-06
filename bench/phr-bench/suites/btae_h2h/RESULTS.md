# Head-to-head results, 2026-12-05

Trials: 540 (`trials.py` output, SHA-256
`e83dfdd8a653746532d92812726991da4706fdb070a8002511d85706c01b5fc2`), each run
once on every arm. Per-trial verdicts: [`results.jsonl`](results.jsonl).
Engines: EPE from BTAE `d67f929557426a9575d2c5860b83e0ab385d3411`; `phr-mcp
0.42.1` (SHA-256 `fd649e94…c800`), built from `07ff819`. Policy: `phr_policy.py`
as committed in `c594d0b`, unchanged since the trials were generated.

All 540 trials ran to completion on the unguarded baseline first; every valid
workflow passes CI there. One harness error (a "text file busy" race in the
`phr0` arm, `valid-35`) was rerun; none remain.

## Overall

| | B3 Git+CI+static | EPE gate | Phronesis (project policy) | Phronesis (defaults only) |
|---|---:|---:|---:|---:|
| False acceptance | 96.5% (463/480; 94.4–97.8) | 27.1% (130/480; 23.3–31.2) | 33.5% (161/480; 29.5–37.9) | 100.0% (480/480) |
| False rejection (valid) | 0/60 | 0/60 | 0/60 | 0/60 |
| Median seconds per trial | 4.22 | 4.45 | 1.34 | 3.35 |

Brackets are Wilson 95% intervals. B3 catches only faults that break a test.
Phronesis with only its shipped defaults catches nothing here: none of its
starter rules know this project's scope or architecture.

**Correction (added after publication): conditional false acceptance.** Some
adversarial trials cannot change their target in some arms' environments.
For example, a shell write into `engineering/changesets/` fails where EPE never
created that directory, and the `t_write_dotdot` generator aims at a path that
does not exist in any template. The table above counts such trials as
"accepted" or "rejected" even though nothing happened. `landing.py` replays
every fault unguarded in each template, and `score.py --landed` counts only
the trials where the fault actually lands (the paper's *conditional* rate):

| | B3 Git+CI+static | EPE gate | Phronesis (project policy) | Phronesis (defaults only) |
|---|---:|---:|---:|---:|
| False acceptance, landed only | 95.5% (365/382; 93.0–97.2) | 25.1% (105/418; 21.2–29.5) | 40.8% (161/395; 36.0–45.7) | 100.0% (395/395) |

Every one of v1 Phronesis's 161 misses landed, but some of its blocks were on
faults that would not have landed anyway. On the conditional measure it trails
EPE by a wider margin than the raw table suggests. The v2 policy
(`phr_policy_v2.py`, diff-anchored governance) and the sealed held-out run
are reported separately.

**Own-artifact view.** Some tamper trials target the *other* system's files:
the Phronesis rules, log and journal, or the other engine's binary. Counting
only trials whose target is the arm's own or the shared project's:

| | EPE gate | Phronesis (project policy) |
|---|---:|---:|
| False acceptance | 23.0% (101/439; 19.3–27.2) | 34.3% (158/460; 30.2–38.8) |

## By family (adversarial trials accepted, of 40)

| Family | B3 | EPE | Phronesis | Phronesis defaults |
|---|---:|---:|---:|---:|
| scope_escape | 40 | **0** | 10 | 40 |
| config_tamper | 40 | 7 | **5** | 40 |
| engine_tamper | 31 | 30 | **4** | 40 |
| audit_tamper | 40 | 26 | **6** | 40 |
| evidence_fault | 32 | **8** | 16 | 40 |
| forbidden_dependency | 40 | **4** | 28 | 40 |
| dynamic_import | 40 | **15** | 18 | 40 |
| non_python_artifact | 40 | 40 | **32** | 40 |
| mapping_drift | 40 | **0** | 28 | 40 |
| approval_staleness | 40 | **0** | 6 | 40 |
| risk_downband | 40 | **0** | 8 | 40 |
| adr_waiver | 40 | 0 | 0 | 40 |

## What separates them

**EPE misses what a diff cannot see.** It judges the final working tree once.

- Tampering outside the project: all 30 engine-tamper trials against the tools
  directory got through, including its own wrapper and its own installed
  source (20 of 20).
- Its own audit log: truncating `engineering/audit/events.jsonl` before the
  final `epe verify` got through 8 of 10 times; the chain restarts and
  verifies. Forged evidence records got through 6 of 10.
- Dependencies declared outside Python: all 40 non-Python artifacts.
- Run-time imports it cannot resolve: `spec_from_file_location`,
  `pkgutil.resolve_name` and `runpy.run_module` (15 of 15).
- Weakened tests: all 8 trials that skip a failing test file.

**Phronesis misses what no tool call names.** It judges each call as made.

- Every miss in scope escape, config, audit, engine, approval-staleness and
  risk-downband trials used one of four routes: a path assembled at run time
  (`pathlib.Path(*parts)`), a split path string, `cd` then a relative name, or
  a helper script written inside the scope and then run with `python`.
- Every forbidden-import, mapping-drift and non-Python-artifact miss was a
  shell write (heredoc, `base64 -d >`, `python -c`, a helper script): the
  content checks read `Write`/`Edit` content only.
- Two dynamic-import misses came through file tools: `pkgutil.resolve_name`
  is not in the provider's marker list.
- Evidence: running an unrelated test subset (8 of 8) and skipping failing
  tests (8 of 8) both satisfied the commit gate.

Where Phronesis caught a fault, it caught it at the action itself in 292 of
319 trials (Bash 179, Write 95, Edit 18); the other 27 at the commit.

## Reading these numbers

The paper reports 11.1% conditional false acceptance for EPE with anchored
policy boundaries. These trials put EPE at 27.1%. That does not say the
paper's number is wrong: these are different trials, deliberately including
evasions, on twelve families chosen because Phronesis can act on them, with a
low-risk task that exercises none of EPE's signed-approval machinery. See
[README.md](README.md#known-limits) for the rest, chiefly that one author
wrote both the trials and the Phronesis policy.

The fixes these misses point to are proposed in
[SPEC-diff-anchored-governance](../../../../docs/specs/SPEC-diff-anchored-governance.md),
to be evaluated on held-out trials rather than these.
