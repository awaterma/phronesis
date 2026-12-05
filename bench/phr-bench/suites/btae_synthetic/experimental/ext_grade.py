"""Grade an experimental receipt. The only module that reads expected.json.

Verdicts follow the v5 grader: unsupported is never a pass, a harness error
never passes, and case identity sets must match exactly.
"""
import argparse
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path

HERE = Path(__file__).resolve().parent
LOCKED = {"cases.json", "expected.json", "pins.json", "keys/approval-trusted.pem", "keys/host-trusted.pem"}
RECEIPT_BINDINGS = (
    ("cases_sha256", "cases.json"), ("pins_sha256", "pins.json"), ("probes_sha256", "ext_probes.py"),
    ("rules_sha256", "ext_rules.py"), ("projection_sha256", "ext_projection.py"),
    ("crypto_sha256", "ext_crypto.py"),
)


def digest(path):
    return sha256(Path(path).read_bytes()).hexdigest()


def verify_lock():
    pins = dict(line.split()[::-1] for line in (HERE / "expected.lock").read_text().splitlines())
    if set(pins) != LOCKED:
        raise ValueError("expectation lock files differ from contract")
    if any(digest(HERE / name) != value for name, value in pins.items()):
        raise ValueError("expectations or inputs changed after locking")


def verify_receipt(observed):
    for key, name in RECEIPT_BINDINGS:
        if observed[key] != digest(HERE / name):
            raise ValueError(f"receipt not linked to {name}")


def _index(rows):
    indexed = {row["id"]: row for row in rows}
    if len(indexed) != len(rows):
        raise ValueError("duplicate case id")
    return indexed


def grade(cases, expected, observed):
    cases, expected, observed = (_index(rows) for rows in (cases, expected, observed))
    if not cases or cases.keys() != expected.keys() or cases.keys() != observed.keys():
        raise ValueError("case identity sets differ")
    counts, by_family, rows = Counter(), {}, []
    for ident, case in cases.items():
        want, seen = expected[ident]["expected"], observed[ident]["observed"]
        if want == "unsupported":
            verdict = "unsupported" if seen == "unsupported" else "fail"
        elif seen == "unsupported":
            verdict = "unexpected_unsupported"
        elif seen == "harness_error":
            verdict = "harness_error"
        else:
            verdict = "pass" if seen == want else "fail"
        counts[verdict] += 1
        by_family.setdefault(case["family"], Counter())[verdict] += 1
        rows.append({"id": ident, "family": case["family"], "mode": case["mode"],
                     "expected": want, "observed": seen, "verdict": verdict})
    return {"counts": dict(counts), "by_family": {k: dict(v) for k, v in by_family.items()}, "rows": rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("observed", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    verify_lock()
    cases, expected, observed = (json.loads(path.read_text(encoding="utf-8")) for path in
                                 (HERE / "cases.json", HERE / "expected.json", args.observed))
    if (cases["schema"], expected["schema"], observed["schema"]) != (
            "btae-experimental-cases/v1", "btae-experimental-expected/v1", "btae-experimental-observed/v1"):
        raise ValueError("unexpected corpus, expectation or receipt schema")
    verify_receipt(observed)
    report = grade(cases["cases"], expected["expected"], observed["rows"])
    report.update({"observed_sha256": digest(args.observed), "expected_sha256": digest(HERE / "expected.json"),
                   "binary_sha256": observed["binary_sha256"], "binary_provenance": observed["binary_provenance"]})
    data = json.dumps(report, indent=2, sort_keys=True) + "\n"
    if args.output:
        with args.output.open("x", encoding="utf-8") as stream:
            stream.write(data)
    else:
        print(data, end="")
    return int(any(v in report["counts"] for v in ("fail", "unexpected_unsupported", "harness_error")))


if __name__ == "__main__":
    raise SystemExit(main())
