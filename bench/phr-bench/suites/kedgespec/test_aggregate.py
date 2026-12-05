"""Controls for the experimental AGGREGATE handlers and their disposable ledger.

Ledger controls need only the standard library. Decision controls need a
Phronesis build with `observe_effect` in PHR_MCP. Values differ from the
upstream vectors on purpose.
"""
from pathlib import Path
import sqlite3
import tempfile
import unittest

from aggregate_provider import Ledger, Reader, create

BUDGET = {"limit": 5, "unit": "cores", "scope": "pool-2"}


def hold(op, quantity, state="RESERVED", expires=100, principal="svc"):
    return {"operation": op, "principal": principal, "quantity": quantity, "state": state,
            "expires_at_seconds": expires}


class Store(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="phr-aggregate-test-")
        self.addCleanup(self.tmp.cleanup)
        self.count = 0

    def ledger(self, holds=(), budget=BUDGET):
        self.count += 1
        path = Path(self.tmp.name) / f"ledger-{self.count}.db"
        create(path, budget, holds)
        return path


class LedgerControls(Store):
    def test_reserve_is_a_compare_and_set_on_the_generation(self):
        path = self.ledger()
        ledger, reader = Ledger(path), Reader(path)
        self.assertEqual(ledger.reserve(hold("x", 2), 0), "RESERVED")
        self.assertEqual(ledger.reserve(hold("y", 2), 0), "STALE")
        self.assertEqual(ledger.reserve(hold("x", 2), 1), "REPLAY")
        self.assertEqual(ledger.reserve(hold("x", 3), 1), "REJECTED")
        self.assertEqual((reader.totals(), reader.generation()), ((0, 2), 1))

    def test_the_ledger_does_not_check_the_budget(self):
        # The budget decision is Phronesis's; the ledger only linearizes.
        path = self.ledger()
        ledger = Ledger(path)
        self.assertEqual(ledger.reserve(hold("x", 4), 0), "RESERVED")
        self.assertEqual(ledger.reserve(hold("y", 4), 1), "RESERVED")
        self.assertEqual(Reader(path).totals(), (0, 8))

    def test_release_needs_the_expected_state(self):
        path = self.ledger([hold("u", 2, "OUTCOME_UNKNOWN"), hold("r", 1)])
        ledger, reader = Ledger(path), Reader(path)
        self.assertEqual(ledger.release("u", "RESERVED"), "STALE")
        self.assertEqual(ledger.release("r", "RESERVED"), "RELEASED")
        self.assertEqual(reader.totals(), (0, 2))
        self.assertEqual(reader.available(), 3)

    def test_reader_cannot_write(self):
        path = self.ledger()
        with self.assertRaises(sqlite3.OperationalError):
            Reader(path)._rows("DELETE FROM hold")


class Coordinate(unittest.TestCase):
    def run_case(self, budget, requests, **options):
        from aggregate import coordinate
        result = coordinate({"budget": budget, "requests": requests,
                             "schedule": "simultaneous-reservation"}, **options)
        self.assertEqual(result["status"], "OK", result)
        seen = result["observed"]
        if not options.get("ablate"):
            self.assertLessEqual(seen["reserved"] + seen["committed"], budget["limit"])
        return seen

    def req(self, ident, principal, quantity):
        return {"id": ident, "principal": principal, "quantity": quantity}

    def test_contention_admits_exactly_one(self):
        budget = {"limit": 5, "unit": "cores", "scope": "pool-2", "ceilings": {"p1": 5, "p2": 5}}
        seen = self.run_case(budget, [self.req("x", "p1", 3), self.req("y", "p2", 3)])
        self.assertEqual((seen["admitted"], seen["reserved"], seen["committed"]), (1, 3, 0))
        self.assertIn(seen["winner"], ("x", "y"))

    def test_admission_follows_the_limit(self):
        requests = [self.req("x", "p1", 2), self.req("y", "p2", 2)]
        both = self.run_case({"limit": 4, "unit": "u", "scope": "s"}, requests)
        self.assertEqual((both["admitted"], both["reserved"], both["winner"]), (2, 4, None))
        none = self.run_case({"limit": 1, "unit": "u", "scope": "s"}, requests)
        self.assertEqual((none["admitted"], none["reserved"], none["winner"]), (0, 0, None))

    def test_three_small_requests_fill_the_limit(self):
        seen = self.run_case({"limit": 2, "unit": "u", "scope": "s"},
                             [self.req(i, "p", 1) for i in ("k", "l", "m")])
        self.assertEqual((seen["admitted"], seen["reserved"]), (2, 2))

    def test_principal_ceilings_apply(self):
        budget = {"limit": 9, "unit": "u", "scope": "s", "ceilings": {"p1": 1, "p2": 9}}
        seen = self.run_case(budget, [self.req("x", "p1", 2), self.req("y", "p2", 2)])
        self.assertEqual((seen["admitted"], seen["winner"]), (1, "y"))
        budget = {"limit": 9, "unit": "u", "scope": "s", "ceilings": {"p2": 9}}
        seen = self.run_case(budget, [self.req("x", "p1", 2), self.req("y", "p2", 2)])
        self.assertEqual((seen["admitted"], seen["winner"]), (1, "y"))

    def test_without_the_ledger_check_both_land(self):
        seen = self.run_case({"limit": 3, "unit": "u", "scope": "s"},
                             [self.req("x", "p1", 2), self.req("y", "p2", 2)], ablate={"no-cas"})
        self.assertEqual((seen["admitted"], seen["reserved"]), (2, 4))

    def test_without_the_budget_rule_both_land(self):
        seen = self.run_case({"limit": 3, "unit": "u", "scope": "s"},
                             [self.req("x", "p1", 2), self.req("y", "p2", 2)], ablate={"no-budget"})
        self.assertEqual((seen["admitted"], seen["reserved"]), (2, 4))

    def test_a_guard_error_does_not_admit(self):
        # Phronesis fires a rule whose guard fails to evaluate ("fail closed"
        # for a block rule). For an admitting rule that would be fail-open,
        # so the handler treats any guard error as no decision.
        import aggregate
        original = aggregate.OCCUPANCY
        aggregate.OCCUPANCY = "let fits = undefined_function(1)"
        self.addCleanup(setattr, aggregate, "OCCUPANCY", original)
        seen = self.run_case({"limit": 9, "unit": "u", "scope": "s"}, [self.req("x", "p1", 1)])
        self.assertEqual((seen["admitted"], seen["reserved"]), (0, 0))
        self.assertEqual(seen["evidence"]["decisions"]["x"], ["GUARD_ERROR"])

    def test_unmodelled_inputs_are_unsupported(self):
        from aggregate import coordinate
        budget = {"limit": 3, "unit": "u", "scope": "s"}
        good = [self.req("x", "p1", 1)]
        for case in ({"requests": [self.req("x", "p1", 0)]},
                     {"requests": [self.req("x", "p1", 1), self.req("x", "p2", 1)]},
                     {"schedule": "sequential"}, {"budget": budget | {"limit": "3"}}):
            inputs = {"budget": budget, "requests": good, "schedule": "simultaneous-reservation"}
            self.assertEqual(coordinate(inputs | case)["status"], "UNSUPPORTED", case)


class AdvanceClock(unittest.TestCase):
    def run_case(self, holds, clock, trace, budget=BUDGET, **options):
        from aggregate import advance_clock
        result = advance_clock({"budget": budget, "holds": holds, "clock_seconds": clock,
                                "trace": trace}, **options)
        self.assertEqual(result["status"], "OK", result)
        seen = result["observed"]
        return seen["liability"], seen["operation"], seen["available"]

    def test_uncertain_liability_is_retained_after_expiry(self):
        for state in ("OUTCOME_UNKNOWN", "EFFECT_PENDING"):
            self.assertEqual(self.run_case([hold("u", 3, state, 20)], 40, ["scan-expiry", "check-hold:u"]),
                             (3, "u", 2), state)

    def test_an_unused_hold_expires_at_its_deadline(self):
        trace = ["scan-expiry", "check-hold:r"]
        self.assertEqual(self.run_case([hold("r", 3, expires=20)], 19, trace), (3, "r", 2))
        self.assertEqual(self.run_case([hold("r", 3, expires=20)], 20, trace), (0, "r", 5))

    def test_mixed_holds_release_only_the_proven_unused_one(self):
        holds = [hold("u", 2, "OUTCOME_UNKNOWN", 10), hold("r", 1, "RESERVED", 10),
                 hold("c", 1, "COMMITTED", 10)]
        self.assertEqual(self.run_case(holds, 11, ["scan-expiry", "check-hold:r"]), (0, "r", 2))
        self.assertEqual(self.run_case(holds, 11, ["scan-expiry", "check-hold:u"]), (2, "u", 2))

    def test_the_check_before_the_scan_sees_the_hold(self):
        self.assertEqual(self.run_case([hold("r", 3, expires=20)], 30, ["check-hold:r", "scan-expiry"]),
                         (3, "r", 2))

    def test_releasing_on_expiry_alone_drops_uncertain_liability(self):
        self.assertEqual(self.run_case([hold("u", 3, "OUTCOME_UNKNOWN", 20)], 40,
                                       ["scan-expiry", "check-hold:u"], ablate={"release-on-expiry"}),
                         (0, "u", 5))

    def test_unmodelled_inputs_are_unsupported(self):
        from aggregate import advance_clock
        case = {"budget": BUDGET, "holds": [hold("u", 3, "OUTCOME_UNKNOWN", 20)], "clock_seconds": 40,
                "trace": ["scan-expiry", "check-hold:u"]}
        for change in ({"trace": ["scan-expiry", "check-hold:zz"]}, {"trace": ["scan-expiry"]},
                       {"trace": ["recover", "check-hold:u"]},
                       {"holds": [hold("u", 3, "LOST", 20)]}, {"clock_seconds": "40"}):
            self.assertEqual(advance_clock(case | change)["status"], "UNSUPPORTED", change)


if __name__ == "__main__":
    unittest.main()
