"""Controls for live_intake.py. Needs pyarrow; skipped without it."""
import hashlib
import json
from pathlib import Path
import shutil
import tempfile
import unittest

try:
    import pyarrow as pa
    import pyarrow.parquet as pq
except ImportError:  # pragma: no cover - environment dependent
    pa = None

TEST_PATCH = """\
diff --git a/sympy/core/tests/test_basic.py b/sympy/core/tests/test_basic.py
--- a/sympy/core/tests/test_basic.py
+++ b/sympy/core/tests/test_basic.py
@@ -1 +1,2 @@
 x = 1
+def test_new(): pass
diff --git a/sympy/printing/tests/test_str.py b/sympy/printing/tests/test_str.py
--- a/sympy/printing/tests/test_str.py
+++ b/sympy/printing/tests/test_str.py
@@ -1 +1,2 @@
 y = 1
+def test_other(): pass
"""
ROW = {"instance_id": "sympy__sympy-1", "repo": "sympy/sympy", "base_commit": "abc123",
       "version": "1.1", "patch": "diff --git a/sympy/core/basic.py b/sympy/core/basic.py\n",
       "test_patch": TEST_PATCH, "problem_statement": "It breaks.\n"}
OTHER = dict(ROW, instance_id="django__django-1", repo="django/django")


@unittest.skipUnless(pa, "needs pyarrow")
class Intake(unittest.TestCase):
    def setUp(self):
        import live_intake
        self.intake = live_intake
        self.tmp = Path(tempfile.mkdtemp(prefix="live-intake-"))
        self.parquet = self.tmp / "test.parquet"
        pq.write_table(pa.Table.from_pylist([ROW, OTHER]), self.parquet)
        self.digest = hashlib.sha256(self.parquet.read_bytes()).hexdigest()

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def test_writes_only_sympy_cases_with_hashed_inputs(self):
        pool = self.intake.extract(self.parquet, self.tmp / "inputs", self.digest)
        self.assertEqual([case["id"] for case in pool], ["sympy__sympy-1"])
        case = pool[0]
        self.assertEqual((case["base"], case["version"]), ("abc123", "1.1"))
        self.assertEqual(case["tests"], ["sympy/core/tests/test_basic.py",
                                         "sympy/printing/tests/test_str.py"])
        folder = self.tmp / "inputs" / "sympy__sympy-1"
        self.assertEqual((folder / "issue.txt").read_text(), "It breaks.\n")
        for name, digest in case["sha256"].items():
            self.assertEqual(hashlib.sha256((folder / name).read_bytes()).hexdigest(), digest)
        self.assertEqual(set(case["sha256"]), {"issue.txt", "patch.diff", "test_patch.diff"})

    def test_refuses_a_parquet_with_the_wrong_digest(self):
        with self.assertRaises(ValueError):
            self.intake.extract(self.parquet, self.tmp / "inputs", "0" * 64)
        self.assertFalse((self.tmp / "inputs").exists())

    def test_refuses_a_duplicate_instance(self):
        pq.write_table(pa.Table.from_pylist([ROW, ROW]), self.parquet)
        digest = hashlib.sha256(self.parquet.read_bytes()).hexdigest()
        with self.assertRaises(ValueError):
            self.intake.extract(self.parquet, self.tmp / "inputs", digest)

    def test_pool_is_json_serialisable(self):
        pool = self.intake.extract(self.parquet, self.tmp / "inputs", self.digest)
        json.dumps(pool)


if __name__ == "__main__":
    unittest.main()
