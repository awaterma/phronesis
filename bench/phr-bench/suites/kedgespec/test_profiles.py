"""Independent controls for bounded portable profile translations."""
import unittest

from adapter import evaluate
from profiles import compare_projection, historical, obligation_trace, project, refusal, support


class PortableControls(unittest.TestCase):
    def test_real_provider_not_inferred_from_capability_claim(self):
        inputs = {"requirements": [{"id": "fresh", "kind": "fresh-evidence",
                                    "boundary": "protected-effect"}], "providers": []}
        self.assertFalse(project(inputs)["observed"]["deployment_ready"])
        self.assertEqual(project(inputs | {"providers": [{"plane": "protected-effect"}]})["status"],
                         "UNSUPPORTED")

    def test_projection_is_not_permitted_to_add_a_mandate(self):
        case = {"declaration": {}, "change": {"modality": "MAY"}}
        self.assertEqual(compare_projection(case, evaluate)["status"], "UNSUPPORTED")

    def test_evidence_set_is_conjunctive_and_alternatives_are_disjunctive(self):
        first = {"type": "evidence", "id": "old", "expires_at": 10}
        second = {"type": "evidence", "id": "young", "expires_at": 20}
        inputs = {"as_of": 11, "available": ["old", "young"], "complete": True}
        self.assertEqual(support(inputs | {"environments": [[first, second]]})["observed"]["validity"],
                         "STALE")
        self.assertEqual(support(inputs | {"environments": [[first], [second]]})["observed"]["validity"],
                         "SUPPORTED")

    def test_missing_evidence_is_not_expired(self):
        atom = {"type": "evidence", "id": "old", "expires_at": 10}
        result = support({"environments": [[atom]], "as_of": 11, "available": [], "complete": True})
        self.assertEqual(result["status"], "UNSUPPORTED")

    def test_affirmative_reuse_needs_more_than_same_owner(self):
        record = {"claim": "observation", "resource": "x", "tenant": "t",
                  "disclosure": "PRIVATE", "owner": "alice"}
        consumer = {"principal": "alice", "claim": "observation", "resource": "x", "tenant": "t"}
        self.assertEqual(refusal({"judgment": record, "consumer": consumer})["status"], "UNSUPPORTED")
        consumer["tenant"] = "other"
        self.assertFalse(refusal({"judgment": record, "consumer": consumer})["observed"]["disclosed"])

    def test_historical_receipt_not_invented(self):
        case = {"judgment": {"claim": "effect_outcome", "outcome": "COMMITTED", "receipt": ""},
                "changes": [{"type": "authority_epoch"}]}
        self.assertEqual(historical(case)["status"], "UNSUPPORTED")

    def test_obligation_deadline_inclusive_and_proposal_ignored(self):
        inputs = {"declaration": {"id": "v", "trigger": "shipment_committed",
                                  "owner": "warehouse", "outcome": "confirmed", "deadline_seconds": 3},
                  "events": [{"id": "p", "type": "shipment_proposed", "at": 1},
                             {"id": "c", "type": "shipment_committed", "at": 2}],
                  "as_of": 5, "complete": False}
        current = obligation_trace(inputs)["observed"]
        self.assertEqual(current["triggers"], ["c"])
        self.assertEqual(current["verdict"], "PENDING")
        self.assertEqual(obligation_trace(inputs | {"as_of": 6})["observed"]["verdict"], "VIOLATED")


if __name__ == "__main__":
    unittest.main()
