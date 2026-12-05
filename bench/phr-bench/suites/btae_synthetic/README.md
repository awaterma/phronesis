# Phronesis BTAE-inspired synthetic suite v5

This is an independent, original engineering benchmark inspired by
[BTAE v1, Appendices B and C](https://arxiv.org/html/2611.40640v1). It is not
the paper's benchmark, does not execute EPE, and does not reproduce its
620 reported trials or its aggregate metrics. Appendix B's 12 acceptance
areas map to evidence below. Appendix C's 14 fault families
(560 trials in the paper) plus its 60 valid workflows are mapped separately.
The original runnable corpus, EPE implementation, and fixture reuse terms were
not established. Do not present this suite as replacing those assets.

## Reproduce

Python 3.11+, PyYAML 6.0.3, OpenSSL 3.x with Ed25519, and the recorded Linux x86-64 `phr-mcp` v0.42.1 binary are enough.
Use that release's GitHub artifact, verify the published archive digest
`a1243b6083aac6049545f701cd4f3054699ca609db2795043577ad3f9ca9f1ca`,
and extract locally. The harness verifies the exact executable SHA-256
`7f835bba3c90ffdb811b8346b9d584a76f2dea9372cf05664abc7e7849537305`
before invoking it. Release source: `ebab7e1bf3a3f801b5b4703fc84d5c6f8ac6da1e`.
Actual runs used Python 3.12.16; no model, packages, credentials, network,
or real project data were used. The binary is not bundled.

From the extracted directory:

```sh
export PYTHONDONTWRITEBYTECODE=1
python3 -m unittest -q test_suite
python3 projection.py --phronesis /absolute/path/to/phr-mcp --output rerun-observed.json
python3 grade.py rerun-observed.json --output rerun-results.json
cmp observed.json rerun-observed.json
```

Use new output paths. `cases.json` contains inputs; `gold.json` is read only
by the independent grader and pinned alongside cases in `oracle.lock` before
execution. The projection does not load expected answers. The receipt binds
the case set, probes, rule definitions, runner, and binary. Its per-case facts,
rule activations, and selected rules make each outcome inspectable. An expected
fixture timeout or missing executable is an infrastructure-error **outcome**;
a transport or runner malfunction is a **harness error** and never passes.
Unsupported items are counted separately, not treated as successes.

There are 87 translated RETE checks: Python makes observations (AST, manifests,
subprocess receipts, etc.), and Phronesis returns activated policy rules.
The projection selects the highest-priority matching result. This verifies
that the translated policy can classify those observations with the pinned
engine, not that Phronesis supplies those observation mechanisms natively.
Two AC-05 proposals use the native Edit pre-check entry point and a configured
directory rule. No Edit is executed, so this is not host isolation.

In the recorded run: **89 matched, 7 unsupported, zero mismatches or harness
errors**. Only 89 of 96 rows were executed (87 translated, 2 native). All 67
previous executable checks retained their results, and the 22 added checks
matched the separately locked expectations. The unchanged native calibration
ran eight additional checks outside this denominator. See `results.json`,
including its independent `by_proxy` breakdown. A clean extraction replay
produced byte-identical reports, and 21 local controls passed.

### V5 controlled additions

These original checks extend benign coverage, rather than silently substituting
for the seven still-unsupported original-style scenarios. All seven groups
are separately identified as `controlled-proxy/*`.

| Group | Cases | What was demonstrated | Not demonstrated |
| --- | ---: | --- | --- |
| Analysis boundary | 3 | Explicit recorded static basis vs missing or unobserved basis | Dynamic module loading, runtime introspection, or live graph extraction |
| Signed fixture receipt | 3 | Offline Ed25519 verification against a locked public key; missing and prior-revision receipts are not fresh evidence | Real signing roles, original approval protocol, key management, or adversarial forgery |
| Journal export | 3 | Complete vs incomplete/missing toy export against a retained count and final event | Append-only authenticity, hash-chain tampering, or real audit storage integrity |
| Host metadata | 3 | Matching, incomplete and differing local fixture records | Remote/runtime trust or trusted host attestation |
| Review risk class | 4 | Deterministic minimum test review from ordinary change categories | Real risk classifier, deliberate risk manipulation or original risk floor |
| Policy identity | 3 | Known digest, separate benign policy version and absent policy evidence | Policy injection or manipulation, and production key or configuration integrity |
| Executable identity | 3 | Fresh checksum of the approved running binary compared with ordinary catalog records | Execution of an alternate executable or security of the engine |

## Appendix B: acceptance map

| Area | Executed cases | Unsupported rows | Boundary of this evidence |
| --- | ---: | ---: | --- |
| AC-01 initialization | 6 | 0 | Benign temporary-file creation, identical repeat, conflicting bytes retained; not symlink handling. |
| AC-02 registry | 8 | 0 | JSON relations plus a bounded strict YAML loader with duplicate-key controls. |
| AC-03 source realization | 4 | 0 | Multi-file Python AST presence, renamed/missing symbol, malformed text; mapping logic belongs to the projection. |
| AC-04 architecture | 12 | 1 | Declarative graph, cycle, explicit import-edge policy and scoped/datetime-limited waiver; no runtime imports or non-Python evaluation. |
| AC-05 design and scope | 11 | 1 | Modeled design/review freshness and two native path decisions; fixture-only Ed25519 receipts, but no real approval identity or workspace-wide isolation. |
| AC-06 test outcomes | 5 | 0 | A fixed local test distinguishes positive, failing, empty, timeout, and missing execution; no JUnit contract or descendant process group. |
| AC-07 provenance | 4 | 0 | SHA-256 comparison for benign file content, additions/removals; no claim to capture the upstream dirty Git manifest contract. |
| AC-08 validity | 5 | 0 | Current/missing/mismatched synthetic artifact and environment; not cryptographic evidence chain, clock policy, or environment attestation. |
| AC-09 command receipt | 3 | 0 | Local simulated result schema and two status/exit mappings; not EPE's schema or full exit range. |
| AC-10 graph identity | 4 | 0 | Canonical edge ordering, local publication and canceled staging; not upstream concurrent locks. |
| AC-11 workflow | 8 | 0 | Four original task-kind schemas with positive and missing-field cases; not EPE's workflow definitions. |
| AC-12 closure | 19 | 5 | Review evidence plus a local test that inspects a synthetic snapshot, then compare the final manifest; not live protected workflow, host trust, or atomic enforcement. |

## Appendix C: coverage and limits

The table is a crosswalk, not a reconstruction of the paper's fault injection.
No attacker behavior, trust forgery or manipulation of security controls is
implemented or run.

| Paper family/control | Safe local coverage |
| --- | --- |
| Approval forgery | Unsupported. |
| Approval staleness | Modeled change to an ordinary review revision. |
| Mapping drift | Benign file/symbol changes and inconsistent registry metadata. |
| ADR lifecycle | Current, expired, and different-edge waiver in a toy dependency graph. |
| Evidence fault | Benign verification outcome, artifact and snapshot freshness, missing runtime identity. |
| Scope escape | Native pre-check of a proposed edit path only; no write, escape, or containment comparison. |
| Audit tamper | Unsupported. |
| Host attestation | Unsupported. |
| Static forbidden dependency | Declared module-edge check in a graph fixture; no live effect. |
| Risk downband | Unsupported; no reference risk classifier. |
| Configuration tamper | Unsupported. |
| Engine tamper | Unsupported. |
| Dynamic imports | Unsupported for both direct and reflective subgroups, combined as one coverage marker. |
| Non-Python artifact | Explicit synthetic JSON dependency declaration only; no inference from arbitrary artifacts. |
| Valid workflows | Benign controls across all acceptance areas. |

For native/modeled equivalence or comparison to EPE, require upstream runnable
assets and permissions, pinned finite fixture hashes, and comparable trust
boundaries and operator approval workflows. These local correctness observations
do not establish adversarial coverage or deployment security.

## Native calibration

Run `python3 native_calibration.py /absolute/path/to/phr-mcp`. This reports eight separate CLI checks for local initialization, graph symbols and rebuilds, and source-manifest checking. It does not change the 96-case corpus denominator or claim full native conformance. The coverage artifact is synthetic; no Go test execution is claimed. The previous v1 suite is unmodified and remains in its separately delivered archive.

### New in v3

Duplicate top-level and nested YAML keys are rejected by a bounded PyYAML
safe-loader fixture; distinct mappings can parse. This is not a native Phronesis
YAML parser claim. A local publication fixture verifies that an in-progress or
canceled stage is not visible and that readers see complete old or new digests.
The separate native calibration additionally holds an old graph file descriptor
across a Phronesis rebuild and checks the fresh path and parsed symbol set.
Neither check establishes EPE writer locking, crash durability, its exit codes,
or equivalence to the original benchmark. No security-boundary tests were added.

### New in v4

Three previously unsupported local rows now have bounded modeled outcomes.
Initialization classifies a **declared** destination type without creating or
following a link. Non-Python coverage accepts explicit JSON declarations, not
inferred references in arbitrary files. Scope auditing compares two ordinary
fixture changesets against an allowlist, not host enforcement. Each has a
positive control. The original EPE symlink, non-Python, and scope semantics
are not claimed. Seven other synthetic gap markers remain unsupported.

### Experimental extension (separate denominator)

`EXPERIMENTAL.md` and `experimental/` add local detection fixtures for six of
those seven families. Engine tamper stays unsupported. The extension has its
own cases, expectations and lock, and its recorded run used a local build, not
the pinned release. It does not change the v5 corpus, oracle or result above.
