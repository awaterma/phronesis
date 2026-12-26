"""An external author can prepare inputs without manufacturing approval."""

import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from local_files import digest
from shadow import evaluate
from test_contract import BINARY


class Prepare(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        header = "id,source_group,text,approved_for_training\n"
        (self.root / "train.csv").write_text(header + "a,g1,First,True\n")
        (self.root / "holdout.csv").write_text(header + "b,g2,Second,False\n")
        (self.root / "origin").write_text("Independent local examples")
        (self.root / "transform").write_text("capture 1")
        self.args = dict(
            train=self.root / "train.csv",
            holdout=self.root / "holdout.csv",
            source=self.root / "origin",
            transform=self.root / "transform",
            name="Example",
            description="Local test",
            license_id="urn:example:terms",
        )

    def bundle(self, name, **changes):
        from prepare import build

        path = self.root / name
        build(path, **dict(self.args, **changes))
        return path

    def test_authorization_is_a_separate_input_bound_to_original_bytes(self):
        path = self.bundle("request")
        self.assertFalse((path / "usage.json").exists())
        request = json.loads((path / "usage-request.json").read_bytes())
        self.assertIsNone(request["authorized"])
        self.assertIsNone(request["review"])
        report = evaluate(path, BINARY, stage="training")
        self.assertEqual(report["decision"]["outcome"], "hold")
        self.assertNotIn("training_input", report)
        approved = self.root / "review.json"
        approved.write_text(json.dumps(dict(request, authorized=True, review="synthetic-test-v1")))
        ready = self.bundle("ready", authorization=approved)
        result = evaluate(ready, BINARY, stage="training")
        self.assertEqual(result["decision"]["outcome"], "eligible")
        self.assertEqual(result["training_input"]["path"], "data/train.csv")
        self.assertEqual(result["training_input"]["sha256"], digest(self.args["train"].read_bytes()))
        self.assertNotIn("holdout", str(result["training_input"]))
        self.args["train"].write_bytes(self.args["train"].read_bytes().replace(b"First", b"Third"))
        new = self.bundle("revised", authorization=approved)
        replay = evaluate(new, BINARY, stage="training")
        self.assertEqual(replay["decision"]["outcome"], "hold")

    def test_preparation_never_overwrites_a_frozen_bundle(self):
        first = self.bundle("frozen")
        original = (first / "croissant.json").read_bytes()
        with self.assertRaises(FileExistsError):
            self.bundle("frozen", description="changed")
        self.assertEqual((first / "croissant.json").read_bytes(), original)

    def test_unapproved_and_crossed_rows_are_held(self):
        self.args["holdout"].write_text("id,source_group,text,approved_for_training\nb,g1,Other,False\n")
        self.args["train"].write_text("id,source_group,text,approved_for_training\na,g1,First,False\n")
        result = evaluate(self.bundle("crossed"), BINARY, stage="training")
        reasons = {r["reason"] for r in result["decision"]["reasons"]}
        self.assertIn("training_rows_unapproved", reasons)
        self.assertIn("source_group_overlap", reasons)

    def test_shared_example_id_is_rejected_even_with_distinct_group_names(self):
        self.args["holdout"].write_text("id,source_group,text,approved_for_training\na,g2,Other,False\n")
        result = evaluate(self.bundle("same-id"), BINARY, stage="training")
        self.assertIn("example_id_overlap", {r["reason"] for r in result["decision"]["reasons"]})

    def test_no_impersonation_of_upstream_receipts(self):
        path = self.bundle("unmeasured")
        self.assertFalse(
            any(
                (path / (name + ".json")).exists()
                for name in ("training", "evaluation", "export", "candidate")
            )
        )
