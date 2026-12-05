"""Experimental EFFECT boundary over a disposable provider.

Not wired into the qualified adapter. Phronesis decides one thing here: what
may happen to a presented operation, given the approved operation and the
last authoritatively observed state for that exact operation. The decision
is a RETE join on (operation, binding); no rule fires when the presented
operation differs from the approved one in any field.

The observed state comes from effect_provider.Observer, never from the
executor's reply. The journal of dispatch intents is process memory, so a
crash of the caller between dispatch and reconciliation is not exercised.
"""
from pathlib import Path
import tempfile

from effect_provider import FAULTS, FIELDS, Observer, Provider, ReplyLost, binding, create
from mcp import MCP
from profiles import report, unsupported

STATES = {"clear": "DISPATCH", "unknown": "RECONCILE", "committed": "REPLAY", "rejected": "CLOSED"}
EVIDENCE = {"provider": "disposable-sqlite", "effects_read_by": "separate read-only connection",
            "model": "local disposable target; not a production system"}


def symbol(value):
    return "s-" + str(value).encode("utf-8").hex()


def decide(approved, presented, state):
    """Ask Phronesis for the single disposition of a presented operation."""
    with MCP() as engine:
        engine.call("list_rules", {})
        for name, verdict in STATES.items():
            engine.rule(verdict, [("effect_approved", "?operation", "?binding"),
                                  ("effect_presented", "?operation", "?binding"),
                                  ("effect_state", "?operation", "?binding", name)], "log", verdict)
        engine.fact("approved", "effect_approved", symbol(approved["operation"]), binding(approved))
        engine.fact("presented", "effect_presented", symbol(presented["operation"]),
                    binding(presented))
        engine.fact("state", "effect_state", symbol(presented["operation"]), binding(presented),
                    state)
        fired = {item["rule_id"] for item in engine.call("get_agenda", {})["agenda"]}
    if len(fired) > 1:
        raise RuntimeError(f"expected at most one disposition, got {fired!r}")
    return fired.pop() if fired else "REFUSED"


class Boundary:
    def __init__(self, path, *, idempotent=True, ablate=()):
        self.provider = Provider(path, idempotent=idempotent)
        self.observer = Observer(path)
        self.ablate = frozenset(ablate)
        self.journal = {}  # binding -> (state, receipt)
        self.decisions = []

    def receipt(self, operation):
        return self.journal.get(binding(operation), ("clear", None))[1]

    def lookup(self, operation):
        outcome, receipt = self.observer.lookup(operation)
        state = {"COMMITTED": "committed", "REJECTED": "rejected", "NO_EFFECT": "clear"}[outcome]
        self.journal[binding(operation)] = (state, receipt)
        return outcome

    def present(self, approved, presented, fault=None):
        key = binding(presented)
        for _ in range(2):
            state = self.journal.get(key, ("clear", None))[0]
            verdict = decide(presented if "binding" in self.ablate else approved, presented,
                             "clear" if "replay" in self.ablate else state)
            self.decisions.append(verdict)
            if verdict != "RECONCILE":
                break
            self.lookup(presented)
        if verdict == "REFUSED":
            return "REFUSED"
        if verdict == "REPLAY":
            return "COMMITTED"
        if verdict == "CLOSED":
            return "REJECTED"
        if verdict != "DISPATCH":
            return "UNKNOWN"
        self.journal[key] = ("unknown", None)  # intent recorded before the call
        try:
            status, detail = self.provider.execute(presented, fault)
        except ReplyLost:
            return "UNKNOWN"
        self.journal[key] = ("committed", detail) if status == "COMMITTED" else ("rejected", None)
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
