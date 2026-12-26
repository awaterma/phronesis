"""Negative controls that do not rely on symbolic booleans."""

import json
from pathlib import Path
import socket
import tempfile
import unittest
from unittest.mock import patch

from test_contract import BINARY, CONTRACT, inputs


class Controls(unittest.TestCase):
    def setUp(self):
        from replay import materialize

        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name) / "bundle"
        materialize(self.root, inputs(CONTRACT["cases"][0]))

    def alter(self, name, edit):
        path = self.root / name
        doc = json.loads(path.read_bytes())
        edit(doc)
        path.write_text(json.dumps(doc), encoding="utf-8")

    def assess(self, stage="promotion"):
        from shadow import evaluate

        return evaluate(self.root, BINARY, stage=stage)

    def reasons(self, stage="promotion"):
        result = self.assess(stage)
        return {row["reason"] for row in result["decision"]["reasons"]}

    def test_unknown_license_cannot_authorize_matching_usage(self):
        self.alter("croissant.json", lambda doc: doc.update(license="unknown"))
        self.alter("usage.json", lambda doc: doc.update(license="unknown"))
        self.assertIn("lineage_or_usage_unverified", self.reasons("training"))

    def test_evidence_includes_observer_and_snapshot_scoped_ids(self):
        from local_files import digest, identity

        result = self.assess()
        first = result["decision"]["snapshot_sha256"]
        self.assertEqual(result["decision"]["observer_sha256"], identity(result["observer"]))
        self.assertEqual(
            result["observer"]["adapter"]["evidence.py"],
            digest(Path(__file__).with_name("evidence.py").read_bytes()),
        )
        self.assertEqual(len(result["observer"]["mcp_sha256"]), 64)
        self.assertTrue(all(f["source"] == "local-shadow:" + first for f in result["mcp"]["facts"]))
        self.alter("training.json", lambda doc: doc.update(id="other-training-run"))
        second = self.assess()
        self.assertNotEqual(first, second["decision"]["snapshot_sha256"])
        self.assertTrue(
            {f["id"] for f in result["mcp"]["facts"]}.isdisjoint(f["id"] for f in second["mcp"]["facts"])
        )

    def test_lineage_has_usage_and_required_training_inputs(self):
        result = self.assess()
        links = result["mcp"]["dependencies"]["results"]
        roles = {link["args"][-1] for link in links}
        self.assertTrue(
            {
                "usage",
                "requires_code",
                "requires_config",
                "requires_checkpoint",
                "requires_actual_train_snapshot",
                "requires_served_artifact",
            }
            <= roles
        )

    def test_training_preflight_requires_no_candidate_or_past_receipts(self):
        for name in ["candidate", "training", "evaluation"]:
            (self.root / (name + ".json")).unlink()
        result = self.assess("training")
        self.assertEqual(result["decision"]["outcome"], "eligible")
        self.assertNotIn("evaluation", result["evidence"])
        self.assertIsNone(result["decision"]["candidate_sha256"])
        self.assertIn("missing_evaluation", self.reasons())

    def test_real_validator_and_receipts(self):
        data = self.assess()["evidence"]
        self.assertEqual(data["validator"]["version"], "1.1.1")
        self.assertEqual(data["validator"]["spec"], "http://mlcommons.org/croissant/1.1")
        self.assertTrue(data["validator"]["ran"])
        self.assertFalse(data["validator"]["errors"])
        self.assertEqual(len(data["resources"]), 2)
        self.assertTrue(all(x["declared"] == x["observed"] for x in data["resources"]))
        self.assertNotEqual(data["train_snapshot"], data["eval_snapshot"])

    def test_upstream_rejects_unresolvable_field_source(self):
        def break_source(doc):
            doc["recordSet"][0]["field"][0]["source"]["fileObject"]["@id"] = "absent.csv"

        self.alter("croissant.json", break_source)
        data = self.assess("training")["evidence"]["validator"]
        self.assertTrue(data["ran"])
        self.assertIn("upstream", str(data["errors"]))

    def test_same_revision_different_policy_cannot_reuse_prior_decision(self):
        self.alter("candidate.json", lambda doc: doc.update(policy_sha256="a" * 64))
        self.assertEqual(self.reasons(), {"decision_policy_mismatch"})

    def test_license_change_invalidates_usage_but_not_weights(self):
        self.alter("croissant.json", lambda d: d.update(license="urn:example:restricted"))
        self.assertEqual(self.reasons(), {"lineage_or_usage_unverified"})

    def test_an_input_changed_during_check_prevents_a_green_result(self):
        import shadow

        native = shadow._native

        def swap(*args):
            report = native(*args)
            (self.root / "served.bin").write_bytes(b"changed")
            return report

        with patch.object(shadow, "_native", swap):
            with self.assertRaisesRegex(RuntimeError, "changed"):
                self.assess()

    def test_empty_group_cannot_be_used_as_split_evidence(self):
        from replay import materialize

        cfg = inputs(CONTRACT["cases"][0])
        cfg["dataset"]["train_groups"][0] = "unknown"
        self.root = self.root / "next"
        materialize(self.root, cfg)
        self.assertEqual(self.reasons("training"), {"unresolved_or_mismatched_resource"})

    def test_snapshot_completeness_is_checked(self):
        import shadow

        prior = shadow.facts
        with patch.object(
            shadow, "facts", lambda data: [f for f in prior(data) if f["predicate"] != "dp_evaluation"]
        ):
            with self.assertRaisesRegex(RuntimeError, "incomplete"):
                self.assess()

    def test_missing_name_fails_local_profile(self):
        self.alter("croissant.json", lambda doc: doc.pop("name"))
        result = self.assess("training")
        self.assertTrue(result["evidence"]["validator"]["ran"])
        self.assertTrue(result["evidence"]["validator"]["errors"])
        self.assertIn("manifest_invalid_or_unsupported", self.reasons("training"))

    def test_no_network_context_or_remote_data(self):
        original = (self.root / "croissant.json").read_bytes()
        remote = "https://invalid.invalid/forbidden"
        for edit in (
            lambda d: d.update({"@context": remote}),
            lambda d: d["@context"].update({"@import": remote}),
            lambda d: d["recordSet"][0].update({"@context": remote}),
            lambda d: d["distribution"][0].update(contentUrl=remote),
            lambda d: d["distribution"][0].update(contentUrl="../train.csv"),
            lambda d: d["distribution"][0].update(contentUrl="file:///etc/passwd"),
        ):
            (self.root / "croissant.json").write_bytes(original)
            self.alter("croissant.json", edit)
            with patch.object(socket.socket, "connect", side_effect=AssertionError) as connect:
                result = self.assess("training")
                self.assertEqual(result["decision"]["outcome"], "hold")
                self.assertFalse(result["evidence"]["validator"]["ran"])
                connect.assert_not_called()

    def test_reject_duplicate_keys_and_bad_json(self):
        for text in ('{"@context": {}, "@context": {}}', '{"@id":'):
            (self.root / "croissant.json").write_text(text)
            self.assertIn("manifest_invalid_or_unsupported", self.reasons("training"))

    def test_refuse_symlinks_in_resource_path(self):
        path = self.root / "data"
        target = path.rename(self.root / "other")
        path.symlink_to(target, target_is_directory=True)
        self.assertIn("unresolved_or_mismatched_resource", self.reasons("training"))

    def test_changed_resource_bytes(self):
        with (self.root / "data/train.csv").open("ab") as stream:
            stream.write(b"\n")
        self.assertIn("unresolved_or_mismatched_resource", self.reasons("training"))

    def test_missing_generator(self):
        self.alter("croissant.json", lambda d: d.pop("prov:wasGeneratedBy"))
        self.assertIn("lineage_or_usage_unverified", self.reasons("training"))

    def test_missing_or_self_attested_evaluation(self):
        self.alter("evaluation.json", lambda d: d.update(observer="trainer"))
        self.assertIn("missing_evaluation", self.reasons())

    def test_training_receipt_required(self):
        (self.root / "training.json").unlink()
        self.assertEqual(self.reasons(), {"missing_or_untrusted_training_receipt"})

    def test_policy_revision_not_selected_by_candidate(self):
        self.alter("candidate.json", lambda d: d.update(policy_revision="policy-v0"))
        self.assertIn("decision_policy_mismatch", self.reasons())

    def test_changed_training_config(self):
        (self.root / "config.bin").write_bytes(b"different")
        self.assertEqual(self.reasons(), {"training_receipt_mismatch"})

    def test_raw_result_substitution_is_not_a_quality_failure(self):
        (self.root / "results.json").write_text('{"score":0.1}')
        self.assertEqual(self.reasons(), {"missing_evaluation"})

    def test_valid_export_chain(self):
        from replay import materialize
        from evidence import digest

        root = self.root / "exported"
        materialize(root, inputs(CONTRACT["cases"][-1]))
        self.root = root

        def identity(name):
            return digest((root / name).read_bytes())

        (root / "export.json").write_text(
            json.dumps(
                {
                    "id": "export-A",
                    "observer": "exporter",
                    "checkpoint": identity("checkpoint.bin"),
                    "served_artifact": identity("served.bin"),
                    "config": identity("export-config.bin"),
                }
            )
        )
        self.assertEqual(self.reasons(), set())
        (root / "export-config.bin").write_bytes(b"new export config")
        self.assertEqual(self.reasons(), {"missing_or_mismatched_export"})

    def test_unknown_review_is_not_approval(self):
        self.alter("usage.json", lambda doc: doc.update(review="unknown"))
        self.assertEqual(self.reasons("training"), {"lineage_or_usage_unverified"})

    def test_inconsistent_allowed_train_flag_on_holdout(self):
        from local_files import digest

        path = self.root / "data/holdout.csv"
        path.write_bytes(path.read_bytes().replace(b"False", b"True"))
        sha = digest(path.read_bytes())
        self.alter("croissant.json", lambda d: d["distribution"][1].update(sha256=sha))
        self.alter("usage.json", lambda d: d["resources"].update(holdout=sha))
        self.assertIn("holdout_marked_for_training", self.reasons("training"))

    def test_false_metadata_type_is_not_a_supported_split(self):
        self.alter(
            "croissant.json", lambda doc: doc["recordSet"][0]["field"][-1].update(dataType="sc:Text")
        )
        self.assertEqual(self.reasons("training"), {"unresolved_or_mismatched_resource"})

    def test_unreadable_training_request_does_not_create_output(self):
        from shadow import save

        report = self.assess("training")
        destination = self.root.parent / "exists"
        destination.mkdir()
        with self.assertRaises(FileExistsError):
            save(report, destination)
        self.assertFalse((destination / "report.json").exists())

    def test_invalid_stage_is_not_an_allow(self):
        with self.assertRaises(ValueError):
            self.assess("unknown")

    def test_unrelated_score_does_not_condemn_new_candidate(self):
        from replay import materialize

        stale = inputs(CONTRACT["cases"][2])
        stale["evaluation"]["score"] = 0.01
        self.root = self.root / "second"
        materialize(self.root, stale)
        self.assertEqual(self.reasons(), {"evaluation_artifact_mismatch"})


if __name__ == "__main__":
    unittest.main()
