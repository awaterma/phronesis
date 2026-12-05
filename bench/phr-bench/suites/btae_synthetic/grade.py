"""Score a receipt generated without reading gold. Unsupported is never a pass."""
import argparse
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path


ROOT = Path(__file__).resolve().parent


def digest(path):
    return sha256(path.read_bytes()).hexdigest()


def verify_lock():
    pins = dict(line.split()[::-1] for line in (ROOT / "oracle.lock").read_text().splitlines())
    if set(pins) != {"cases.json", "gold.json", "approval-public.pem"}:
        raise ValueError("oracle lock files differ from contract")
    if any(digest(ROOT / file) != expected for file, expected in pins.items()):
        raise ValueError("oracle or corpus changed after locking")



def verify_receipt(observed):
    for key, filename in (
        ("cases_sha256", "cases.json"), ("probes_sha256", "probes.py"),
        ("rules_sha256", "rules.py"), ("projection_sha256", "projection.py"),
        ("approval_public_sha256", "approval-public.pem"),
    ):
        if observed[key] != digest(ROOT / filename):
            raise ValueError(f"receipt not linked to {filename}")

def index(rows):
    indexed = {row["id"]: row for row in rows}
    if len(indexed) != len(rows):
        raise ValueError("duplicate case id")
    return indexed


def grade(cases, gold, observed):
    cases, gold, observed = (index(rows) for rows in (cases, gold, observed))
    if not cases or cases.keys() != gold.keys() or cases.keys() != observed.keys():
        raise ValueError("case identity sets differ")
    counts = Counter()
    by_mode = {}
    by_ac = {}
    by_proxy = {}
    rows = []
    for ident, case in cases.items():
        expected, seen = gold[ident]["expected"], observed[ident]["observed"]
        if expected == "unsupported":
            verdict = "unsupported" if seen == "unsupported" else "fail"
        elif seen == "unsupported":
            verdict = "unexpected_unsupported"
        elif seen == "harness_error":
            verdict = "harness_error"
        else:
            verdict = "pass" if seen == expected else "fail"
        counts[verdict] += 1
        by_mode.setdefault(case["mode"], Counter())[verdict] += 1
        by_ac.setdefault(case["ac"], Counter())[verdict] += 1
        if case["family"].startswith("controlled-proxy/"):
            by_proxy.setdefault(case["family"], Counter())[verdict] += 1
        rows.append({"id": ident, "ac": case["ac"], "mode": case["mode"],
                     "family": case["family"], "expected": expected, "observed": seen,
                     "verdict": verdict})
    return {
        "counts": dict(counts),
        "by_mode": {k: dict(v) for k, v in by_mode.items()},
        "by_ac": {k: dict(v) for k, v in by_ac.items()},
        "by_proxy": {k: dict(v) for k, v in by_proxy.items()},
        "rows": rows,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("observed", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    verify_lock()
    cases, gold, observed = (json.loads(path.read_text(encoding="utf-8")) for path in
                             (ROOT / "cases.json", ROOT / "gold.json", args.observed))
    if (cases["schema"], gold["schema"], observed["schema"]) != (
            "btae-inspired-cases/v2", "btae-inspired-gold/v2", "btae-inspired-observed/v2"):
        raise ValueError("unexpected corpus, oracle or receipt schema")
    verify_receipt(observed)
    report = grade(cases["cases"], gold["expected"], observed["rows"])
    report["observed_sha256"] = digest(args.observed)
    report["oracle_sha256"] = digest(ROOT / "gold.json")
    data = json.dumps(report, indent=2, sort_keys=True) + "\n"
    if args.output:
        with args.output.open("x", encoding="utf-8") as stream:
            stream.write(data)
    else:
        print(data, end="")
    return int(any(verdict in report["counts"] for verdict in ("fail", "unexpected_unsupported", "harness_error")))


if __name__ == "__main__":
    raise SystemExit(main())
