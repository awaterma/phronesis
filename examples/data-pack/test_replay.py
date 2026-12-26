"""Validate the archive of results separately from the external oracle."""

import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from replay import materialize
from test_contract import BINARY, CONTRACT, inputs


class Replay(unittest.TestCase):
    def test_mutating_group_membership_cannot_rewrite_prior_observations(self):
        with TemporaryDirectory() as tmp:
            original, altered = Path(tmp) / "original", Path(tmp) / "altered"
            materialize(original, inputs(CONTRACT["cases"][0]))
            case = next(c for c in CONTRACT["cases"] if c["id"] == "encounter-leakage")
            materialize(altered, inputs(case))
            self.assertNotEqual(
                (original / "data/holdout.csv").read_bytes(), (altered / "data/holdout.csv").read_bytes()
            )
            for name in ("training.json", "evaluation.json", "results.json"):
                self.assertEqual((original / name).read_bytes(), (altered / name).read_bytes(), name)

    @unittest.skipUnless(os.environ.get("PHR_DIRECT"), "requires the embedded Rust example")
    def test_replay_archives_three_decisions_and_new_receipts(self):
        from acceptance import run

        with TemporaryDirectory() as tmp:
            out = Path(tmp) / "receipts"
            self.assertTrue(run(out, BINARY, os.environ["PHR_DIRECT"]))
            summary = json.loads((out / "summary.json").read_bytes())
            self.assertEqual(len(summary["cases"]), 17)
            for case in summary["cases"]:
                self.assertTrue(case["matches"])
                self.assertEqual(case["decision"], case["ci"])
                self.assertEqual(case["decision"], case["embedded"])
                self.assertIn(case["id"], (out / "summary.md").read_text())
                where = out / case["id"]
                self.assertTrue((where / "bundle" / "croissant.json").is_file())
                report = json.loads((where / "result" / "report.json").read_bytes())
                self.assertEqual(report["decision"]["policy_sha256"], summary["policy_sha256"])
                self.assertEqual(report["lineage"], (where / "result" / "snapshot.lineage").read_text())
                self.assertNotIn("expected", report["evidence"])
            with self.assertRaises(FileExistsError):
                run(out, BINARY, os.environ["PHR_DIRECT"])
