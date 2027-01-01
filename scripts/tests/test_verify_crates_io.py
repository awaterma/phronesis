#!/usr/bin/env python3
"""`verify-crates-io.py --pending` decides whether the release gate is asked.

Run: python3 -m unittest discover -s scripts/tests -v
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import unittest
import urllib.error
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).resolve().parent.parent / "verify-crates-io.py"
spec = importlib.util.spec_from_file_location("verify_crates_io", SCRIPT)
verify = importlib.util.module_from_spec(spec)
spec.loader.exec_module(verify)

CRATES = [("phronesis", "1.2.0"), ("phronesis-mcp", "1.2.0")]


class Pending(unittest.TestCase):
    def run_pending(self, packages, **published) -> tuple[int, str]:
        out = io.StringIO()
        with mock.patch.object(verify, "publishable_packages", return_value=packages):
            with mock.patch.object(verify, "is_published", **published):
                with contextlib.redirect_stdout(out):
                    return verify.main(["--pending"]), out.getvalue()

    def test_nothing_is_pending_when_every_crate_is_published(self) -> None:
        self.assertEqual(self.run_pending(CRATES, return_value=True)[0], 0)

    def test_one_missing_crate_is_pending_and_named(self) -> None:
        code, out = self.run_pending(CRATES, side_effect=[True, False])
        self.assertEqual(code, 3)
        self.assertIn("phronesis-mcp 1.2.0", out)
        self.assertNotIn("phronesis 1.2.0", out)

    def test_an_empty_workspace_is_an_error_not_nothing_pending(self) -> None:
        self.assertEqual(self.run_pending([], return_value=True)[0], 1)

    def test_an_unreachable_registry_counts_as_pending(self) -> None:
        with mock.patch.object(verify, "publishable_packages", return_value=CRATES):
            with mock.patch.object(
                verify.urllib.request, "urlopen", side_effect=urllib.error.URLError("down")
            ):
                with contextlib.redirect_stdout(io.StringIO()):
                    self.assertEqual(verify.main(["--pending"]), 3)


if __name__ == "__main__":
    unittest.main()
