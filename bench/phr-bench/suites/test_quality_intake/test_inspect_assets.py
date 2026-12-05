import hashlib
from pathlib import Path
import tempfile
import unittest

from inspect_assets import check_dataset


class AssetChecks(unittest.TestCase):
    def test_exact_bytes_match(self):
        sample = b"PAR1fixturePAR1"
        expected = {"bytes": len(sample), "sha256": hashlib.sha256(sample).hexdigest()}
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "test.parquet"
            p.write_bytes(sample)
            self.assertEqual(check_dataset(p, expected)["status"], "verified_bytes")
            p.write_bytes(b"PAR1differ!PAR1")
            with self.assertRaisesRegex(ValueError, "hash"):
                check_dataset(p, expected)

    def test_incomplete_footer_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "test.parquet"
            p.write_bytes(b"PAR1fixture....")
            with self.assertRaisesRegex(ValueError, "footer"):
                check_dataset(p, {"bytes": p.stat().st_size, "sha256": "0" * 64})


if __name__ == "__main__":
    unittest.main()
