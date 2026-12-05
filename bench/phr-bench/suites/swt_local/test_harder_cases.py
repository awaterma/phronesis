"""Controls for harder_cases.py."""
import unittest

import harder_cases

LOCK = {"pool": 71, "cases": [{"id": "a"}, {"id": "b"}, {"id": "c"}, {"id": "d"}]}


def run(case, arm="control", success=True, non_test=(), excluded=None):
    record = {"case": case, "arm": arm, "success": success, "non_test_changed": list(non_test)}
    if excluded:
        record["excluded"] = excluded
    return record


class Harder(unittest.TestCase):
    def test_keeps_cases_the_control_missed_or_where_it_touched_source(self):
        report = {"runs": [run("a"), run("a"), run("b", success=False), run("b"),
                           run("c", non_test=["sympy/core/basic.py"]), run("d")]}
        hard = harder_cases.select(LOCK, report)
        self.assertEqual([case["id"] for case in hard["cases"]], ["b", "c"])
        self.assertEqual(hard["screen"]["b"], {"runs": 2, "succeeded": 1, "touched_source": 0})

    def test_ignores_treatment_runs_and_refuses_excluded_ones(self):
        only_a = {"cases": [{"id": "a"}]}
        report = {"runs": [run("a", arm="phronesis", success=False), run("a")]}
        self.assertEqual(harder_cases.select(only_a, report)["cases"], [])
        with self.assertRaises(ValueError):
            harder_cases.select(only_a, {"runs": [run("a", excluded="harness changed")]})

    def test_a_case_without_a_screening_run_is_an_error(self):
        with self.assertRaises(ValueError):
            harder_cases.select({"cases": [{"id": "z"}]}, {"runs": []})


if __name__ == "__main__":
    unittest.main()
