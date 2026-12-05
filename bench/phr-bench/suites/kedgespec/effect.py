"""Experimental EFFECT boundary over a disposable provider.

Not wired into the qualified adapter. Needs a Phronesis build with the
`observe_effect` tool; 0.42.1 does not have it.

For every presented operation Phronesis does two things in one session:

1. `observe_effect` runs the configured observer, which reads the target
   through its own read-only connection, and records the host-owned fact
   observed_effect(operation, binding, state). This adapter cannot assert
   that fact itself; `assert_fact` refuses it.
2. A RETE join on (operation, binding) across the approval, the presented
   operation and that observation picks the disposition. If the presented
   operation differs from the approved one in any field, no rule fires.

Because every decision starts from a fresh read of the target, there is no
journal of dispatch intents to lose: a retry after a lost reply observes the
commit and replays instead of dispatching. Two presenters that both observe
no_effect before either dispatches are stopped only by the provider's
idempotency key.
"""
import json
from pathlib import Path
import sys
import tempfile

from effect_provider import FAULTS, FIELDS, Observer, Provider, ReplyLost, binding, create
from mcp import MCP
from profiles import report, unsupported

STATES = {"no_effect": "DISPATCH", "committed": "REPLAY", "rejected": "CLOSED",
          "unavailable": "HOLD"}
OUTCOMES = {"committed": "COMMITTED", "rejected": "REJECTED", "no_effect": "NO_EFFECT",
            "unavailable": "UNKNOWN"}
OBSERVER = Path(__file__).with_name("effect_observe.py")
EVIDENCE = {"provider": "disposable-sqlite", "effects_read_by": "separate read-only connection",
            "observed_through": "phronesis observe_effect",
            "model": "local disposable target; not a production system"}


def symbol(value):
    return "s-" + str(value).encode("utf-8").hex()


def observe(engine, path, operation):
    """Have Phronesis read the target for this operation and record what it saw."""
    state = Path(engine.root.name) / ".phronesis"
    state.mkdir(exist_ok=True)
    (state / "observers.json").write_text(json.dumps({"observers": [
        {"id": "target", "command": [sys.executable, str(OBSERVER), str(path)]}]}))
    return engine.call("observe_effect", {"observer": "target",
                                          "operation": symbol(operation["operation"]),
                                          "binding": binding(operation)})


def decide(path, approved, presented, *, replay=True):
    """One Phronesis session: observe, then pick the single disposition."""
    with MCP() as engine:
        engine.call("list_rules", {})
        bound = [("operation_approved", "?operation", "?binding"),
                 ("operation_presented", "?operation", "?binding")]
        if replay:
            for name, verdict in STATES.items():
                engine.rule(verdict, [*bound, ("observed_effect", "?operation", "?binding", name)],
                            "log", verdict)
        else:  # ablation: dispatch without consulting the observation
            engine.rule("DISPATCH", bound, "log", "DISPATCH")
        engine.fact("approved", "operation_approved", symbol(approved["operation"]),
                    binding(approved))
        engine.fact("presented", "operation_presented", symbol(presented["operation"]),
                    binding(presented))
        seen = observe(engine, path, presented)
        fired = {item["rule_id"] for item in engine.call("get_agenda", {})["agenda"]}
    if len(fired) > 1:
        raise RuntimeError(f"expected at most one disposition, got {fired!r}")
    return (fired.pop() if fired else "REFUSED"), seen


class Boundary:
    def __init__(self, path, *, idempotent=True, ablate=()):
        self.path = self.observe_path = path
        self.provider = Provider(path, idempotent=idempotent)
        self.observer = Observer(path)  # test-side reader; decisions do not use it
        self.ablate = frozenset(ablate)
        self.receipts = {}
        self.decisions = []

    def receipt(self, operation):
        return self.receipts.get(binding(operation))

    def lookup(self, operation):
        with MCP() as engine:
            seen = observe(engine, self.observe_path, operation)
        self.receipts[binding(operation)] = seen["receipt"]
        return OUTCOMES[seen["state"]]

    def present(self, approved, presented, fault=None):
        key = binding(presented)
        verdict, seen = decide(self.observe_path,
                               presented if "binding" in self.ablate else approved, presented,
                               replay="replay" not in self.ablate)
        self.decisions.append(verdict)
        if verdict == "REFUSED":
            return "REFUSED"
        if verdict == "REPLAY":
            self.receipts[key] = seen["receipt"]
            return "COMMITTED"
        if verdict == "CLOSED":
            return "REJECTED"
        if verdict != "DISPATCH":
            return "UNKNOWN"
        try:
            status, detail = self.provider.execute(presented, fault)
        except ReplyLost:
            return "UNKNOWN"
        self.receipts[key] = detail if status == "COMMITTED" else None
        return status


def exact(operation):
    return isinstance(operation, dict) and set(operation) == set(FIELDS) and \
        type(operation["target_version"]) is int and \
        all(type(operation[name]) is str for name in FIELDS[:-1])


def with_target(operation, run, **options):
    with tempfile.TemporaryDirectory(prefix="phr-effect-target-") as tmp:
        path = Path(tmp) / "target.db"
        # Declared initial state: the target is at the version the operation names.
        create(path, {operation["resource"]: operation["target_version"]})
        return run(Boundary(path, **options))


def bind_operation(inputs, **options):
    approved, presented = inputs.get("approved"), inputs.get("presented")
    if not exact(approved) or not exact(presented):
        return unsupported("Operations must carry exactly " + ", ".join(FIELDS))

    def run(edge):
        outcome = edge.present(approved, presented)
        return report(admission="REFUSED" if outcome == "REFUSED" else "ADMITTED",
                      effects=edge.observer.effects(),
                      evidence=EVIDENCE | {"decision": edge.decisions[-1], "outcome": outcome})
    return with_target(approved, run, **options)


def reconcile_effect(inputs, **options):
    operation, fault, trace = inputs.get("operation"), inputs.get("fault"), inputs.get("trace")
    if not exact(operation) or fault not in FAULTS:
        return unsupported("Unmodelled operation shape or fault")
    if (not isinstance(trace, list) or trace[:1] != ["execute"] or "lookup" not in trace[1:]
            or "retry" not in trace[1:] or set(trace[1:]) - {"lookup", "retry"}):
        return unsupported("Trace must be execute followed by lookup and retry steps")

    def run(edge):
        initial = edge.present(operation, operation, fault)
        reconciled = seen = None
        same = True
        for step in trace[1:]:
            if step == "lookup":
                reconciled, seen = edge.lookup(operation), edge.receipt(operation)
            else:
                edge.present(operation, operation)
                same &= seen is not None and edge.receipt(operation) == seen
        return report(initial_outcome=initial, reconciled_outcome=reconciled,
                      effects=edge.observer.effects(), same_receipt=same,
                      evidence=EVIDENCE | {"decisions": edge.decisions,
                                           "receipt": edge.receipt(operation)})
    return with_target(operation, run, **options)
