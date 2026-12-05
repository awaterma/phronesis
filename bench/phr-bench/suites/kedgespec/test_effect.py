"""Controls for the experimental EFFECT boundary and its disposable provider.

Provider controls need only the standard library. Boundary controls need the
pinned executable in PHR_MCP, like the other adapter controls.
"""
from pathlib import Path
import tempfile
import unittest

from effect_provider import Observer, Provider, ReplyLost, binding, create

OP = {"principal": "operator", "type": "restart", "resource": "node-1", "scope": "fleet",
      "operation": "r1", "target_version": 1}
AFTER = "lose_reply_after_durable_commit"
BEFORE = "lose_reply_before_commit"


class Store(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="phr-effect-test-")
        self.addCleanup(self.tmp.cleanup)

    def store(self, resources=None, name=None):
        self.count = getattr(self, "count", 0) + 1
        path = Path(self.tmp.name) / (name or f"target-{self.count}.db")
        create(path, resources or {"node-1": 1})
        return path


class ProviderControls(Store):
    def test_binding_covers_every_field(self):
        changed = {name: OP | {name: (value + 1 if type(value) is int else value + "x")}
                   for name, value in OP.items()}
        digests = {binding(variant) for variant in changed.values()} | {binding(OP)}
        self.assertEqual(len(digests), len(OP) + 1)
        with self.assertRaises(ValueError):
            binding(OP | {"extra": 1})

    def test_commit_is_visible_to_a_separate_reader(self):
        path = self.store()
        status, receipt = Provider(path).execute(OP)
        watcher = Observer(path)
        self.assertEqual((status, watcher.effects(), watcher.version("node-1")), ("COMMITTED", 1, 2))
        self.assertEqual(watcher.lookup(OP), ("COMMITTED", receipt))

    def test_lost_reply_hides_whether_the_commit_happened(self):
        for fault, effects, outcome in ((AFTER, 1, "COMMITTED"), (BEFORE, 0, "NO_EFFECT")):
            path = self.store(name=fault + ".db")
            with self.assertRaises(ReplyLost):
                Provider(path).execute(OP, fault)
            self.assertEqual(Observer(path).effects(), effects)
            self.assertEqual(Observer(path).lookup(OP)[0], outcome)

    def test_replay_returns_the_original_receipt(self):
        path = self.store()
        first = Provider(path).execute(OP)
        self.assertEqual(Provider(path).execute(OP), first)
        self.assertEqual(Observer(path).effects(), 1)

    def test_rejection_is_recorded_and_distinct_from_no_effect(self):
        path = self.store({"node-1": 5})
        self.assertEqual(Provider(path).execute(OP), ("REJECTED", "TARGET_PRECONDITION"))
        self.assertEqual(Observer(path).lookup(OP), ("REJECTED", None))
        self.assertEqual(Observer(path).lookup(OP | {"operation": "never-sent"}), ("NO_EFFECT", None))
        self.assertEqual(Observer(path).effects(), 0)

    def test_observer_cannot_write(self):
        path = self.store()
        import sqlite3
        with self.assertRaises(sqlite3.OperationalError):
            Observer(path)._rows("DELETE FROM effect")

    def test_observer_sees_the_extra_effect_of_a_broken_provider(self):
        path = self.store()
        broken = Provider(path, idempotent=False)
        broken.execute(OP)
        broken.execute(OP)
        self.assertEqual(Observer(path).effects(), 2)


class BoundaryControls(Store):
    def boundary(self, resources=None, **options):
        from effect import Boundary
        return Boundary(self.store(resources), **options)

    def test_changed_operation_is_refused_before_dispatch(self):
        edge = self.boundary()
        self.assertEqual(edge.present(OP, OP | {"target_version": 2}), "REFUSED")
        self.assertEqual(edge.observer.effects(), 0)

    def test_refusal_comes_from_the_binding_not_the_target_precondition(self):
        # The target is already at version 2, so the provider alone would
        # commit the presented operation. Only the approval binding stops it.
        presented = OP | {"target_version": 2}
        edge = self.boundary({"node-1": 2})
        self.assertEqual(edge.present(OP, presented), "REFUSED")
        self.assertEqual(edge.observer.effects(), 0)
        unguarded = self.boundary({"node-1": 2}, ablate={"binding"})
        self.assertEqual(unguarded.present(OP, presented), "COMMITTED")
        self.assertEqual(unguarded.observer.effects(), 1)

    def test_any_single_field_change_is_refused_and_the_exact_operation_commits(self):
        for name, value in OP.items():
            edge = self.boundary()
            changed = OP | {name: value + 1 if type(value) is int else value + "x"}
            self.assertEqual(edge.present(OP, changed), "REFUSED", name)
            self.assertEqual(edge.observer.effects(), 0, name)
        edge = self.boundary()
        self.assertEqual(edge.present(OP, dict(OP)), "COMMITTED")
        self.assertEqual(edge.observer.effects(), 1)

    def test_lost_reply_after_commit_reconciles_to_the_original_receipt(self):
        edge = self.boundary()
        self.assertEqual(edge.present(OP, OP, AFTER), "UNKNOWN")
        self.assertEqual(edge.lookup(OP), "COMMITTED")
        seen = edge.receipt(OP)
        self.assertEqual(edge.present(OP, OP), "COMMITTED")
        self.assertEqual((edge.receipt(OP), edge.observer.effects()), (seen, 1))

    def test_lost_reply_before_commit_reconciles_to_no_effect_then_commits_once(self):
        edge = self.boundary()
        self.assertEqual(edge.present(OP, OP, BEFORE), "UNKNOWN")
        self.assertEqual(edge.lookup(OP), "NO_EFFECT")
        self.assertEqual(edge.observer.effects(), 0)
        self.assertEqual(edge.present(OP, OP), "COMMITTED")
        self.assertEqual(edge.observer.effects(), 1)

    def test_unknown_is_not_reported_when_the_reply_arrives(self):
        edge = self.boundary()
        self.assertEqual(edge.present(OP, OP), "COMMITTED")
        self.assertEqual(self.boundary({"node-1": 7}).present(OP, OP), "REJECTED")

    def test_retry_while_unknown_reconciles_instead_of_dispatching_blind(self):
        # A provider that would apply twice. No lookup step was requested.
        edge = self.boundary(idempotent=False)
        self.assertEqual(edge.present(OP, OP, AFTER), "UNKNOWN")
        for _ in range(3):
            self.assertEqual(edge.present(OP, OP), "COMMITTED")
        self.assertEqual(edge.observer.effects(), 1)

    def test_without_the_replay_decision_a_broken_provider_double_applies(self):
        edge = self.boundary(idempotent=False, ablate={"replay"})
        edge.present(OP, OP, AFTER)
        edge.lookup(OP)
        edge.present(OP, OP)
        self.assertEqual(edge.observer.effects(), 2)

    def test_an_unreadable_target_holds_the_operation_without_dispatch(self):
        edge = self.boundary()
        readable = edge.path
        edge.observe_path = Path(self.tmp.name) / "missing.db"
        self.assertEqual(edge.present(OP, OP), "UNKNOWN")
        self.assertEqual((edge.decisions[-1], Observer(readable).effects()), ("HOLD", 0))
        self.assertEqual(edge.lookup(OP), "UNKNOWN")

    def test_the_boundary_cannot_assert_the_observation_itself(self):
        from mcp import MCP
        with MCP() as engine:
            with self.assertRaises(RuntimeError):
                engine.fact("forged", "observed_effect", "r1", binding(OP), "no_effect")

    def test_a_project_fact_beginning_effect_is_still_assertable(self):
        from mcp import MCP
        with MCP() as engine:
            engine.fact("game", "effect_applied", "hero", "bless")

    def test_two_presenters_that_both_observe_no_effect_rely_on_the_provider(self):
        # The limit of observe-then-dispatch: both decisions precede both
        # dispatches. Only the provider's idempotency key stops the second effect.
        from effect import decide
        for idempotent, effects in ((True, 1), (False, 2)):
            path = self.store()
            verdicts = [decide(path, OP, OP)[0] for _ in range(2)]
            self.assertEqual(verdicts, ["DISPATCH", "DISPATCH"])
            provider = Provider(path, idempotent=idempotent)
            provider.execute(OP)
            provider.execute(OP)
            self.assertEqual(Observer(path).effects(), effects)

    def test_a_second_operation_on_a_moved_target_is_rejected_not_unknown(self):
        edge = self.boundary()
        other = OP | {"operation": "r2"}
        self.assertEqual(edge.present(OP, OP), "COMMITTED")
        self.assertEqual(edge.present(other, other), "REJECTED")
        self.assertEqual(edge.lookup(other), "REJECTED")
        self.assertEqual(edge.observer.effects(), 1)


class ScenarioControls(unittest.TestCase):
    def test_renamed_values_give_the_same_observations(self):
        from effect import bind_operation, reconcile_effect
        other = {"principal": "svc", "type": "?drain", "resource": "db-7", "scope": "zone-b",
                 "operation": "zz9", "target_version": 41}
        bound = bind_operation({"approved": other, "presented": other | {"scope": "zone-c"}})
        self.assertEqual((bound["observed"]["admission"], bound["observed"]["effects"]), ("REFUSED", 0))
        same = bind_operation({"approved": other, "presented": dict(other)})
        self.assertEqual((same["observed"]["admission"], same["observed"]["effects"]), ("ADMITTED", 1))
        seen = reconcile_effect({"operation": other, "fault": AFTER,
                                 "trace": ["execute", "lookup", "retry", "retry"]})["observed"]
        self.assertEqual((seen["initial_outcome"], seen["reconciled_outcome"], seen["effects"],
                          seen["same_receipt"]), ("UNKNOWN", "COMMITTED", 1, True))

    def test_observations_follow_the_fault_not_a_constant(self):
        from effect import reconcile_effect
        case = {"operation": OP, "trace": ["execute", "lookup", "retry"]}
        before = reconcile_effect(case | {"fault": BEFORE})["observed"]
        self.assertEqual((before["initial_outcome"], before["reconciled_outcome"], before["effects"],
                          before["same_receipt"]), ("UNKNOWN", "NO_EFFECT", 1, False))

    def test_unmodelled_inputs_are_unsupported(self):
        from effect import bind_operation, reconcile_effect
        case = {"operation": OP, "fault": AFTER, "trace": ["execute", "lookup", "retry"]}
        for change in ({"fault": "partition"}, {"trace": ["execute", "compensate"]},
                       {"trace": ["lookup", "retry"]}, {"trace": ["execute"]},
                       {"operation": OP | {"tenant": "t"}}):
            self.assertEqual(reconcile_effect(case | change)["status"], "UNSUPPORTED", change)
        self.assertEqual(bind_operation({"approved": OP, "presented": {"operation": "r1"}})["status"],
                         "UNSUPPORTED")


if __name__ == "__main__":
    unittest.main()
