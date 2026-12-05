"""EFFECT checks through the unchanged upstream scorer.

Needs PHR_MCP and KEDGESPEC_UPSTREAM (a local Git repository holding the
revision in upstream.lock.json). The staged run.py and vectors are verified
against the locked digests before use. The executable identity is not
checked here; run_reference.py does that for receipts.
"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
LOCK = json.loads((HERE / "upstream.lock.json").read_text(encoding="utf-8"))
UPSTREAM = os.environ.get("KEDGESPEC_UPSTREAM")
IDS = ("wrong-operation-binding", "unknown-outcome-reconciles")
ECHO = ("import json,sys; i=json.load(sys.stdin)['input']; "
        "print(json.dumps({'status':'OK','observed':{'admission':'REFUSED','effects':0} "
        "if i['scenario']=='bind_operation' else {'initial_outcome':'UNKNOWN',"
        "'reconciled_outcome':'COMMITTED','effects':1,'same_receipt':True}}))")


@unittest.skipUnless(UPSTREAM and os.environ.get("PHR_MCP"),
                     "set KEDGESPEC_UPSTREAM and PHR_MCP to score EFFECT")
class UnchangedScorer(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory(prefix="phr-effect-score-")
        cls.addClassCleanup(cls.tmp.cleanup)
        cls.stage = Path(cls.tmp.name)
        archive = cls.stage / "source.tar"
        archive.write_bytes(subprocess.check_output(
            ["git", "-C", UPSTREAM, "archive", "--format=tar", LOCK["revision"], "conformance"]))
        with tarfile.open(archive) as bundle:
            bundle.extractall(cls.stage, filter="data")
        for name in ("conformance/run.py", "conformance/vectors.json",
                     "conformance/specification-version.json"):
            digest = hashlib.sha256((cls.stage / name).read_bytes()).hexdigest()
            if digest != LOCK["sha256"][name]:
                raise AssertionError(f"upstream digest mismatch for {name}")

    def score(self, name, *command):
        output = self.stage / f"{name}.json"
        env = {"PATH": os.defpath, "HOME": self.tmp.name, "LANG": "C.UTF-8", "TZ": "UTC",
               "PHR_MCP": os.environ["PHR_MCP"], "PYTHONNOUSERSITE": "1"}
        done = subprocess.run([sys.executable, str(self.stage / "conformance/run.py"),
                               "--implementation", "control:" + name, "--profile", "EFFECT",
                               "--output", str(output), "--", *command],
                              cwd=self.stage, env=env, capture_output=True, text=True, timeout=300)
        report = json.loads(output.read_text(encoding="utf-8"))
        return done.returncode, report, {row["id"]: row for row in report["vectors"]}

    def adapter(self, *flags):
        return (sys.executable, str(HERE / "effect_adapter.py"), *flags)

    def test_qualified_adapter_still_reports_effect_unsupported(self):
        code, report, rows = self.score("qualified", sys.executable, str(HERE / "adapter.py"))
        self.assertEqual((code, report["profile_results"]["EFFECT"]), (1, "FAILED"))
        self.assertEqual([rows[ident]["status"] for ident in IDS], ["UNSUPPORTED"] * 2)

    def test_effect_profile_passes_with_provider_evidence(self):
        code, report, rows = self.score("boundary", *self.adapter())
        self.assertEqual((code, report["profile_results"]), (0, {"EFFECT": "PASSED", "CORE": "PASSED"}))
        self.assertEqual(report["executed_vectors"], 13)
        for ident in IDS:
            evidence = rows[ident]["observed"]["evidence"]
            self.assertEqual(evidence["provider"], "disposable-sqlite")
            self.assertEqual(evidence["effects_read_by"], "separate read-only connection")
        self.assertEqual(len(rows[IDS[1]]["observed"]["evidence"]["receipt"]), 64)

    def test_scorer_fails_the_arm_that_double_applies(self):
        code, report, rows = self.score("double", *self.adapter("--ablate", "replay",
                                                              "--broken-provider"))
        self.assertEqual((code, rows[IDS[1]]["status"]), (1, "FAILED"))
        self.assertEqual(rows[IDS[1]]["differences"]["effects"]["observed"], 2)

    def test_upstream_binding_vector_separates_the_binding_only_by_self_report(self):
        # The fixture's presented version is stale for its own target, so with
        # the binding ablated the provider's precondition still prevents the
        # effect. The scorer catches the arm on `admission`, which the adapter
        # reports about itself; the independently read `effects` stays 0.
        # test_effect.py holds the control where the effect count differs.
        code, report, rows = self.score("unbound", *self.adapter("--ablate", "binding"))
        self.assertEqual((code, rows[IDS[0]]["status"]), (1, "FAILED"))
        self.assertEqual(set(rows[IDS[0]]["differences"]), {"admission"})

    def test_scorer_alone_accepts_fixed_answers(self):
        # Agreement with the scorer is necessary, not sufficient: a program that
        # touches nothing also passes these two vectors.
        code, report, rows = self.score("echo", sys.executable, "-c", ECHO)
        self.assertEqual([rows[ident]["status"] for ident in IDS], ["PASSED"] * 2)


if __name__ == "__main__":
    unittest.main()
