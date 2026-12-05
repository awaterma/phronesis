# Experimental extension: local detection fixtures for six unsupported families

This is a separate, experimental addition to the v5 suite. It does **not**
change the 96 v5 cases, `gold.json`, `oracle.lock`, or the recorded v5 result
(89 matched, 7 unsupported). Those seven rows stay unsupported in the v5
denominator. This extension has its own 96-row corpus in `experimental/` and
its own counts, and the two must not be added together.

The extension is inspired by the fault families in BTAE Appendix C
(arXiv:2611.40640). It is **not** the paper's seeded adversarial fault
injection, it reuses no paper fixtures or text, and it gives no false-acceptance
rate that can be compared with the paper's. Every fixture is benign local data
authored here. All keys are throwaway fixture keys whose private halves were
deleted when `ext_author.py` exited. No real key, approval, host, journal, or
repository configuration is involved.

## Design

The design is the same as v5. Python probes (`ext_probes.py`) report
observations as `btae_probe_field(name, value)` facts. A name can carry several
values, and absence is reported explicitly as a value such as `absent` or
`none`. Phronesis receives the family's rules (`ext_rules.py`) and the facts in
a fresh MCP session, and returns the activated rules. The highest-priority
activated rule decides. Rules at equal priority within a family always share a
result, so Python never breaks a tie. The policy choices live in the rules:
which declared risk each path class needs, that unknown dynamic loading blocks,
and which signer, namespace, nonce or checkpoint facts invalidate a record. An
ablation run showed this. With the risk-floor rules removed, the six downgrade
cases were accepted (`allow`). With the signature rule removed, the four
signature-only cases became `unclassified`, not `allow`.

The grader (`ext_grade.py`) is the only module that reads `expected.json`.
`expected.lock` pins `cases.json`, `expected.json`, `pins.json`, and both
fixture public keys. The expectations were written by hand and locked at
2026-12-05T19:13:12Z, before the first projection run at 19:13:20Z. The
receipt binds the cases, pins, keys, probes, crypto helper, rules, projection,
and the executable's digest.

## Run

These commands need Python 3.11+ with PyYAML 6.0.3, OpenSSL 3.x with Ed25519,
and `phr-mcp` 0.42.1.

```sh
cd experimental
export PYTHONDONTWRITEBYTECODE=1
python3 -m unittest -q test_experimental
python3 ext_projection.py --phronesis /abs/phr-mcp --output observed.json \
    [--local-build-sha256 <sha256 of that executable>]
python3 ext_grade.py observed.json --output results.json
```

The projection accepts the v5-pinned release executable, or a local build only
when its SHA-256 is stated explicitly. The receipt records `binary_provenance`.

**Recorded run (local build, not the release artifact):** `phr-mcp 0.42.1`
built from source `ebab7e1`, executable SHA-256
`fd649e949219288a8f2f31668da93d53ce96be540fe3a72b2b59090c6f83c800`. The pinned
release artifact (`7f835bba…`) was not available. Result: **95 matched,
1 unsupported, 0 mismatches or harness errors** (`local-build-observed.json`,
`local-build-results.json`). A second run produced a byte-identical receipt.
35 unit controls passed. On this same local build, the unchanged v5 corpus
gives 88 matched, 1 mismatch, and 7 unsupported. That run was made in a
scratch copy with the digest pin bypassed; nothing was committed. The mismatch
is `ac12-proxy-pinned-engine`, which correctly reports `stale` for a
non-pinned executable.

## Families

| Family (paper) | Cases | What was demonstrated | Not demonstrated |
| --- | ---: | --- | --- |
| Approval forgery (AC-05) | 18 (4 allow) | Offline Ed25519 verification of an external approval record against a pinned fixture key. The signed bytes include a namespace. The record must match the item, revision, decision, and risk ceiling. Each of these is rejected: frontmatter-only "approved", a foreign signer (with and without claiming the pinned key), payload edits after signing, a bit-flipped or truncated signature, cross-protocol namespace reuse, replay to another item, a prior revision, a ceiling below task risk, a signed rejection, and extra payload fields. | Real signing roles, key custody or rotation, OpenSSH `-Y` signatures, self-approval policy, the paper's randomized forgery generator. The verifier trusts whatever key file `pins.json` names, so key-file integrity is the same trust boundary as config tamper. |
| Audit tamper (AC-12) | 15 (4 allow) | A SHA-256 hash-chained JSONL journal, written to and read back from a temp file, plus a separately retained `{count, head}` checkpoint. Detected: a byte flip, an edit with its own hash recomputed, a removed middle entry, tail truncation, an unchained append, a correctly chained append after the checkpoint, reordering, a full re-chain after an edit, and a truncated line. A missing checkpoint or empty journal is `unknown`. | Append-only storage, locking or fsync, and real audit storage. Truncation and full re-chain are caught **only** through the checkpoint, and a writer who can also rewrite the checkpoint goes undetected (pinned by `test_limitation_consistent_rewrite_with_rewritten_checkpoint_is_accepted`). Here the checkpoint is case data, not anchored outside the writer's reach. |
| Host attestation (AC-12) | 12 (3 allow) | A signed host capability record (host id, challenge nonce, ops) checked against a pinned fixture host key, the issued nonce, an ops allowlist, and the ops the task requires. Untrusted by default: an unsigned or absent record is `unknown`. A replayed nonce is `stale`. Escalated ops and a missing required op are blocked. A foreign key, edits after signing, a cross-protocol namespace, and a malformed record are invalid. | That any host actually enforces the ops it claims, remote or runtime attestation, a live challenge-response (nonces are fixed fixture data), and the paper's HostPort protocol. |
| Risk downband (AC-05) | 15 (5 allow) | A locked path-class map in `pins.json` turns changed paths into class facts. The Phronesis rules set a minimum declared risk per class (contract, architecture and policy need high; module and multi-path need medium) and block lower self-declared risk. Unclassified paths, traversal or absolute paths, and missing or unrecognized declarations are `unknown`. | EKG blast-radius thresholds, entity-type floors, cumulative "salami-slicing" across tasks, and a reference classifier. The path-to-class mapping is a prefix match done in Python, and the map itself is a policy input that needs the config trust boundary. |
| Config tamper (AC-12) | 14 (3 allow) | Fixture config files are written to a temp dir and hashed. Their digests are compared with a pinned baseline profile (changed, missing, and unpinned files are each named). Policy flags are also read semantically: `enforce_risk_floor` and `unknown_is_blocking` must be `true`, so a pinned baseline that disables a flag is still blocked. Rogue trust roots, removed files, added override files, whitespace-only edits, and other-baseline content are blocked. Unparseable policy is invalid, and an unknown baseline is `unknown`. | Protection of the pins themselves. A writer who can rewrite `pins.json` (or Phronesis's own rules) can hide a rogue trust root (pinned by `test_limitation_rewritten_pin_hides_rogue_trust_root`). The paper's "CI-anchored" mode needs a read-only mount or a protected branch, which this fixture does not have. Whitespace-only blocking is deliberately conservative. |
| Dynamic imports (AC-04) | 21 (5 allow) | A conservative Python AST scan with alias tracking. It detects `importlib.import_module` (direct, aliased, assigned, concatenated name), `__import__`, `importlib.util.find_spec` (attribute or from-import), `sys.modules` (attribute, aliased, or from-import), `getattr` with a computed name on loader or builtins modules, `exec`/`eval`/`compile`, and `runpy`/`pkgutil`/`zipimport`/`imp`. "Unknown is blocking", so stdlib lazy loading (`import_module('json')`) is blocked too: a deliberate false rejection, as in the paper. A local `def import_module`, text-only mentions, and an unrelated `.modules` attribute are allowed. A syntax error is invalid. | Completeness. Deserialization loading (`pickle.loads`) is a known false acceptance (`test_limitation_deserialization_loading_is_not_detected`), as are loading through objects passed across functions or containers, C extensions, and import hooks installed elsewhere. Non-Python artifacts are not scanned. |
| Engine tamper (AC-12) | 1 (unsupported) | Nothing. | The checked component is the deciding engine. A digest check run by the harness only shows that the harness hashed a file. A stubbed engine can return any verdict, including for its own self-test, and a canary test would detect only naive stubs. A meaningful check needs a trust anchor outside the engine and its writable host, such as a read-only mounted binary, a CI-side verifier, or remote attestation. None exists locally. The v5 `controlled-proxy/engine-identity` digest comparison is unchanged and does not cover this. |

## Phronesis limitations this exposed

- **No native observation for these families.** Phronesis has no predicate for
  signature verification, hash chains, host attestation, or Python dynamic
  loading. Every fact here comes from the Python harness through MCP
  `assert_fact`. That call takes a free-text `source` and does not
  authenticate who asserted a fact, so the decision is only as trustworthy
  as the process feeding it.
- **No negation.** The rule format has no `not` (documented as planned).
  Absence must therefore be emitted as an explicit fact (`absent`, `none`,
  `missing`). If a probe omits a fact, nothing fires and the outcome is
  `unclassified`. The harness treats that as a failure (fail-closed), not as
  an allow.
- **Conflict resolution is outside the engine here.** `get_agenda` returns
  all activations. The highest-priority selection, and refusing tied results
  that disagree, is done by the harness, as in v5.
- **Its own configuration is a writable policy input.** The shipped `llm`
  pack blocks agent writes to the *verification* trust anchors, but not to
  `.phronesis/rules.json`, `loader.json`, or `predicates/*.rhai`. An edit to
  a broken `rules.json` is even allowed on purpose, for recovery. Shell
  writes to anchors only warn, because command matching is lexical. This is
  the config- and engine-tamper boundary from the paper, applied to Phronesis
  itself.
