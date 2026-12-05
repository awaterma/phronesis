"""Extract only pinned public reference records from a verified local parquet."""
import argparse
import json
from pathlib import Path

import pyarrow.parquet as pq

from replay import sha

LOCK = Path(__file__).resolve().with_name("multi.lock.json")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("parquet", type=Path)
    parser.add_argument("inputs", type=Path)
    args = parser.parse_args()
    lock = json.loads(LOCK.read_text())
    if sha(args.parquet) != lock["parquet_sha256"]:
        raise ValueError("wrong parquet digest")
    cases = {x["id"]: x for x in lock["cases"]}
    columns = ("instance_id", "base_commit", "patch", "test_patch", "FAIL_TO_PASS")
    selected = {}
    for batch in pq.ParquetFile(args.parquet).iter_batches(columns=list(columns)):
        for row in batch.to_pylist():
            name = row["instance_id"]
            if name not in cases:
                continue
            case = cases[name]
            if name in selected or row["base_commit"] != case["base"]:
                raise ValueError(f"wrong identity: {name}")
            if json.loads(row["FAIL_TO_PASS"]) != [case["target"]]:
                raise ValueError(f"target differs: {name}")
            selected[name] = row
    if set(selected) != set(cases):
        raise ValueError("missing pinned record")
    for name, row in selected.items():
        output = args.inputs / name
        output.mkdir(parents=True, exist_ok=True)
        for key in ("patch", "test_patch"):
            target = output / f"{key}.diff"
            target.write_bytes(row[key].encode())
            if sha(target) != cases[name]["sha256"][target.name]:
                raise ValueError(f"hash mismatch: {name}/{target.name}")
        url = f"https://codeload.github.com/sympy/sympy/tar.gz/{cases[name]['base']}"
        print(f"{name}: save {url} as {output / 'base.tar.gz'}")


if __name__ == "__main__":
    main()
