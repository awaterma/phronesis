"""Build the live A/B's case pool and inputs from the pinned SWT-Bench Lite parquet.

Reads only a local copy whose SHA-256 matches multi.lock.json, keeps the SymPy
rows, and writes, outside this repository:

    INPUTS/<id>/issue.txt, patch.diff, test_patch.diff
    POOL.json: [{id, base, version, tests, sha256}, ...]

    python live_intake.py /path/to/test.parquet --inputs INPUTS > POOL.json

Then `chmod 700 INPUTS` and run `live_ab.py qualify --pool POOL.json`. No
dataset content enters the repository. Needs pyarrow.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re

LOCK = Path(__file__).resolve().with_name("multi.lock.json")
COLUMNS = ("instance_id", "repo", "base_commit", "version", "patch", "test_patch",
           "problem_statement")
DIFF_FILE = re.compile(r"^diff --git a/(\S+) b/\S+$", re.MULTILINE)


def sha_bytes(data):
    return hashlib.sha256(data).hexdigest()


def test_files(test_patch):
    return [path for path in DIFF_FILE.findall(test_patch)
            if path.endswith(".py") and "/tests/" in path]


def extract(parquet, inputs, expected_sha):
    import pyarrow.parquet as pq

    if sha_bytes(parquet.read_bytes()) != expected_sha:
        raise ValueError("parquet digest does not match the pinned dataset")
    table = pq.ParquetFile(parquet)
    missing = set(COLUMNS) - set(table.schema_arrow.names)
    if missing:
        raise ValueError(f"parquet lacks columns: {sorted(missing)}")
    rows = {}
    for batch in table.iter_batches(columns=list(COLUMNS)):
        for row in batch.to_pylist():
            if row["repo"] != "sympy/sympy":
                continue
            if row["instance_id"] in rows:
                raise ValueError(f"duplicate instance: {row['instance_id']}")
            rows[row["instance_id"]] = row
    pool = []
    for name, row in sorted(rows.items()):
        tests = test_files(row["test_patch"])
        if not tests:
            raise ValueError(f"{name}: test patch changes no test file")
        files = {"issue.txt": row["problem_statement"], "patch.diff": row["patch"],
                 "test_patch.diff": row["test_patch"]}
        folder = inputs / name
        folder.mkdir(parents=True, exist_ok=True)
        digests = {}
        for file_name, text in files.items():
            data = text.encode()
            (folder / file_name).write_bytes(data)
            digests[file_name] = sha_bytes(data)
        pool.append({"id": name, "base": row["base_commit"], "version": row["version"],
                     "tests": tests, "sha256": digests})
    return pool


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("parquet", type=Path)
    parser.add_argument("--inputs", type=Path, required=True)
    args = parser.parse_args()
    expected = json.loads(LOCK.read_text())["parquet_sha256"]
    print(json.dumps(extract(args.parquet, args.inputs.resolve(), expected), indent=2))


if __name__ == "__main__":
    main()
