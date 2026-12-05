import hashlib
from pathlib import Path
import unittest

from grade import grade, verify_lock, verify_receipt
from probes import design, initialize, architecture, closed_loop, publication, registry, test_run, yaml_registry, observe


ROOT = Path(__file__).resolve().parent


class GradeControlTests(unittest.TestCase):
    case = [{"id": "sample", "mode": "translated", "ac": "AC-05", "family": "test"}]

    def test_incorrect_verdict_is_a_failure(self):
        result = grade(self.case, [{"id": "sample", "expected": "block"}],
                       [{"id": "sample", "observed": "allow"}])
        self.assertEqual(result["counts"], {"fail": 1})

    def test_explicit_unsupported_never_counts_as_pass(self):
        result = grade(self.case, [{"id": "sample", "expected": "unsupported"}],
                       [{"id": "sample", "observed": "unsupported"}])
        self.assertEqual(result["counts"], {"unsupported": 1})

    def test_unexpected_unsupported_fails(self):
        result = grade(self.case, [{"id": "sample", "expected": "allow"}],
                       [{"id": "sample", "observed": "unsupported"}])
        self.assertEqual(result["counts"], {"unexpected_unsupported": 1})

    def test_duplicate_or_missing_rows_fail(self):
        for observed in ([], [{"id": "sample", "observed": "block"}] * 2):
            with self.subTest(observed=observed):
                with self.assertRaises(ValueError):
                    grade(self.case, [{"id": "sample", "expected": "block"}], observed)

    def test_wrong_provenance_rejected(self):
        receipt = {
            key + "_sha256": hashlib.sha256((ROOT / source).read_bytes()).hexdigest()
            for key, source in (("cases", "cases.json"), ("probes", "probes.py"),
                                ("rules", "rules.py"), ("projection", "projection.py"),
                                ("approval_public", "approval-public.pem"))
        }
        verify_receipt(receipt)
        for key in ("cases_sha256", "probes_sha256", "rules_sha256", "projection_sha256", "approval_public_sha256"):
            with self.subTest(key=key):
                with self.assertRaises(ValueError):
                    verify_receipt({**receipt, key: "0" * 64})

    def test_lock_matches_fixed_inputs(self):
        verify_lock()


class ProxyControlTests(unittest.TestCase):
    def test_missing_static_observations_are_unknown(self):
        self.assertEqual(observe("AC-04", {"proxy": "analysis-boundary", "basis": "static",
                                          "dependencies": None}), {"analysis_basis": "unknown"})

    def test_absent_export_not_empty_success(self):
        self.assertEqual(observe("AC-12", {"proxy": "journal-export", "export": None,
                                          "expected_count": 0, "expected_final": ""}),
                         {"journal_checkpoint": "unknown"})

    def test_high_review_still_unknown_without_change_class(self):
        self.assertEqual(observe("AC-12", {"proxy": "risk-class", "changes": ["unclassified"],
                                          "planned_review": "specialist"}),
                         {"fixture_review": "unknown"})

    def test_missing_engine_observation_does_not_use_catalog_claim(self):
        self.assertEqual(observe("AC-12", {"proxy": "engine-identity", "approved_sha256": "0" * 64}),
                         {"fixture_engine_identity": "unknown"})

    def test_package_identity_changes_for_ordinary_alternative(self):
        import hashlib
        pin = hashlib.sha256(b"policy baseline").hexdigest()
        self.assertEqual(observe("AC-12", {"proxy": "config-identity", "approved_sha256": pin,
                                          "content": "policy next"}), {"fixture_policy_identity": "different"})


class ProbeControlTests(unittest.TestCase):
    def test_declared_nonregular_path_not_ordinary(self):
        self.assertEqual(initialize({"path_kind": "symlink"}), {"init_candidate": "nonregular"})

    def test_unmodified_outside_path_does_not_block(self):
        self.assertEqual(design({"before": {"docs": "same"}, "after": {"docs": "same"},
                                 "editable": []}), {"observed_changes": "in-scope"})

    def test_invalid_json_dependency_type_not_empty_graph(self):
        self.assertEqual(architecture({"dependency_json": '{"module":"a","depends_on":false}',
                                       "forbidden": []}), {"nonpython_declaration": "invalid"})

    def test_nested_duplicate_is_detected_before_mapping(self):
        self.assertEqual(yaml_registry("root:\n  id: a\n  id: b\n"), {"yaml_keys": "duplicate"})

    def test_yaml_merge_is_out_of_subset(self):
        self.assertEqual(yaml_registry("root: {<<: {name: example}}"), {"yaml_keys": "malformed"})

    def test_partial_stage_is_not_published(self):
        self.assertEqual(publication({"before": [["m", "a"]], "after": [["m", "b"]], "cancel": True}),
                         {"publication": "complete"})

    def test_empty_test_run_does_not_count_as_success(self):
        self.assertEqual(test_run({"outcome": "zero"})["runner"], "zero")

    def test_dangling_relation_not_accepted(self):
        result = registry({"entities": [{"id": "ok", "kind": "fixture"}],
                           "relations": [["ok", "different"]]})
        self.assertEqual(result["links"], "unresolved")

    def test_disallowed_edge_is_not_counted_as_graph_cycle(self):
        result = architecture({"edges": [["a", "b"]], "forbidden": [["a", "b"]],
                               "as_of": "2026-01-01"})
        self.assertEqual(result, {"cycle": "false", "boundary": "disallowed"})

    def test_malformed_snapshot_cannot_be_positive_test_evidence(self):
        files = {"a.py": "def alpha(\n", "b.py": "def beta(): pass\n"}
        result = closed_loop({"design": {"design": None, "review_required": True},
                              "initial": files, "final": files, "test": {"outcome": "pass"}})
        self.assertEqual(result["runner"], "failed")


if __name__ == "__main__":
    unittest.main()
