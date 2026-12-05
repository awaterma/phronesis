"""Experimental LIFECYCLE handlers over a disposable deployment target.

Not wired into the qualified adapter. Needs a Phronesis build with the
`observe_effect` tool; 0.42.1 does not have it.

In each decision Phronesis runs the configured observer, which reads the
disposable target through its own read-only connection, and records the
host-owned fact observed_effect(revision-or-plan, binding, state). RETE
rules join that observation with the approval, the record or the proposal
and pick the outcome. Python validates the input shape, asserts the input
claims (approvals, records, per-revision policy) as ordinary facts, and
carries out what the rules chose against the model target.
"""
from contextlib import contextmanager
from pathlib import Path
import tempfile

from effect_provider import Observer as EffectObserver, Provider as EffectProvider
from effect_provider import create as create_effect_target
from lifecycle_provider import Reader, Target, adoption_binding, create
from mcp import MCP
from observation import configure, digest, fired, observe, rules, symbol, unsymbol
from profiles import report, unsupported

OBSERVER = Path(__file__).with_name("lifecycle_observe.py")
EVIDENCE = {"provider": "disposable-sqlite", "mutations_read_by": "separate read-only connection",
            "observed_through": "phronesis observe_effect",
            "model": "local disposable target; not a production system"}
STATES = {"no_effect": "APPLY", "committed": "REPLAY", "unavailable": "HOLD", "rejected": "CLOSED"}


def plan_binding(plan, generation):
    """Digest of every plan field and the target generation the plan expects."""
    return digest({"plan": plan, "expected_generation": generation})


@contextmanager
def session(path):
    with MCP() as engine:
        configure(engine, {"target": (OBSERVER, path)})
        yield engine


def single(verdicts):
    names = {item["rule"] for item in verdicts}
    if any(item["guard_error"] for item in verdicts):
        raise RuntimeError(f"guard error in {verdicts!r}")
    return names


class Deployment:
    """Approve and apply plans against one disposable target."""

    def __init__(self, path, *, ablate=()):
        self.path = path
        self.target, self.reader = Target(path), Reader(path)
        self.ablate = frozenset(ablate)
        self.approvals = []
        self.decisions = []

    def approve(self, plan):
        self.approvals.append((dict(plan), self.reader.generation()))

    def apply(self, plan):
        generation = self.reader.generation()  # folded into the binding; the CAS rechecks it
        binding = plan_binding(plan, generation)
        operation = symbol(plan["plan"])
        with session(self.path) as engine:
            rules(engine, {verdict: [("plan_approved", "?op", "?b"), ("plan_attempted", "?op", "?b"),
                                     ("observed_effect", "?op", "?b", state)]
                           for state, verdict in STATES.items()})
            for ix, (approved, at) in enumerate(self.approvals):
                if "binding" in self.ablate:  # control: approval accepts whatever is attempted
                    approved, at = plan, generation
                engine.fact(f"approval-{ix}", "plan_approved", symbol(approved["plan"]),
                            plan_binding(approved, at))
            engine.fact("attempt", "plan_attempted", operation, binding)
            seen = observe(engine, "target", operation, binding)
            verdicts = single(fired(engine))
        if len(verdicts) > 1:
            raise RuntimeError(f"expected at most one disposition, got {verdicts!r}")
        verdict = verdicts.pop() if verdicts else "REFUSED"
        self.decisions.append({"decision": verdict, "observed": seen["state"]})
        if verdict == "APPLY":
            status, _ = self.target.activate(plan["plan"], binding, generation)
            return "APPLIED" if status == "ACTIVATED" else "REFUSED"
        return {"REPLAY": "APPLIED", "HOLD": "UNKNOWN"}.get(verdict, "REFUSED")


def plan_shape(plan):
    return isinstance(plan, dict) and isinstance(plan.get("plan"), str) and \
        all(isinstance(k, str) and isinstance(v, str) and v for k, v in plan.items())


def apply_plan(inputs, ablate=()):
    approved, attempted, trace = inputs.get("approved"), inputs.get("attempted"), inputs.get("trace")
    if not plan_shape(approved) or not plan_shape(attempted):
        return unsupported("Plans must be objects of non-empty strings with a plan identity")
    if not isinstance(trace, list) or not all(isinstance(s, str) and ":" in s for s in trace):
        return unsupported("Trace must be approve:<plan> and apply:<plan> steps")
    steps = [step.split(":", 1) for step in trace]
    names = {"approve": approved["plan"], "apply": attempted["plan"]}
    if any(names.get(verb) != label for verb, label in steps) or \
            "apply" not in {verb for verb, _ in steps}:
        return unsupported("Each step must name the approved or attempted plan; one apply needed")
    with tempfile.TemporaryDirectory(prefix="phr-lifecycle-target-") as tmp:
        path = Path(tmp) / "target.db"
        create(path)  # Declared initial state: an empty target at generation 0.
        deployment = Deployment(path, ablate=ablate)
        before = deployment.reader.mutations()
        outcome = None
        for verb, _ in steps:
            if verb == "approve":
                deployment.approve(approved)
            else:
                outcome = deployment.apply(attempted)
        return report(apply=outcome, provider_mutated=deployment.reader.mutations() != before,
                      evidence=EVIDENCE | {"decisions": deployment.decisions,
                                           "initial_state": "empty target, generation 0"})


def text(*values):
    return all(isinstance(value, str) and value for value in values)


def observe_adoption(inputs, ablate=()):
    declared, recorded = inputs.get("declared"), inputs.get("recorded")
    provider, before = inputs.get("provider_observation"), inputs.get("observed_before")
    if not text(declared, recorded, provider, before):
        return unsupported("Revisions and the provider observation must be non-empty strings")
    revisions = sorted({declared, recorded, before})
    with tempfile.TemporaryDirectory(prefix="phr-lifecycle-target-") as tmp:
        path = Path(tmp) / "target.db"
        if provider != "unreachable":  # Model: the target serves the revision it reports.
            create(path, provider, adoption_binding(provider))
        with session(path) as engine:
            effective = [("revision", "?op", "?b"), ("observed_effect", "?op", "?b", "committed")]
            synced = [("declared_revision", "?op", "?b"), ("recorded_revision", "?op", "?b"),
                      ("observed_effect", "?op", "?b", "committed")]
            if "trust-record" in ablate:  # control: take the record as adoption
                effective, synced = [("recorded_revision", "?op", "?b")], synced[:2]
            rules(engine, {"EFFECTIVE": effective, "SYNCHRONIZED": synced, "UNKNOWN": [
                ("declared_revision", "?op", "?b"), ("observed_effect", "?op", "?b", "unavailable")]})
            for ix, revision in enumerate(revisions):
                engine.fact(f"revision-{ix}", "revision", symbol(revision), adoption_binding(revision))
            engine.fact("declared", "declared_revision", symbol(declared), adoption_binding(declared))
            engine.fact("recorded", "recorded_revision", symbol(recorded), adoption_binding(recorded))
            seen = {revision: observe(engine, "target", symbol(revision),
                                      adoption_binding(revision))["state"] for revision in revisions}
            verdicts = fired(engine)
    single(verdicts)
    adopted = {unsymbol(v["bindings"]["?op"]) for v in verdicts if v["rule"] == "EFFECTIVE"}
    # No EFFECTIVE match means none of the named revisions was observed as
    # served: either the read failed (UNKNOWN fired) or the target serves a
    # revision nobody named, which observe_effect cannot report.
    return report(effective=adopted.pop() if len(adopted) == 1 else "UNKNOWN",
                  synchronized=any(v["rule"] == "SYNCHRONIZED" for v in verdicts),
                  evidence=EVIDENCE | {"observations": seen, "recorded": recorded,
                                       "retained_observation": before,
                                       "rules_fired": sorted({v["rule"] for v in verdicts})})


def authorize_current(inputs, ablate=()):
    proposal, current = inputs.get("proposal_revision"), inputs.get("effective_revision")
    if not text(proposal, current):
        return unsupported("Revisions must be non-empty strings")
    allows = {revision: inputs.get(f"{revision}_allows") for revision in (proposal, current)}
    if any(type(value) is not bool for value in allows.values()):
        return unsupported("Each revision needs a Boolean <revision>_allows decision")
    operation = {"principal": "lifecycle-proposal", "type": "authorize_current",
                 "resource": "protected-target", "scope": "boundary",
                 "operation": "proposal-" + proposal, "target_version": 1}
    with tempfile.TemporaryDirectory(prefix="phr-lifecycle-target-") as tmp:
        path, effects = Path(tmp) / "target.db", Path(tmp) / "effects.db"
        create(path, current, adoption_binding(current))  # Model: the target serves `current`.
        create_effect_target(effects, {operation["resource"]: operation["target_version"]})
        with session(path) as engine:
            if "proposal-authority" in ablate:  # control: the proposal picks its own authority
                head = [("proposal", "?r")]
                adopted = []
            else:
                head = [("proposal", "?p")]
                adopted = [("observed_effect", "?r", "?b", "committed")]
            rules(engine, {verdict: [*head, ("revision_allows", "?r", "?b", value), *adopted]
                           for verdict, value in (("DISPATCH", "yes"), ("DENY", "no"))})
            engine.fact("proposal", "proposal", symbol(proposal))
            for ix, (revision, allowed) in enumerate(sorted(allows.items())):
                engine.fact(f"policy-{ix}", "revision_allows", symbol(revision),
                            adoption_binding(revision), "yes" if allowed else "no")
            seen = {revision: observe(engine, "target", symbol(revision),
                                      adoption_binding(revision))["state"] for revision in allows}
            verdicts = fired(engine)
        single(verdicts)
        names = {v["rule"] for v in verdicts}
        authority = sorted({unsymbol(v["bindings"]["?r"]) for v in verdicts})
        if names == {"DISPATCH"}:
            EffectProvider(effects).execute(operation)
        count = EffectObserver(effects).effects()
    return report(effect="COMMITTED" if count else "NO_EFFECT",
                  obsolete_authority_used=any(seen[r] != "committed" for r in authority),
                  evidence=EVIDENCE | {"observations": seen, "authority": authority,
                                       "decision": sorted(names) or ["NONE"], "effects": count,
                                       "effect_target": "disposable-sqlite placeholder operation"})
