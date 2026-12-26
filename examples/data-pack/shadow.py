"""Inspect a local Croissant training bundle using real Phronesis inference."""

from __future__ import annotations

import argparse
from collections import Counter
from datetime import datetime, timezone
import hashlib
import json
import os
import platform
import shutil
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from evidence import PACK, collect, dependencies, facts, policy
from local_files import canonical, digest, identity
from mcp_client import Client, isolated_env


# Display guidance only. Reasons and evidence IDs come from fired rules.
GUIDANCE = {
    "manifest_invalid_or_unsupported": ("data", "Fix the local Croissant manifest and validate again."),
    "unresolved_or_mismatched_resource": (
        "data",
        "Resolve the declared file against the original byte digest.",
    ),
    "lineage_or_usage_unverified": (
        "data",
        "Verify origin, transformation and permission for this purpose.",
    ),
    "training_rows_unapproved": (
        "review",
        "Obtain explicit review of the training rows. Keep reserves separate.",
    ),
    "holdout_marked_for_training": ("split", "Keep every held-out record outside the training set."),
    "example_id_overlap": ("split", "Keep each example ID in only one partition."),
    "source_group_overlap": ("split", "Repair the split by source group before training or evaluating."),
    "missing_or_untrusted_training_receipt": (
        "training",
        "Obtain an observed training receipt and environment.",
    ),
    "training_receipt_mismatch": (
        "training",
        "Bind training to the current code, input snapshot, configuration and output.",
    ),
    "missing_or_mismatched_export": (
        "export",
        "Bind the checkpoint and export configuration to the served bytes.",
    ),
    "missing_evaluation": (
        "evaluation",
        "Obtain independent evaluation and the corresponding raw results.",
    ),
    "evaluation_artifact_mismatch": (
        "evaluation",
        "Evaluate the actual served bytes. Retain matching training evidence.",
    ),
    "evaluation_scope_mismatch": (
        "evaluation",
        "Evaluate with the current holdout, oracle, scorer and inference settings.",
    ),
    "evaluation_below_threshold": (
        "candidate",
        "Review the candidate. The current measurement is below threshold.",
    ),
    "decision_policy_mismatch": ("policy", "Re-evaluate under the active policy revision."),
}


def _decision(evidence, firing):
    reasons = []
    seen = False
    for item in firing["consequences"]:
        payload, source = item["payload"], item["provenance"]
        message = payload["message"]
        if source["rule_id"] == "dataset.DEC-001.observed" and message == "snapshot_seen":
            seen = True
            continue
        if payload["action_type"] != "constraint_violation" or message not in GUIDANCE:
            raise RuntimeError(f"unrecognized policy consequence: {message}")
        operation, hint = GUIDANCE[message]
        reasons.append(
            dict(
                rule=source["rule_id"],
                evidence=source["bound_facts"],
                reason=message,
                remediation=hint,
                operation=operation,
            )
        )
    if firing["guard_errors"] or not seen:
        raise RuntimeError("unverified inference: guard error or missing snapshot witness")
    reasons.sort(key=lambda item: (item["rule"], item["evidence"]))
    return dict(
        mode="shadow",
        stage=evidence["stage"],
        outcome="hold" if reasons else "eligible",
        reasons=reasons,
        rerun=sorted({r["operation"] for r in reasons}),
        policy_sha256=evidence["policy"]["sha256"],
        policy_revision=evidence["policy"]["revision"],
        candidate_sha256=evidence.get("candidate", {}).get("served_artifact"),
        snapshot_sha256=identity(evidence),
        observed_at=datetime.now(timezone.utc).isoformat(),
    )


def _validate_facts(expected, observed):
    def key(row):
        return (row["id"], row["predicate"], tuple(row["args"]), row["source"])

    if sorted(map(key, expected)) != sorted(map(key, observed)):
        raise RuntimeError("MCP fact snapshot differs from submitted facts")


def _native(evidence, binary, root):
    rows = facts(evidence)
    required = {
        "dp_manifest",
        "dp_usage",
        "dp_resources",
        "dp_approval",
        "dp_policy",
        "dp_request",
        "dp_reserved_for_training",
        "dp_intersection",
    }
    if evidence["stage"] == "promotion":
        required.update({"dp_inputs", "dp_scope", "dp_training", "dp_evaluation", "dp_export"})
    counts = Counter(row["predicate"] for row in rows)
    if (
        any(counts[pred] != 1 for pred in required)
        or counts["dp_train_group"] != len(evidence["train_groups"])
        or counts["dp_holdout_group"] != len(evidence["eval_groups"])
    ):
        raise RuntimeError("incomplete or ambiguous input fact snapshot")
    edges = dependencies(evidence)
    imports = "".join(f"from {subject} import {target} as {role}\n" for subject, target, role in edges)
    (root / "snapshot.lineage").write_text(imports, encoding="utf-8")
    client = Client(binary, root)
    client.install(PACK)
    installed = root / ".phronesis/packs/dataset"
    for name in ("pack.json", "rules.json", "lineage.scm"):
        if digest((installed / name).read_bytes()) != evidence["policy"]["assets"][name]:
            raise RuntimeError("installed pack differs from requested policy")
    expected_rules = {r["id"] for r in json.loads((PACK / "rules.json").read_bytes())["rules"]}
    with client as server:
        inventory = server.call("list_language_packs")
        loaded = {r["id"] for r in server.call("list_rules")["rules"]}
        if loaded != expected_rules or not inventory["complete"]:
            raise RuntimeError("incomplete policy inventory")
        server.call("rebuild_code_graph")
        status = server.call("get_code_graph_status")
        links = server.call("query_code_graph", relation="pack_import", args=["*", "*", "*"], limit=0)
        expected = sorted(["lineage:dataset::" + a, b, role] for a, b, role in edges)
        if status["status"] != "fresh" or sorted(row["args"] for row in links["results"]) != expected:
            raise RuntimeError("lineage graph incomplete or stale")
        for fact in rows:
            server.call("assert_fact", **fact)
        observed = server.call("list_facts")["facts"]
        _validate_facts(rows, observed)
        firing = server.call("fire_rules")
        constraints = server.call("check_constraints")
        stored = server.call("get_consequences")
        if stored["consequences"] != firing["consequences"]:
            raise RuntimeError("stored consequences differ from rule firing")
        decision = _decision(evidence, firing)
        if (constraints == "No constraint violations") != (decision["outcome"] == "eligible"):
            raise RuntimeError("constraint query disagrees with firing")
    return dict(
        evidence=evidence,
        decision=decision,
        lineage=imports,
        mcp=dict(
            status=status,
            dependencies=links,
            facts=observed,
            firing=firing,
            constraints=constraints,
            pack=next(p for p in inventory["packs"] if p["id"] == "dataset"),
            server=server.transcript[0]["reply"]["result"]["serverInfo"],
            rules=sorted(loaded),
        ),
    )


def _direct(report, path):
    data = dict(rules=(PACK / "rules.json").read_text(), facts=report["mcp"]["facts"])
    binary = Path(path).resolve()
    with TemporaryDirectory(prefix="local-evidence-direct-") as temp:
        raw = subprocess.run(
            [str(binary)],
            cwd=temp,
            env=isolated_env(temp),
            input=canonical(data),
            capture_output=True,
            timeout=30,
            check=True,
        )
    decision = json.loads(raw.stdout)
    expected = "deny" if report["decision"]["outcome"] == "hold" else "allow"
    native = sorted(r["rule"] for r in report["decision"]["reasons"])
    direct = sorted(r["rule_id"] for r in decision["reasons"] if r["action_type"] == "constraint_violation")
    if decision["diagnostics"] or decision["verdict"] != expected or direct != native:
        raise RuntimeError("direct governance evaluation disagrees with MCP")
    report["direct"] = decision


def _observer(binary, direct):
    """Identify the code that handled this snapshot without recording private paths."""

    def file_hash(path):
        with Path(path).open("rb") as file:
            return hashlib.file_digest(file, "sha256").hexdigest()

    adapter = ("evidence.py", "local_files.py", "manifest.py", "review.py", "shadow.py", "mcp_client.py")
    return dict(
        mode="local-unsigned",
        python=platform.python_version(),
        mcp_sha256=file_hash(binary),
        direct_sha256=file_hash(direct) if direct else None,
        adapter={name: file_hash(Path(__file__).with_name(name)) for name in adapter},
    )


def evaluate(root, binary, *, stage, review=None, direct=None):
    binary = shutil.which(str(binary))
    if not binary:
        raise FileNotFoundError("supply a local phr-mcp binary")
    binary = Path(binary).resolve()
    observer = _observer(binary, direct)
    evidence = collect(root, stage, review)
    with TemporaryDirectory(prefix="local-evidence-") as temp:
        report = _native(evidence, binary, Path(temp))
    if direct:
        _direct(report, direct)
    if _observer(binary, direct) != observer:
        raise RuntimeError("observer changed while evaluating")
    report["observer"] = observer
    report["decision"]["observer_sha256"] = identity(observer)
    if policy() != evidence["policy"]:
        raise RuntimeError("policy changed while evaluating")
    if collect(root, stage, review) != evidence:
        raise RuntimeError("input evidence changed during evaluation")
    if stage == "training" and report["decision"]["outcome"] == "eligible":
        report["training_input"] = dict(
            path="data/train.csv",
            rows=evidence["training_rows"],
            snapshot_sha256=evidence["train_snapshot"],
            **evidence["files"]["data/train.csv"],
        )
    return report


def save(report, out):
    """Never replace a receipt from an earlier run."""
    out = Path(out)
    out.mkdir(parents=True, mode=0o700, exist_ok=False)
    (out / "report.json").write_bytes(canonical(report) + b"\n")
    (out / "snapshot.lineage").write_text(report["lineage"], encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", choices=["training", "promotion"])
    parser.add_argument("bundle", type=Path)
    parser.add_argument("--binary", default=os.environ.get("PHR", "phr-mcp"))
    parser.add_argument("--direct", type=Path, help="Optional independent Rust entry point")
    parser.add_argument("--review", type=Path, help="Read-only CSV review mapping")
    parser.add_argument("--out", type=Path, required=True, help="New private receipt directory")
    args = parser.parse_args()
    if args.out.resolve().is_relative_to(args.bundle.resolve()):
        parser.error("save receipts outside the frozen input bundle")
    mapping = json.loads(args.review.read_text()) if args.review else None
    report = evaluate(args.bundle, args.binary, stage=args.stage, review=mapping, direct=args.direct)
    save(report, args.out)
    print(json.dumps(report["decision"], indent=2))
    return 0 if report["decision"]["outcome"] == "eligible" else 2


if __name__ == "__main__":
    raise SystemExit(main())
