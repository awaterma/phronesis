"""Exercise the embedded evaluator and compare it with the live MCP server."""

import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from replay import materialize
from shadow import evaluate
from test_contract import BINARY, CONTRACT, inputs


@unittest.skipUnless(os.environ.get("PHR_DIRECT"), "set PHR_DIRECT to the compiled Rust example")
class Embedded(unittest.TestCase):
    def test_policy_parity(self):
        with TemporaryDirectory() as tmp:
            for number, case in enumerate(CONTRACT["cases"]):
                with self.subTest(case=case["id"]):
                    root = Path(tmp) / str(number)
                    materialize(root, inputs(case))
                    report = evaluate(root, BINARY, stage="promotion", direct=os.environ["PHR_DIRECT"])
                    expected = "deny" if case["expected"]["decision"] == "hold" else "allow"
                    self.assertEqual(report["direct"]["verdict"], expected)
                    self.assertFalse(report["direct"]["diagnostics"])
                    self.assertTrue(report["direct"]["consequences"])
