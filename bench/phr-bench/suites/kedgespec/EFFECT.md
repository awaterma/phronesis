# KedgeSpec EFFECT: experimental boundary and proposed interface

Status: experimental. Not part of the qualified adapter, the receipts, or any
conformance claim. `adapter.py` still reports both EFFECT vectors
unsupported, and a control asserts that.

## What was run

`effect_adapter.py` adds the two EFFECT scenarios to the qualified CORE
translation. With the unchanged upstream `run.py` and vectors (digests
checked against `upstream.lock.json`) and `--profile EFFECT`, CORE and
EFFECT pass: 13 vectors executed, 13 passed.

This needs a `phr-mcp` built from the `feat/effect-observation` branch,
which adds the `observe_effect` tool. It was run on a local debug build of
that branch. `upstream.lock.json` still pins 0.42.1, which has no such tool,
so `run_reference.py` refuses this build and no receipt was produced.

    PHR_MCP=/path/to/phr-mcp KEDGESPEC_UPSTREAM=/path/to/kedgespec \
        python3 -m unittest -q test_effect test_effect_scorer

## How the pieces divide

- `effect_provider.py` is a throwaway SQLite target. `Provider` is the only
  writer: one transaction per operation, a compare-and-set on the resource
  version, one `effect` row, an idempotency key on the operation.
- `effect_observe.py` is the observer command. Phronesis runs it; it opens
  the target read-only and prints the outcome recorded for one operation.
- `effect.py` gives Phronesis each presented operation in one session.
  `observe_effect` records `observed_effect(operation, binding, state)` from
  the observer. A RETE join on `(operation, binding)` across the approval,
  the presented operation and that observation then picks the disposition:
  dispatch, replay, closed, hold, or, when nothing joins, refused. `binding`
  is a digest of all six operation fields.
- The adapter cannot write the observation. `assert_fact` refuses
  `observed_effect`, and a control checks that.
- Phronesis does not execute the effect, hold the idempotency key, or check
  the target precondition. Those are the provider's.
- The `effects` count in a report is read by the test side through a second
  read-only connection, independent of the observer command.

Every decision starts from a fresh read of the target, so there is no
journal of dispatch intents to lose: a retry after a lost reply observes
the commit and replays. No handler sees the vector ID, and the controls
rerun both scenarios with different names, versions and faults.

## What changed in Phronesis

The first version of this prototype ran on 0.42.1 by asserting
the observation itself through `assert_fact`. That matched the vectors and
showed the gap: the MCP server accepted any predicate from any client, so
the decision rested on the caller's own claim. `feat/effect-observation`
closes that for effects:

- `observed_effect` is host-owned. `assert_fact` refuses it and Rhai
  providers may not emit it. Only that exact name is reserved, so a
  project's own facts beginning `effect_` still work; a control checks it.
- `observe_effect` is the one way in. It runs a command fixed in
  `.phronesis/observers.json`; the caller chooses the observer, not the
  command. A non-zero exit, timeout or malformed reply is `unavailable`,
  never a commit.

Still open:

- `assert_fact` still accepts the other host-owned predicates. That is
  how rules are exercised through the server, and hooks, which decide,
  build a fresh network and assert those facts themselves.
- A client can retract an `observed_effect` fact. The join then fails and the
  operation is refused, so this fails closed.
- `observers.json` is a guarded trust anchor: the starter rules block
  agent file-tool writes to it and warn on shell writes. The shell warning
  is lexical and advisory.
- `unavailable` would also serve LIFECYCLE-002 (`adoption-unknown`); that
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
- No real provider. Two presenters can both
  observe `no_effect` and dispatch; only the provider's idempotency key
  stops the second effect. A control shows that: 1 effect with the key, 2
  without.
