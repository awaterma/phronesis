"""Exercise the public protocol without the collector or a verdict mapper."""

from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from mcp_client import Client
from test_contract import BINARY

PACK = Path(__file__).resolve().parent / "pack"


class Native(unittest.TestCase):
    def project(self):
        d = TemporaryDirectory()
        self.addCleanup(d.cleanup)
        client = Client(BINARY, d.name)
        if (PACK / "pack.json").is_file():
            client.install(PACK)
        return client

    def test_live_receipt_binding(self):
        with self.project() as mcp:
            for i, (name, values) in enumerate(
                [
                    ("dp_scope", ["weights_B", "holdout", "oracle", "scorer", "infer"]),
                    (
                        "dp_evaluation",
                        [
                            "independent-evaluator",
                            "weights_A",
                            "holdout",
                            "oracle",
                            "scorer",
                            "infer",
                            "950000",
                            "verified",
                        ],
                    ),
                    ("dp_policy", ["policy-v1", "900000", "trainer", "independent-evaluator", "exporter"]),
                ]
            ):
                mcp.call("assert_fact", id=f"example-{i}", predicate=name, args=values)
            firing = mcp.call("fire_rules")
            self.assertEqual(firing["guard_errors"], [])
            self.assertIn("evaluation_artifact_mismatch", str(firing))
            self.assertNotIn("evaluation_below_threshold", str(firing))
            self.assertIn("evaluation_artifact_mismatch", str(mcp.call("check_constraints")))

    def test_graph_tracks_materialized_imports(self):
        client = self.project()
        path = client.root / "snapshot.lineage"
        path.write_text("from evaluation_A import weights_A as scored\n")
        with client as mcp:
            mcp.call("rebuild_code_graph")
            graph = mcp.call("query_code_graph", relation="pack_import", args=["*", "weights_A", "scored"])
            self.assertEqual(len(graph["results"]), 1, graph)
            path.write_text("from evaluation_A import weights_B as scored\n")
            self.assertEqual(mcp.call("get_code_graph_status")["status"], "stale")
            mcp.call("rebuild_code_graph")
            graph = mcp.call("query_code_graph", relation="pack_import", args=["*", "weights_A", "scored"])
            self.assertFalse(graph["results"])
