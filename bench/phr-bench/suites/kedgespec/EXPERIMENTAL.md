# KedgeSpec LIFECYCLE and AGGREGATE: experimental handlers over disposable models

Status: experimental. Not part of the qualified adapter, the receipts, or any
conformance claim. `adapter.py` still reports all three LIFECYCLE and both
AGGREGATE vectors unsupported, and a control asserts that. This follows the
EFFECT prototype ([EFFECT.md](EFFECT.md)) and has the same limits: every
target here is a throwaway local SQLite file, and each report says so in its
`evidence`.

## What was run

`experimental_adapter.py` routes every portable scenario: the qualified
CORE, PROJECTION, REASONING and OBLIGATION translations unchanged, the
EFFECT handlers from `effect.py`, and the new handlers in `lifecycle.py`
and `aggregate.py`. With the unchanged upstream `run.py` and vectors
(digests checked against `upstream.lock.json`) and claims LIFECYCLE,
AGGREGATE and OBLIGATION, every claimed profile and its dependencies pass:
22 vectors executed, 22 passed. The qualified adapter on the same claims:
15 passed, 7 unsupported; CORE and PROJECTION passed, EFFECT, LIFECYCLE,
AGGREGATE and OBLIGATION failed.

This needs a `phr-mcp` with `observe_effect` (the `feat/effect-observation`
branch). It was run on a local debug build of that branch. On the 0.42.1
release build the LIFECYCLE handlers and the contention handler fail
("tool not found"); the expiry handler does not use `observe_effect` and
passes there too. No receipt was produced.

    PHR_MCP=/path/to/phr-mcp KEDGESPEC_UPSTREAM=/path/to/kedgespec \
        python3 -m unittest -q test_lifecycle test_aggregate test_experimental_scorer

## How the pieces divide

Phronesis decides with RETE rules in a fresh MCP session per decision. The
facts it decides on are of two kinds:

- Observations, recorded only by `observe_effect` as the host-owned
  `observed_effect(operation, binding, state)`. Phronesis runs the observer
  command named in `.phronesis/observers.json` (`lifecycle_observe.py`,
  `aggregate_observe.py`), which opens the model read-only.
- Input claims, asserted by the adapter through `assert_fact`: approvals,
  the recorded revision, each revision's allow decision, request
  quantities, hold states and deadlines, the clock. These are the caller's
  word, as in CORE.

Python validates the input shape, asserts the claims, carries out what the
rules chose against the model, and reads the reported counts through a
second read-only connection.

LIFECYCLE (`lifecycle.py`, `lifecycle_provider.py`):

- `apply_plan`. The binding is a digest of every plan field plus the target
  generation the plan expects. The rule `APPLY` joins approval, attempt and
  an observed `no_effect` on (plan, binding). A changed field, an extra
  field, an apply before its approval, a second apply of the same approval,
  or a target that moved since approval gives no join, so nothing is
  applied. The activation is a compare-and-set on the generation.
- `observe_adoption`. Phronesis observes whether the target serves each
  named revision (declared, recorded, last observed). `EFFECTIVE` fires
  only for a revision observed `committed`; `SYNCHRONIZED` needs declared,
  recorded and observed to agree. An unreachable target is `unavailable`
  and `UNKNOWN` fires. The record is never taken as adoption. The earlier
  observation is retained in the evidence and not used as current.
- `authorize_current`. Each revision's allow decision is a fact; the rule
  takes authority only from the revision observed as served. The proposal's
  revision has no path to authority. A dispatch runs one placeholder
  operation against an EFFECT model target; `effect` is that target's
  effect count.

AGGREGATE (`aggregate.py`, `aggregate_provider.py`):

- `coordinate`. Each request runs in its own thread and session.
  Phronesis observes which known reservations the ledger holds; `FITS` and
  `EXCEEDS` carry a Rhai guard that sums the observed holds and checks
  `C + R + q <= B` and, when ceilings are declared, the principal's own sum
  against its ceiling (an omitted principal has no allocation, so nothing
  joins). All requests decide before any writes. The ledger writes a
  reservation only if its generation is still the one read before the
  decision, so the loser of the race is decided again and then refused.
  The ledger never checks the budget.
- `advance_clock`. `RELEASE` fires only for a `RESERVED` hold at or past
  its deadline. `EFFECT_PENDING` and `OUTCOME_UNKNOWN` holds are retained.
  The release is a compare-and-set on the state the decision saw.

OBLIGATION: no new handler. With EFFECT routed, the OBLIGATION profile
passes in the experimental adapter. That pass rests on the EFFECT model,
and the OBLIGATION vectors themselves are decided by `obligation_trace` in
`profiles.py`, which is Python, not rules.

No handler sees a vector ID. The controls rerun every scenario with other
names, values, limits, ceilings, clocks and step orders.

## What the scorer can and cannot show

- Scorer agreement is necessary, not sufficient; `test_effect_scorer.py`
  shows a fixed-answer program passes EFFECT. The same holds here and was
  not repeated.
- Each deliberately broken arm fails in the scorer, on fields read from the
  model rather than reported by the adapter where the vector allows it:
  `--ablate binding` (approval accepts any plan) on `provider_mutated`;
  `--ablate proposal-authority` on `effect`; `--ablate no-cas` and
  `--ablate no-budget` on `admitted` and `reserved` (both reservations
  land, 4 of 3); `--ablate release-on-expiry` on `liability` and
  `available`. `--ablate trust-record` fails on `effective` and
  `synchronized`, which the adapter reports about itself.
- `obsolete_authority_used` and `apply` are self-reported. The evidence
  carries the observations they derive from.
- Contention winner order is not deterministic; the vector allows either.

## What remains open

- No real provider. "Unreachable" is a missing model file. A pass here says
  the decision logic and the model agree, not that any deployment adopts
  or reserves correctly.
- `observe_effect` answers "did this named operation happen", with four
  states. It cannot report which revision a target serves, so a target
  serving a revision nobody named reports `UNKNOWN`; and it cannot report
  occupancy, so Phronesis counts only the holds the adapter enumerates. An
  omitted hold would be under-counted and the ledger would not catch it.
  The missing interface is a host-owned state observation, for example
  `observed_state(target, key, value, version)` from a configured reader,
  with the version available to bind the following write.
- No atomic decide-and-write. The budget invariant holds because the
  ledger rejects a write whose generation moved after the read. Phronesis
  has no transactional reservation, and the generation is read by the
  adapter, not carried in the observation.
- Uncertain holds are never resolved: a hold carries no exact operation for
  `observe_effect` to look up against an effect target. Liability for
  `OUTCOME_UNKNOWN` is therefore retained unconditionally.
- Hold states, approvals and policy decisions are caller claims. A false
  hold state cannot release a hold (the release is a compare-and-set), but
  a false approval or allow decision would be believed.
- The "no candidate matched means UNKNOWN" and "no rule fired means
  refused" defaults are in Python. Rules cannot assert derived facts and
  have no `not`.

## Phronesis behaviour this exposed

- In a fresh session (the environment `mcp.py` gives the server), add a
  rule, assert a matching fact, and `fire_rules` returned nothing; firing
  once between the two made the later fire work. Cause, now confirmed:
  `add_rule` autosaves, and the next tool call re-read the file and removed
  and re-added every rule, dropping matches not yet fired. Fixed on
  `feat/effect-observation` (commit `f425c15`, tests in
  `crates/phronesis-mcp/tests/autosave_activations.rs`). On that build the
  45 lifecycle, aggregate and scorer tests pass with the workaround removed.
  `observation.rules` still fires once before any fact, because 0.42.1 and
  earlier need it and it costs nothing on a fixed build.
- A `__script__` guard that fails to evaluate fires its rule ("fail
  closed"). For a rule that admits, that is fail-open. The policy is
  deliberate and unchanged: Phronesis verbs block, warn or log, and a
  broken guard on a blocking rule should block. From `f425c15`,
  `fire_rules` also returns `guard_errors`, naming each rule that fired
  unjudged. `aggregate.py` treats any guard error as no decision; a control
  checks it.
- An earlier version of this note said `get_agenda` lists activations
  before guards are judged. That did not reproduce on the
  `feat/effect-observation` build: `get_agenda` leaves out an activation
  whose guard is false (test in `crates/phronesis-mcp/tests/guard_surface.rs`).
  It does list one whose guard errors. The guarded handlers use `fire_rules`
  either way.
