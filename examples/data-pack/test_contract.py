"""Black-box contract. Expected results exist only on the assertion side."""

import hashlib
import os
from pathlib import Path
import shutil
import tempfile
import unittest

from replay import CONTRACT, FIXTURE, inputs

BINARY = os.environ.get("PHR") or shutil.which("phr-mcp")


class Contract(unittest.TestCase):
    def test_external_contract_is_unchanged(self):
        self.assertEqual(
            hashlib.sha256(FIXTURE.read_bytes()).hexdigest(),
            "380aae8cf8652f6dfd1fc3675688784e463d51275d172c4c39325a028f6aa454",
        )
        self.assertEqual(len(CONTRACT["cases"]), 17)

    def test_native_decisions(self):
        """Neither case ID nor expected result enters collection or evaluation."""
        from replay import materialize
        from shadow import evaluate
        from compare import check

        snapshots = {}
        with tempfile.TemporaryDirectory() as tmp:
            for i, case in enumerate(CONTRACT["cases"]):
                with self.subTest(case=case["id"]):
                    root = Path(tmp) / str(i)
                    materialize(root, inputs(case))
                    result = evaluate(root, BINARY, stage="promotion")
                    summaries = result["decision"]
                    snapshots[case["id"]] = result["evidence"]
                    expected = case["expected"]
                    self.assertEqual(summaries["outcome"], expected["decision"], summaries)
                    reasons = {finding["reason"] for finding in summaries["reasons"]}
                    self.assertEqual(reasons, set(expected["required_reasons"]), summaries)
                    self.assertEqual(reasons, set(check(result["evidence"])))
                    self.assertEqual(bool(reasons), expected["decision"] == "hold")
                    self.assertEqual(result["mcp"]["status"]["status"], "fresh")
                    self.assertGreater(len(result["mcp"]["dependencies"]["results"]), 0)
                    self.assertEqual(result["mcp"]["firing"]["guard_errors"], [])
                    self.assertEqual(summaries["mode"], "shadow")
                    self.assertEqual(len(summaries["policy_sha256"]), 64)
                    self.assertEqual(len(summaries["candidate_sha256"]), 64)
                    self.assertTrue(
                        all(f["rule"] and f["evidence"] and f["remediation"] for f in summaries["reasons"])
                    )
                    if case["id"] == "new-weights-old-green-eval":
                        self.assertEqual(reasons, {"evaluation_artifact_mismatch"})
                        self.assertEqual(summaries["rerun"], ["evaluation"])
                        self.assertNotEqual(
                            summaries["candidate_sha256"],
                            result["evidence"]["evaluation"]["served_artifact"],
                        )
                    if case["id"] in {"metadata-only", "new-training-identical-weights"}:
                        self.assertEqual(summaries["rerun"], [])
            initial, edited = snapshots["valid-bundle"], snapshots["metadata-only"]
            self.assertNotEqual(initial["manifest_sha256"], edited["manifest_sha256"])
            for key in ["train_snapshot", "eval_snapshot", "training", "evaluation"]:
                self.assertEqual(initial[key], edited[key])

    def test_without_a_pack_no_green_replay(self):
        from replay import materialize
        from shadow import evaluate

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "sample"
            materialize(root, inputs(CONTRACT["cases"][0]))
            with self.assertRaises((OSError, RuntimeError)):
                evaluate(root, "/no/binary-here", stage="promotion")


if __name__ == "__main__":
    unittest.main()
