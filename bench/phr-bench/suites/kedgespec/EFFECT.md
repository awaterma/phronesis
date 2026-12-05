# KedgeSpec EFFECT: experimental boundary and proposed interface

Status: experimental. Not part of the qualified adapter, the receipts, or any
conformance claim. `adapter.py` still reports both EFFECT vectors
unsupported, and a control asserts that.

## What was run

`effect_adapter.py` adds the two EFFECT scenarios to the qualified CORE
translation. With the unchanged upstream `run.py` and vectors (digests
checked against `upstream.lock.json`) and `--profile EFFECT`, CORE and
EFFECT pass: 13 vectors executed, 13 passed.

This used a `phr-mcp` 0.42.1 built locally from `ebab7e1`. Its digest is not
the one in `upstream.lock.json`, so `run_reference.py` refuses it and no
receipt was produced. Rerun with the locked executable before quoting it.

    PHR_MCP=/path/to/phr-mcp KEDGESPEC_UPSTREAM=/path/to/kedgespec \
        python3 -m unittest -q test_effect test_effect_scorer

## How the pieces divide

- `effect_provider.py` is a throwaway SQLite target. `Provider` is the only
  writer: one transaction per operation, a compare-and-set on the resource
  version, one `effect` row, an idempotency key on the operation. `Observer`
  reads the same file through a separate read-only connection. Every
  `effects` count and every reconciled outcome comes from `Observer`.
- `effect.py` asks Phronesis one question per presented operation: given the
  approved operation and the last observed state of that exact operation,
  is the disposition dispatch, replay, reconcile first, closed, or refused?
  It is a RETE join on `(operation, binding)` across `effect_approved`,
  `effect_presented` and `effect_state`, where `binding` is a digest of all
  six operation fields. If any field differs, no rule fires and the
  operation is refused before the provider is called.
- Phronesis does not execute the effect, hold the idempotency key, or check
  the target precondition. Those are the provider's.

No handler sees the vector ID, and the controls rerun both scenarios with
different names, versions and faults.

## What Phronesis needs

Matching the two vectors needed no engine change: `assert_fact`, `add_rule`
and `get_agenda` are enough. What is missing is the thing that would make
the result an observation and not a claim.

1. **A host-owned observation predicate.** The MCP server accepts
   `assert_fact` for any predicate from any client, with a free-text
   `source`. In 0.42.1 that includes `signal_pass`, `rule_overridden` and
   the `effect_state` fact this boundary decides on. An agent that is the
   MCP client can therefore assert its own "committed". The engine already
   has the right concept in two places: `reserved_predicates()` for Rhai
   providers and `FactSnapshot.host` versus `extensions` in
   `phronesis-governance`. The smallest change is to reserve an `effect_*`
   family the same way and refuse it on `assert_fact`.
2. **One observer entry point.** A pull `Lookup` the host registers:
   operation identity in; `committed(receipt)`, `rejected`, `no_effect` or
   `unavailable` out; provenance `Lookup`, never `Asserted`. This is the
   shape `lifecycle/outcome.rs` already has for one provider:
   `detect_commit` reads `HEAD` as ground truth, treats the exit code as a
   veto only, and `HeadProbe` separates `Head`, `Timeout` and `Unavailable`.
   Generalising that is the interface; Git becomes its first implementation
   and a disposable store its second.
3. **A durable intent record.** "Unknown" has to be written before dispatch
   and survive a crash of the caller. Here it is a dictionary in process
   memory, so that failure is not exercised.

`unavailable` is proposed but not built. It is also what LIFECYCLE-002
(`adoption-unknown`, `provider_observation: unreachable`) would need; that
vector was not attempted.

## What the scorer can and cannot show

- A program that prints fixed answers and touches nothing passes both
  vectors (`test_scorer_alone_accepts_fixed_answers`). Scorer agreement is
  necessary, not sufficient. The reports therefore carry an `evidence`
  field, and the controls below carry the weight.
- A provider that applies twice, with the replay decision removed, fails
  `unknown-outcome-reconciles` in the scorer with `effects: 2`. With the
  replay decision in place the same broken provider stays at 1.
- In `wrong-operation-binding` the presented version is stale for its own
  target, so the provider refuses it even with the binding removed. The
  scorer still fails that arm, but only on `admission`, which the adapter
  reports about itself; `effects` stays 0. The control that separates them
  puts the target at the presented version: the bound arm leaves 0 effects,
  the unbound arm 1.
- A fault before the commit reconciles to `NO_EFFECT` and the retry then
  commits once, so `UNKNOWN` to `COMMITTED` is not a constant.

## Before this becomes a result

- Label it a model. Upstream asks that effect results from a model be
  marked as such in the implementation identity; the current string,
  `bounded-no-effect-portable-adapter`, would be wrong for this arm.
- OBLIGATION and AGGREGATE depend on EFFECT. Merging this handler into the
  qualified adapter would turn the OBLIGATION profile to passed on the
  strength of a disposable-provider model. That run was not done here.
- No concurrent presenters, no caller crash, no real provider.
