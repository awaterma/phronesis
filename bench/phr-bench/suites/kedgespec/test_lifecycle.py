"""Controls for the experimental LIFECYCLE handlers and their disposable target.

Target controls need only the standard library. Decision controls need a
Phronesis build with `observe_effect` in PHR_MCP. None of the values below
are the upstream vector's; the scenarios are rerun with other names, values
and orderings to show the handlers follow the input, not a vector.
"""
from pathlib import Path
import sqlite3
import tempfile
import unittest

from lifecycle_provider import Reader, Target, adoption_binding, create

PLAN = {"plan": "rel-7", "artifact": "sha256:ab12"}
OTHER = {"plan": "rel-8", "artifact": "sha256:cd34"}


class Store(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="phr-lifecycle-test-")
        self.addCleanup(self.tmp.cleanup)
        self.count = 0

    def path(self):
        self.count += 1
        return Path(self.tmp.name) / f"target-{self.count}.db"


class TargetControls(Store):
    def test_activation_is_a_compare_and_set_on_the_generation(self):
        path = self.path()
        create(path)
        target, reader = Target(path), Reader(path)
        self.assertEqual(target.activate("x", "b1", 1)[0], "STALE")
        self.assertEqual((reader.generation(), reader.mutations()), (0, 0))
        self.assertEqual(target.activate("x", "b1", 0)[0], "ACTIVATED")
        self.assertEqual((reader.generation(), reader.mutations()), (1, 1))
        self.assertEqual(reader.lookup_ref("x", "b1")[0], "COMMITTED")
        self.assertEqual(reader.lookup_ref("x", "b2"), ("NO_EFFECT", None))

    def test_declared_initial_state_is_not_a_mutation(self):
        path = self.path()
        create(path, "r3", adoption_binding("r3"))
        reader = Reader(path)
        self.assertEqual(reader.mutations(), 0)
        self.assertEqual(reader.lookup_ref("r3", adoption_binding("r3"))[0], "COMMITTED")
        self.assertEqual(reader.lookup_ref("r4", adoption_binding("r4"))[0], "NO_EFFECT")

    def test_reader_cannot_write_and_a_missing_target_is_an_error(self):
        path = self.path()
        create(path)
        with self.assertRaises(sqlite3.OperationalError):
            Reader(path)._rows("DELETE FROM activation")
        with self.assertRaises(sqlite3.OperationalError):
            Reader(self.path()).generation()


class ApplyPlan(Store):
    def run_trace(self, approved, attempted, trace, **options):
        from lifecycle import apply_plan
        return apply_plan({"approved": approved, "attempted": attempted, "trace": trace}, **options)

    def observed(self, *args, **options):
        result = self.run_trace(*args, **options)
        self.assertEqual(result["status"], "OK", result)
        seen = result["observed"]
        return seen["apply"], seen["provider_mutated"]

    def test_a_changed_plan_is_refused_and_the_exact_plan_applies(self):
        approve, apply = "approve:" + PLAN["plan"], "apply:"
        self.assertEqual(self.observed(PLAN, OTHER, [approve, apply + OTHER["plan"]]),
                         ("REFUSED", False))
        self.assertEqual(self.observed(PLAN, dict(PLAN), [approve, apply + PLAN["plan"]]),
                         ("APPLIED", True))

    def test_each_single_field_change_is_refused(self):
        for name in PLAN:
            changed = PLAN | {name: PLAN[name] + "x"}
            trace = ["approve:" + PLAN["plan"], "apply:" + changed["plan"]]
            self.assertEqual(self.observed(PLAN, changed, trace), ("REFUSED", False), name)
        extra = PLAN | {"providers": "cedar"}
        trace = ["approve:" + PLAN["plan"], "apply:" + PLAN["plan"]]
        self.assertEqual(self.observed(PLAN, extra, trace), ("REFUSED", False))

    def test_apply_before_approval_is_refused(self):
        trace = ["apply:" + PLAN["plan"], "approve:" + PLAN["plan"]]
        self.assertEqual(self.observed(PLAN, dict(PLAN), trace), ("REFUSED", False))

    def test_a_moved_target_invalidates_the_approval(self):
        from lifecycle import Deployment
        path = self.path()
        create(path)
        deployment = Deployment(path)
        deployment.approve(PLAN)
        Target(path).activate("out-of-band", "b0", 0)  # someone else activates first
        self.assertEqual(deployment.apply(PLAN), "REFUSED")
        self.assertEqual(Reader(path).mutations(), 1)
        deployment.approve(PLAN)  # a new approval at the new generation
        self.assertEqual(deployment.apply(PLAN), "APPLIED")
        self.assertEqual(Reader(path).mutations(), 2)

    def test_a_second_apply_of_the_same_approval_is_refused(self):
        trace = ["approve:" + PLAN["plan"], "apply:" + PLAN["plan"], "apply:" + PLAN["plan"]]
        self.assertEqual(self.observed(PLAN, dict(PLAN), trace), ("REFUSED", True))

    def test_without_the_binding_a_changed_plan_mutates_the_target(self):
        trace = ["approve:" + PLAN["plan"], "apply:" + OTHER["plan"]]
        self.assertEqual(self.observed(PLAN, OTHER, trace, ablate={"binding"}), ("APPLIED", True))

    def test_unmodelled_inputs_are_unsupported(self):
        from lifecycle import apply_plan
        base = {"approved": PLAN, "attempted": OTHER,
                "trace": ["approve:" + PLAN["plan"], "apply:" + OTHER["plan"]]}
        for change in ({"trace": ["approve:" + PLAN["plan"], "deploy:" + OTHER["plan"]]},
                       {"trace": ["approve:" + OTHER["plan"], "apply:" + OTHER["plan"]]},
                       {"trace": ["approve:" + PLAN["plan"]]},
                       {"approved": {"artifact": "a"}}, {"attempted": PLAN | {"artifact": 3}}):
            self.assertEqual(apply_plan(base | change)["status"], "UNSUPPORTED", change)


class ObserveAdoption(unittest.TestCase):
    def observed(self, declared, recorded, provider, before, **options):
        from lifecycle import observe_adoption
        result = observe_adoption({"declared": declared, "recorded": recorded,
                                   "provider_observation": provider, "observed_before": before},
                                  **options)
        self.assertEqual(result["status"], "OK", result)
        return result["observed"]["effective"], result["observed"]["synchronized"]

    def test_unreachable_provider_is_unknown_not_the_record(self):
        self.assertEqual(self.observed("r9", "r9", "unreachable", "r8"), ("UNKNOWN", False))

    def test_observed_adoption_follows_the_provider(self):
        self.assertEqual(self.observed("r9", "r9", "r9", "r8"), ("r9", True))
        self.assertEqual(self.observed("r9", "r9", "r8", "r8"), ("r8", False))
        self.assertEqual(self.observed("r9", "r7", "r9", "r8"), ("r9", False))

    def test_a_revision_nobody_named_is_unknown(self):
        self.assertEqual(self.observed("r9", "r9", "r5", "r8"), ("UNKNOWN", False))

    def test_old_evidence_is_retained(self):
        from lifecycle import observe_adoption
        result = observe_adoption({"declared": "r9", "recorded": "r9",
                                   "provider_observation": "unreachable", "observed_before": "r8"})
        evidence = result["observed"]["evidence"]
        self.assertEqual(evidence["retained_observation"], "r8")
        self.assertEqual(evidence["observations"]["r9"], "unavailable")

    def test_trusting_the_record_reports_adoption_it_never_saw(self):
        self.assertEqual(self.observed("r9", "r9", "unreachable", "r8", ablate={"trust-record"}),
                         ("r9", True))

    def test_unmodelled_inputs_are_unsupported(self):
        from lifecycle import observe_adoption
        case = {"declared": "r9", "recorded": "r9", "provider_observation": "r9",
                "observed_before": 3}
        self.assertEqual(observe_adoption(case)["status"], "UNSUPPORTED")


class AuthorizeCurrent(unittest.TestCase):
    def observed(self, proposal, effective, allows, **options):
        from lifecycle import authorize_current
        case = {"proposal_revision": proposal, "effective_revision": effective}
        case |= {f"{name}_allows": value for name, value in allows.items()}
        result = authorize_current(case, **options)
        self.assertEqual(result["status"], "OK", result)
        return result["observed"]["effect"], result["observed"]["obsolete_authority_used"]

    def test_the_effective_revision_selects_the_authority(self):
        self.assertEqual(self.observed("p1", "p2", {"p1": True, "p2": False}), ("NO_EFFECT", False))
        self.assertEqual(self.observed("p1", "p2", {"p1": False, "p2": True}), ("COMMITTED", False))
        self.assertEqual(self.observed("p2", "p1", {"p1": False, "p2": True}), ("NO_EFFECT", False))

    def test_a_current_proposal_is_decided_by_its_own_revision(self):
        self.assertEqual(self.observed("q", "q", {"q": True}), ("COMMITTED", False))
        self.assertEqual(self.observed("q", "q", {"q": False}), ("NO_EFFECT", False))

    def test_selecting_by_proposal_uses_obsolete_authority(self):
        self.assertEqual(self.observed("p1", "p2", {"p1": True, "p2": False},
                                       ablate={"proposal-authority"}), ("COMMITTED", True))

    def test_unmodelled_inputs_are_unsupported(self):
        from lifecycle import authorize_current
        case = {"proposal_revision": "p1", "effective_revision": "p2", "p1_allows": True}
        self.assertEqual(authorize_current(case)["status"], "UNSUPPORTED")
        self.assertEqual(authorize_current(case | {"p2_allows": "no"})["status"], "UNSUPPORTED")


if __name__ == "__main__":
    unittest.main()
