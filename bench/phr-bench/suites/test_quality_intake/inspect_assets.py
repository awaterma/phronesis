#!/usr/bin/env python3
"""Verify staged benchmark inputs without executing upstream code or models."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess

LOCK = Path(__file__).with_name("upstream.lock.json")


def check_dataset(file, expected):
    with file.open("rb") as data:
        size = file.stat().st_size
        if size != expected["bytes"] or size < 8:
            raise ValueError("dataset byte count mismatch")
        if data.read(4) != b"PAR1":
            raise ValueError("not a Parquet header")
        data.seek(-4, 2)
        if data.read(4) != b"PAR1":
            raise ValueError("not a Parquet footer")
        data.seek(0)
        observed = hashlib.file_digest(data, "sha256").hexdigest()
    if observed != expected["sha256"]:
        raise ValueError("dataset hash mismatch")
    return {"bytes": size, "sha256": observed, "status": "verified_bytes"}


def main():
    lock = json.loads(LOCK.read_text())
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", choices=lock)
    parser.add_argument("--harness", type=Path, required=True)
    parser.add_argument("--data", type=Path)
    args = parser.parse_args()
    spec = lock[args.suite]
    git = ["git", "-C", str(args.harness.resolve())]
    revision = subprocess.check_output(git + ["rev-parse", "HEAD"], text=True, timeout=5).strip()
    if revision != spec["harness"]["revision"]:
        parser.error("unexpected harness source revision")
    code_dirty = subprocess.check_output(git + ["status", "--porcelain"], text=True, timeout=5).strip()
    if code_dirty:
        parser.error("harness checkout has local changes")
    data = spec["prompt_dataset"]
    if args.data:
        if "sha256" not in data:
            parser.error("this dataset is registered only, with no approved local hash")
        materialized = check_dataset(args.data, data)
    else:
        materialized = {"status": "not_staged"}
    print(json.dumps({"suite": args.suite, "harness_revision": revision, "data": materialized,
                      "declared_split": data["split"], "rows_reported_upstream": data["upstream_reported_rows"],
                      "scored_run": False}, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
