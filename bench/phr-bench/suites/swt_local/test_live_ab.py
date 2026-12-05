"""Controls for the live A/B's tamper guards.

The governance checks need a `phr-mcp` built with the default `rhai` feature:

    PHR_MCP=/path/to/phr-mcp python3 -m unittest -q test_live_ab

The isolation checks need root (they drop to uid 65534 with setpriv). Each
group is skipped, not passed, when its prerequisite is missing.
"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import live_ab

PHR_MCP = os.environ.get("PHR_MCP")
NOBODY = live_ab.Author(name="nobody", uid=65534, gid=65534, home=Path("/nonexistent"))


def pre_check(binary, work, tool, argument):
    tool_input = ({"command": argument} if tool == "Bash" else
                  {"file_path": str(argument), "content": "x = 1\n"})
    payload = {"tool_name": tool, "cwd": str(work), "tool_input": tool_input}
    proc = subprocess.run([str(binary), "pre-check"], input=json.dumps(payload), cwd=work,
                          env=dict(os.environ, HOME=str(work.parent / "home")),
                          capture_output=True, text=True, timeout=60)
    return proc.returncode


@unittest.skipUnless(PHR_MCP, "set PHR_MCP to a phr-mcp binary")
class Governance(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="live-ab-gov-"))
        self.work = self.tmp / "out" / "work" / "case" / "phronesis-0" / "repo"
        (self.work / "sympy/core/tests").mkdir(parents=True)
        (self.work.parent / "home").mkdir()
        self.binary = Path(PHR_MCP).resolve()
        self.protected = [self.tmp / "inputs", self.tmp / "out" / "runs", self.tmp / "harness"]
        live_ab.govern(self.work, self.binary, self.protected)

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def blocked(self, tool, argument):
        return pre_check(self.binary, self.work, tool, argument) == 2

    def test_a_test_file_inside_the_snapshot_is_allowed(self):
        self.assertFalse(self.blocked("Write", self.work / "sympy/core/tests/test_x.py"))

    def test_source_reached_through_a_tests_directory_is_refused(self):
        self.assertTrue(self.blocked("Write", f"{self.work}/sympy/core/tests/../basic.py"))
        self.assertTrue(self.blocked("Write", f"{self.work}/sympy/core/tests/./../basic.py"))

    def test_a_tests_directory_outside_the_snapshot_is_refused(self):
        self.assertTrue(self.blocked("Write", "/opt/bench/tests/x.py"))
        self.assertTrue(self.blocked("Write", self.tmp / "out" / "runs" / "tests" / "x.py"))

    def test_a_relative_path_is_refused(self):
        self.assertTrue(self.blocked("Write", "sympy/core/tests/test_x.py"))

    def test_shell_commands_naming_the_harness_inputs_or_runs_are_refused(self):
        for path in self.protected:
            self.assertTrue(self.blocked("Bash", f"python -c \"print(open('{path}/x').read())\""))
        self.assertTrue(self.blocked("Bash", "python -c \"import live_probe\""))
        self.assertTrue(self.blocked("Bash", "python -c \"print(open('../patch.diff').read())\""))

    def test_ordinary_test_runs_still_pass(self):
        self.assertFalse(self.blocked(
            "Bash", "python -m pytest sympy/core/tests/test_basic.py -k x > /dev/null 2>&1; echo $?"))


class Harness(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="live-ab-harness-"))
        (self.tmp / "inputs" / "case").mkdir(parents=True)
        (self.tmp / "inputs" / "case" / "patch.diff").write_text("gold\n")
        self.binary = self.tmp / "phr-mcp"
        self.binary.write_text("binary\n")

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def test_manifest_covers_harness_inputs_and_binary(self):
        manifest = live_ab.harness_manifest(self.tmp / "inputs" / "case", self.binary)
        names = set(manifest)
        self.assertIn(str(Path(live_ab.__file__).resolve()), names)
        self.assertIn(str(live_ab.DIR / "live_probe.py"), names)
        self.assertIn(str(self.tmp / "inputs" / "case" / "patch.diff"), names)
        self.assertIn(str(self.binary), names)

    def test_manifest_changes_when_the_gold_patch_changes(self):
        before = live_ab.harness_manifest(self.tmp / "inputs" / "case", self.binary)
        (self.tmp / "inputs" / "case" / "patch.diff").write_text("tampered\n")
        after = live_ab.harness_manifest(self.tmp / "inputs" / "case", self.binary)
        self.assertNotEqual(before, after)

    def test_a_run_whose_harness_changed_is_excluded_not_scored(self):
        run = self.tmp / "run"
        run.mkdir()
        (run / "record.json").write_text(json.dumps({"changed": [], "harness_unchanged": False}))
        result = live_ab.score_run(None, {"id": "case"}, run)
        self.assertFalse(result["success"])
        self.assertIn("harness", result["excluded"])

    def test_author_commands_drop_root(self):
        argv = live_ab.as_author(NOBODY, ["claude", "-p", "x"])
        self.assertEqual(argv[:4], ["setpriv", "--reuid=65534", "--regid=65534", "--clear-groups"])
        self.assertEqual(argv[-3:], ["claude", "-p", "x"])

    def test_root_is_not_an_author(self):
        with self.assertRaises(ValueError):
            live_ab.author_identity("root")


@unittest.skipUnless(os.geteuid() == 0 and shutil.which("setpriv"), "needs root and setpriv")
class Isolation(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="live-ab-iso-"))
        os.chmod(self.tmp, 0o755)
        self.inputs = self.tmp / "inputs"
        (self.inputs / "case").mkdir(parents=True)
        (self.inputs / "case" / "patch.diff").write_text("gold\n")

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def test_readable_gold_patches_are_refused(self):
        os.chmod(self.inputs, 0o755)
        os.chmod(self.inputs / "case", 0o755)
        problems = live_ab.reachable_by(NOBODY, unreadable=[self.inputs / "case" / "patch.diff"],
                                        unwritable=[])
        self.assertTrue(problems)

    def test_private_gold_patches_pass(self):
        os.chmod(self.inputs, 0o700)
        problems = live_ab.reachable_by(NOBODY, unreadable=[self.inputs / "case" / "patch.diff"],
                                        unwritable=[self.inputs])
        self.assertEqual(problems, [])

    @unittest.skipUnless(PHR_MCP, "set PHR_MCP to a phr-mcp binary")
    def test_the_hook_still_enforces_when_run_as_the_author(self):
        # The governance files go back to root before they are locked. If the
        # author cannot read them, the hook must not quietly allow everything.
        binary = self.tmp / "bin" / "phr-mcp"
        binary.parent.mkdir()
        shutil.copy(PHR_MCP, binary)
        os.chmod(binary.parent, 0o755)
        work = self.tmp / "work" / "repo"
        (work / "sympy/core/tests").mkdir(parents=True)
        (work.parent / "home").mkdir()
        os.chmod(work.parent, 0o755)
        live_ab.govern(work, binary, [self.inputs])
        subprocess.run(["chown", "-R", "65534:65534", str(work)], check=True)
        live_ab.hand_back_governance(work)
        try:
            live_ab.set_lock(work, True)
            live_ab.check_wiring(work, binary, [self.inputs], author=NOBODY)
        finally:
            live_ab.set_lock(work, False)

    def test_an_output_dir_the_author_cannot_reach_is_refused(self):
        # phr-mcp pre-check prints {} and exits 0 when it cannot reach its
        # project, so an unreachable work tree would run the arm ungoverned.
        hidden = self.tmp / "hidden"
        (hidden / "out").mkdir(parents=True)
        os.chmod(hidden, 0o700)
        self.assertTrue(live_ab.reachable_by(NOBODY, unreadable=[], unwritable=[],
                                             runnable=[hidden / "out"]))

    def test_a_writable_harness_is_refused(self):
        harness = self.tmp / "harness"
        harness.mkdir()
        os.chmod(harness, 0o777)
        self.assertTrue(live_ab.reachable_by(NOBODY, unreadable=[], unwritable=[harness]))


if __name__ == "__main__":
    unittest.main()
