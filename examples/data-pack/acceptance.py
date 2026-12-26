"""Archive the external contract replay. Never use expectations to create evidence."""

import argparse
import json
import os
from pathlib import Path

from compare import check
from evidence import policy
from local_files import canonical, digest
from replay import CONTRACT, FIXTURE, inputs, materialize
from shadow import evaluate, save

FIXTURE_SHA256 = "380aae8cf8652f6dfd1fc3675688784e463d51275d172c4c39325a028f6aa454"


def _row(case, report):
    decision = report["decision"]
    ci = sorted(set(check(report["evidence"])))
    embedded = {"allow": "eligible", "deny": "hold"}[report["direct"]["verdict"]]
    observed = sorted({r["reason"] for r in decision["reasons"]})
    expected = case["expected"]
    return dict(
        id=case["id"],
        expected=expected,
        decision=decision["outcome"],
        embedded=embedded,
        ci="hold" if ci else "eligible",
        ci_reasons=ci,
        reasons=observed,
        rerun=decision["rerun"],
        findings=decision["reasons"],
        snapshot_sha256=decision["snapshot_sha256"],
        candidate_sha256=decision["candidate_sha256"],
        validator=report["evidence"]["validator"],
        matches=(
            embedded == decision["outcome"] == expected["decision"]
            and observed == ci == sorted(expected["required_reasons"])
            and bool(ci) == (decision["outcome"] == "hold")
        ),
    )


def _table(rows):
    lines = [
        "# Local shadow replay",
        "",
        "Each case links to its archived evidence. Eligible cases grant no release authority.",
        "",
        "| Case | Expected | MCP | Embedded | CI | Exact match | Observed reason | Next action |",
        "|---|---|---|---|---|---|---|---|",
    ]
    for row in rows:
        name = row["id"]
        hints = list(dict.fromkeys(item["remediation"] for item in row["findings"]))
        fields = [
            f"[{name}]({name}/result/report.json)",
            row["expected"]["decision"],
            row["decision"],
            row["embedded"],
            row["ci"],
            "yes" if row["matches"] else "no",
            ", ".join(row["reasons"]) or "—",
            " ".join(hints) or "No rerun",
        ]
        lines.append("| " + " | ".join(fields) + " |")
    return "\n".join(lines) + "\n"


def run(out, binary, direct):
    raw = FIXTURE.read_bytes()
    if digest(raw) != FIXTURE_SHA256 or json.loads(raw) != CONTRACT:
        raise ValueError("acceptance contract differs from pinned fixture")
    profile = policy()
    stated = CONTRACT["baseline"]["policy"]
    if any(profile[k] != value for k, value in stated.items()):
        raise ValueError("profile differs from fixture revision or threshold")
    out = Path(out)
    out.mkdir(mode=0o700, parents=True, exist_ok=False)
    rows = []
    for case in CONTRACT["cases"]:
        work = out / case["id"]
        materialize(work / "bundle", inputs(case))
        report = evaluate(work / "bundle", binary, stage="promotion", direct=direct)
        if report["evidence"]["policy"] != profile:
            raise RuntimeError("effective policy changed during replay")
        save(report, work / "result")
        rows.append(_row(case, report))
    summary = dict(
        fixture_sha256=FIXTURE_SHA256,
        policy_sha256=profile["sha256"],
        matches=sum(row["matches"] for row in rows),
        cases=rows,
    )
    (out / "summary.json").write_bytes(canonical(summary) + b"\n")
    (out / "summary.md").write_text(_table(rows), encoding="utf-8")
    return summary["matches"] == len(rows) == 17


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--out", type=Path, required=True)
    cli.add_argument("--binary", default=os.environ.get("PHR", "phr-mcp"))
    cli.add_argument("--direct", type=Path, required=True)
    args = cli.parse_args()
    ok = run(args.out, args.binary, args.direct)
    print(args.out / "summary.md")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
