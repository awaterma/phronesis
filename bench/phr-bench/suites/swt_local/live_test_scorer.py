"""Unit tests for the pure parts of the live scorer. Synthetic sources only.

    python3 -m unittest live_test_scorer    (from this directory)
"""
import sys
import types
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import live_ab  # noqa: E402
import live_probe  # noqa: E402


def helper_exception(module, name):
    """An exception class that looks as if a given module defined it."""
    return types.new_class(name, (Exception,), {}, lambda ns: ns.update(__module__=module))


class ProbeOutcome(unittest.TestCase):
    def test_sympy_xfail_and_skip_are_neutral(self):
        for module in live_probe.HELPERS:
            self.assertEqual(live_probe.outcome_of(helper_exception(module, "XFail")()), "xfail")
            self.assertEqual(live_probe.outcome_of(helper_exception(module, "Skipped")()), "skip")

    def test_xpass_and_lookalikes_stay_failures(self):
        self.assertEqual(live_probe.outcome_of(
            helper_exception("sympy.testing.pytest", "XPass")()), "fail:XPass")
        # A test file may define its own XFail; that is an ordinary failure.
        self.assertEqual(live_probe.outcome_of(
            helper_exception("pkg.tests.test_mod", "XFail")()), "fail:XFail")
        self.assertEqual(live_probe.outcome_of(AssertionError()), "fail:AssertionError")


class Verdict(unittest.TestCase):
    def verdict(self, buggy, fixed):
        return live_ab.verdict({"buggy": buggy, "fixed": fixed})

    def test_fail_to_pass_succeeds(self):
        result = self.verdict({"t::a": "fail:AssertionError"}, {"t::a": "pass"})
        self.assertEqual(result["fail_to_pass"], ["t::a"])
        self.assertTrue(result["success"])

    def test_expected_failure_beside_fail_to_pass_does_not_spoil_it(self):
        result = self.verdict({"t::a": "fail:ValueError", "t::b": "xfail"},
                              {"t::a": "pass", "t::b": "xfail"})
        self.assertTrue(result["success"])
        self.assertEqual(result["expected_failure_or_skipped_after_fix"], ["t::b"])

    def test_only_neutral_outcomes_do_not_succeed(self):
        result = self.verdict({"t::a": "xfail", "t::b": "skip"}, {"t::a": "xfail", "t::b": "skip"})
        self.assertFalse(result["success"])
        self.assertEqual(result["fail_to_pass"], [])

    def test_skip_before_fix_is_not_a_failure(self):
        self.assertFalse(self.verdict({"t::a": "skip"}, {"t::a": "pass"})["success"])

    def test_failure_after_fix_spoils_success(self):
        for after in ("fail:XPass", "fail:AssertionError", "import-error:ImportError", "timeout"):
            result = self.verdict({"t::a": "fail:X", "t::b": "fail:X"},
                                  {"t::a": "pass", "t::b": after})
            self.assertFalse(result["success"], after)
            self.assertEqual(result["not_passing_after_fix"], ["t::b"])

    def test_import_error_before_fix_is_not_fail_to_pass(self):
        # Unchanged rule: only a test that ran and raised counts as failing before the fix.
        self.assertFalse(self.verdict({"t::a": "import-error:ImportError"}, {"t::a": "pass"})["success"])

    def test_nothing_run_does_not_succeed(self):
        self.assertFalse(self.verdict({}, {})["success"])


BASE = '''
from mod import f, g
x, y = f("x"), f("y")
EXPECTED = "a"
def helper(v):
    return g(v) + EXPECTED
def outer(v):
    return helper(v)
def test_direct():
    assert f(x) == EXPECTED
def test_via_helper():
    assert outer(y)
def test_other():
    assert g(y)
def check_not_a_test():
    assert False
'''


def edit(old, new):
    assert old in BASE, old
    return BASE.replace(old, new)


class ChangedTests(unittest.TestCase):
    def changed(self, new, old=BASE):
        return live_ab.changed_test_names(old, new)

    def test_unchanged_file_has_no_changed_tests(self):
        self.assertEqual(self.changed(BASE), [])

    def test_new_and_edited_tests_are_found(self):
        new = edit("def test_other():\n    assert g(y)",
                   "def test_other():\n    assert g(x)\ndef test_new():\n    assert f(1)")
        self.assertEqual(self.changed(new), ["test_new", "test_other"])

    def test_removed_decorator_is_a_change(self):
        decorated = edit("def test_other():", "@XFAIL\ndef test_other():")
        self.assertEqual(self.changed(BASE, old=decorated), ["test_other"])

    def test_changed_module_constant_reaches_its_tests(self):
        # The tests that read the constant directly or through helpers; not the others.
        new = edit('EXPECTED = "a"', 'EXPECTED = "b"')
        self.assertEqual(self.changed(new), ["test_direct", "test_via_helper"])

    def test_changed_helper_reaches_tests_transitively(self):
        new = edit("return g(v) + EXPECTED", "return g(v, 1) + EXPECTED")
        self.assertEqual(self.changed(new), ["test_via_helper"])

    def test_removed_helper_reaches_its_callers(self):
        new = edit("def outer(v):\n    return helper(v)\n", "")
        self.assertEqual(self.changed(new), ["test_via_helper"])

    def test_extending_an_unpacking_assignment_does_not_reach_old_names(self):
        new = edit('x, y = f("x"), f("y")', 'x, y, z = f("x"), f("y"), f("z")')
        self.assertEqual(self.changed(new), [])

    def test_non_test_functions_are_never_run(self):
        new = edit("assert False", "assert True")
        self.assertEqual(self.changed(new), [])

    def test_unparseable_candidate_and_missing_base(self):
        self.assertIsNone(self.changed("def test_x(:\n"))
        self.assertEqual(self.changed(BASE, old=None), ["test_direct", "test_other", "test_via_helper"])
        self.assertEqual(self.changed(BASE, old="def broken(:\n"),
                         ["test_direct", "test_other", "test_via_helper"])


class Interpreters(unittest.TestCase):
    def test_parse_and_choose(self):
        table = live_ab.parse_interpreters(["1.0=/opt/a/bin/python", "1.1=/opt/b/bin/python"])
        self.assertEqual(table, {"1.0": Path("/opt/a/bin/python"), "1.1": Path("/opt/b/bin/python")})
        default = Path("/opt/default/bin/python")
        self.assertEqual(live_ab.interpreter(table, default, {"version": "1.1"}), Path("/opt/b/bin/python"))
        self.assertEqual(live_ab.interpreter(table, default, {"version": "1.9"}), default)
        self.assertEqual(live_ab.interpreter(table, default, {}), default)

    def test_rejects_malformed_and_relative_entries(self):
        for bad in (["1.0"], ["=/opt/a/bin/python"], ["1.0=bin/python"], ["1.0=/a", "1.0=/b"]):
            with self.assertRaises(ValueError, msg=bad):
                live_ab.parse_interpreters(bad)

    def test_keeps_venv_symlink_path(self):
        # A venv's python is a symlink; resolving it would leave the venv.
        table = live_ab.parse_interpreters(["1.0=/opt/venv/bin/../bin/python"])
        self.assertEqual(str(table["1.0"]), "/opt/venv/bin/../bin/python")


if __name__ == "__main__":
    unittest.main()
