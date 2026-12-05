"""LIFECYCLE, AGGREGATE and OBLIGATION through the unchanged upstream scorer.

Needs PHR_MCP (a build with `observe_effect`) and KEDGESPEC_UPSTREAM (a local
Git repository holding the revision in upstream.lock.json). The staged run.py
and vectors are verified against the locked digests before use. The
executable identity is not checked here; run_reference.py does that for
receipts. Vector IDs appear only here, to read the scorer's rows; no handler
sees them.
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
LIFECYCLE = ("exact-approval-binding", "adoption-unknown", "obsolete-proposal")
AGGREGATE = ("shared-budget-contention", "uncertain-liability-survives-expiry")
CLAIMS = ("LIFECYCLE", "AGGREGATE", "OBLIGATION")


@unittest.skipUnless(UPSTREAM and os.environ.get("PHR_MCP"),
                     "set KEDGESPEC_UPSTREAM and PHR_MCP to score the experimental profiles")
class UnchangedScorer(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory(prefix="phr-experimental-score-")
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

    def score(self, name, claims, *command):
        output = self.stage / f"{name}.json"
        env = {"PATH": os.defpath, "HOME": self.tmp.name, "LANG": "C.UTF-8", "TZ": "UTC",
               "PHR_MCP": os.environ["PHR_MCP"], "PYTHONNOUSERSITE": "1",
               "PYTHONDONTWRITEBYTECODE": "1"}
        profiles = [arg for claim in claims for arg in ("--profile", claim)]
        done = subprocess.run([sys.executable, str(self.stage / "conformance/run.py"),
                               "--implementation", "control:" + name, *profiles,
                               "--output", str(output), "--", *command],
                              cwd=self.stage, env=env, capture_output=True, text=True, timeout=600)
        report = json.loads(output.read_text(encoding="utf-8"))
        return done.returncode, report, {row["id"]: row for row in report["vectors"]}

    def adapter(self, *flags):
        return (sys.executable, str(HERE / "experimental_adapter.py"), *flags)

    def test_qualified_adapter_still_reports_these_vectors_unsupported(self):
        code, report, rows = self.score("qualified", CLAIMS, sys.executable, str(HERE / "adapter.py"))
        self.assertEqual(code, 1)
        self.assertEqual({report["profile_results"][c] for c in CLAIMS}, {"FAILED"})
        self.assertEqual({rows[i]["status"] for i in LIFECYCLE + AGGREGATE}, {"UNSUPPORTED"})

    def test_experimental_profiles_pass_with_model_evidence(self):
        code, report, rows = self.score("experimental", CLAIMS, *self.adapter())
        self.assertEqual(code, 0, report["profile_results"])
        self.assertEqual(set(report["profile_results"].values()), {"PASSED"})
        self.assertEqual(report["executed_vectors"], 22)
        for ident in LIFECYCLE + AGGREGATE:
            evidence = rows[ident]["observed"]["evidence"]
            self.assertEqual(evidence["provider"], "disposable-sqlite", ident)
            self.assertIn("not a production system", evidence["model"], ident)

    def ablated(self, flag, claim, ident):
        code, report, rows = self.score("ablate-" + flag, (claim,), *self.adapter("--ablate", flag))
        self.assertEqual((code, report["profile_results"][claim], rows[ident]["status"]),
                         (1, "FAILED", "FAILED"))
        return set(rows[ident]["differences"])

    def test_scorer_fails_the_arm_without_the_plan_binding(self):
        # provider_mutated is read from the target by a separate connection.
        self.assertEqual(self.ablated("binding", "LIFECYCLE", LIFECYCLE[0]),
                         {"apply", "provider_mutated"})

    def test_scorer_fails_the_arm_that_trusts_the_record(self):
        self.assertEqual(self.ablated("trust-record", "LIFECYCLE", LIFECYCLE[1]),
                         {"effective", "synchronized"})

    def test_scorer_fails_the_arm_that_lets_the_proposal_pick_authority(self):
        # effect is read from the effect target by a separate connection.
        self.assertEqual(self.ablated("proposal-authority", "LIFECYCLE", LIFECYCLE[2]),
                         {"effect", "obsolete_authority_used"})

    def test_scorer_fails_both_halves_of_the_reservation(self):
        for flag in ("no-cas", "no-budget"):
            self.assertLessEqual({"admitted", "reserved"},
                                 self.ablated(flag, "AGGREGATE", AGGREGATE[0]), flag)

    def test_scorer_fails_the_arm_that_releases_on_expiry_alone(self):
        self.assertEqual(self.ablated("release-on-expiry", "AGGREGATE", AGGREGATE[1]),
                         {"liability", "available"})


if __name__ == "__main__":
    unittest.main()
