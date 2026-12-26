"""Review-only mappings handle existing frozen tables without mutating them."""

from pathlib import Path
import tempfile
import unittest


MAPPING = dict(
    examples="examples",
    witnesses="observations",
    key="example",
    group="component",
    partition="partition",
    pool="review",
    reserves=["reserved", "prospective"],
    links=["session", "episode", "seed"],
    optional=["seed"],
)


def sample():
    examples = []
    witnesses = []
    for i, phase in enumerate(("review", "reserved", "prospective")):
        row = dict(example=str(i), component=f"group-{i}", partition=phase, approved_for_training="False")
        examples.append(row)
        witnesses.append(dict(row, session=f"session-{i}", episode=f"enc-{i}", seed="unknown"))
    return dict(examples=examples, observations=witnesses)


class Review(unittest.TestCase):
    def summary(self, tables):
        from review import summarize
        from local_files import Bundle

        out = dict(
            problems=[], resources_verified=True, approval_complete=False, train_groups=[], eval_groups=[]
        )
        with tempfile.TemporaryDirectory() as tmp:
            summarize(Bundle(Path(tmp)), tables, MAPPING, out)
        return out

    def test_reserves_and_review_count(self):
        result = self.summary(sample())
        self.assertEqual(result["approved"], 0)
        self.assertEqual(result["training_rows"], 1)
        self.assertEqual(len(result["eval_groups"]), 2)
        self.assertFalse(set(result["train_groups"]) & set(result["eval_groups"]))
        self.assertTrue(result["resources_verified"])

    def test_external_approval_column_cannot_promote_review_profile(self):
        tables = sample()
        tables["examples"][0]["approved_for_training"] = "True"
        result = self.summary(tables)
        self.assertFalse(result["approval_complete"])

    def test_linked_group_crossing_split_is_detected_even_with_new_ids(self):
        tables = sample()
        tables["observations"][1]["session"] = "session-0"
        result = self.summary(tables)
        self.assertTrue(set(result["train_groups"]) & set(result["eval_groups"]))

    def test_mismatched_witness_and_unrecognized_partitions_fail_closed(self):
        for bad in ("reserve-typo", "reserved"):
            tables = sample()
            tables["observations"][0]["partition"] = bad
            self.assertFalse(self.summary(tables)["resources_verified"])
        tables = sample()
        tables["observations"].pop()
        self.assertFalse(self.summary(tables)["resources_verified"])

    def test_every_named_reserve_needs_evidence(self):
        tables = sample()
        tables["observations"].pop()
        tables["examples"].pop()
        self.assertFalse(self.summary(tables)["resources_verified"])

    def test_unidentified_group_and_blank_required_link_are_not_sources(self):
        tables = sample()
        tables["examples"][0]["component"] = tables["observations"][0]["component"] = "unknown"
        self.assertFalse(self.summary(tables)["resources_verified"])
        tables = sample()
        tables["observations"][0]["episode"] = " "
        self.assertFalse(self.summary(tables)["resources_verified"])

    def test_group_crossing_between_reserves_is_reported(self):
        tables = sample()
        tables["observations"][1]["session"] = "session-2"
        self.assertFalse(self.summary(tables)["resources_verified"])
