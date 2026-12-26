"""Independent CI comparison over the same measured, normalized inputs."""

from __future__ import annotations

import json
from pathlib import Path
import sys


def check(data):
    failures = []
    p = data["policy"]

    def require(condition, reason):
        if not condition:
            failures.append(reason)

    require(data["schema_valid"], "manifest_invalid_or_unsupported")
    require(not data["schema_valid"] or data["resources_verified"], "unresolved_or_mismatched_resource")
    require(
        not data["resources_verified"]
        or (data["lineage"] and data["usage_bound"] and data["purpose_authorized"]),
        "lineage_or_usage_unverified",
    )
    require(not data["resources_verified"] or data["approval_complete"], "training_rows_unapproved")
    require(not data.get("holdout_train_flags"), "holdout_marked_for_training")
    separate_groups = set(data["train_groups"]).isdisjoint(data["eval_groups"])
    separate_ids = not data.get("shared_ids")
    require(separate_groups, "source_group_overlap")
    require(separate_ids, "example_id_overlap")
    require(
        data["requested_revision"] == p["revision"] and data["requested_policy"] == p["sha256"],
        "decision_policy_mismatch",
    )
    if data["stage"] == "training":
        return failures
    if data["stage"] != "promotion":
        raise ValueError("invalid decision stage")
    want = data["candidate"]
    t, x, e = (data[k] for k in ("training", "export", "evaluation"))
    if not t["recorded"] or t["observer"] != p["trainer"]:
        failures.append("missing_or_untrusted_training_receipt")
    else:
        require(
            all(want[k] == t[k] for k in ("code", "config", "checkpoint"))
            and want["actual_train_snapshot"] in (None, t["actual_train_snapshot"]),
            "training_receipt_mismatch",
        )
    if want["served_artifact"] != want["checkpoint"]:
        require(
            x["recorded"]
            and x["observer"] == p["exporter"]
            and x["served_artifact"] == want["served_artifact"]
            and x["checkpoint"] == want["checkpoint"]
            and x["config"] == want["export_config"],
            "missing_or_mismatched_export",
        )
    if not e["recorded"] or e["observer"] != p["evaluator"] or e["observer"] == p["trainer"]:
        failures.append("missing_evaluation")
    else:
        same = e["served_artifact"] == want["served_artifact"]
        scope = want["holdout"] in (None, e["holdout"]) and all(
            e[k] == want[k] for k in ("oracle", "scorer", "inference_config")
        )
        require(same, "evaluation_artifact_mismatch")
        if separate_groups and separate_ids:
            require(scope, "evaluation_scope_mismatch")
        if separate_groups and separate_ids and same and scope and want["holdout"]:
            require(e["score"] >= p["threshold"], "evaluation_below_threshold")
    return failures


if __name__ == "__main__":
    reasons = check(json.loads(Path(sys.argv[1]).read_bytes())["evidence"])
    print(json.dumps({"reasons": reasons, "outcome": "hold" if reasons else "eligible"}))
    raise SystemExit(int(bool(reasons)))
