"""Independent behavioral checks for the portable preference projection."""
import unittest

from adapter import evaluate


def inputs(tenets, observations=None, *, reverse=False, actions=("local", "remote")):
    primary, secondary = actions
    left, right = actions[::-1] if reverse else actions
    return {
        "candidate": {"type": left, "principal": "operator", "scope": "fleet"},
        "alternative": {"type": right, "principal": "operator", "scope": "fleet"},
        "declaration": {"facts": ["healthy"], "rules": [
            {"id": "allow", "modality": "MAY", "actions": [primary, secondary]}, *tenets,
        ]},
        "observations": {} if observations is None else observations,
        "compare_without_tenets": True,
    }


def tenet(name, first="local", second="remote", **extra):
    return {"id": name, "modality": "SHOULD", "prefer": first, "over": second} | extra


class PreferenceControls(unittest.TestCase):
    def test_swapping_candidates_swaps_preference(self):
        for reverse, expected in ((False, "LEFT_PREFERRED"), (True, "RIGHT_PREFERRED")):
            result = evaluate(inputs([tenet("p")], reverse=reverse))["observed"]
            self.assertEqual(result["preference"], expected)
            self.assertEqual(result["without_tenets"], "PERMITTED")
            self.assertEqual(result["alternative_authorization"], "PERMITTED")

    def test_false_guard_does_not_vote(self):
        self.assertEqual(evaluate(inputs([tenet("p", when="healthy")], {"healthy": False}))
                         ["observed"]["preference"], "INCOMPARABLE")

    def test_duplicate_uncertain_vote_cannot_change_known_direction(self):
        result = evaluate(inputs([tenet("p"), tenet("conditional", when="healthy")]))
        self.assertEqual(result["observed"]["preference"], "LEFT_PREFERRED")

    def test_opposite_uncertainty_can_change_known_direction(self):
        result = evaluate(inputs([tenet("p"), tenet("conditional", "remote", "local", when="healthy")]))
        self.assertEqual(result["observed"]["preference"], "UNKNOWN")

    def test_two_known_opposing_votes_establish_conflict(self):
        result = evaluate(inputs([tenet("p"), tenet("against", "remote", "local"),
                                  tenet("conditional", when="healthy")]))
        self.assertEqual(result["observed"]["preference"], "CONFLICT")

    def test_invalid_observation_not_coerced(self):
        result = evaluate(inputs([tenet("p", when="healthy")], {"healthy": "false"}))
        self.assertEqual(result["observed"]["preference"], "INVALID_EVIDENCE")

    def test_action_type_with_pattern_prefix_is_literal(self):
        instance = inputs([tenet("p", "?actual", "other")], actions=("?actual", "other"))
        self.assertEqual(evaluate(instance)["observed"]["preference"], "LEFT_PREFERRED")
        instance["candidate"]["type"] = "different"
        self.assertEqual(evaluate(instance)["status"], "UNSUPPORTED")


if __name__ == "__main__":
    unittest.main()
