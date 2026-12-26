"""Collect observations and convert them into facts. No policy decisions here."""

from __future__ import annotations

from decimal import Decimal
from pathlib import Path
import re

from local_files import Bundle, HEX, digest, document, identity
from manifest import INPUT_ERRORS, inspect

HERE = Path(__file__).resolve().parent
PACK = HERE / "pack"
TOKEN = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._-]{0,99}")
TRAINING = ("code", "actual_train_snapshot", "config", "checkpoint")
EVALUATION = ("served_artifact", "holdout", "oracle", "scorer", "inference_config")
EXPORT = ("checkpoint", "served_artifact", "config")


def _ppm(number):
    """Policy profile accepts scores with up to six decimal places."""
    if type(number) not in (float, int) or not 0 <= number <= 1:
        raise ValueError("score is not a probability")
    scaled = Decimal(str(number)) * 1_000_000
    if scaled != int(scaled):
        raise ValueError("unsupported score precision")
    return int(scaled)


def _token(value):
    return value if isinstance(value, str) and TOKEN.fullmatch(value) else "unknown"


def policy():
    profile = document((HERE / "profile.json").read_bytes())
    assets = {
        p.name: digest(p.read_bytes())
        for p in (HERE / "profile.json", PACK / "rules.json", PACK / "pack.json", PACK / "lineage.scm")
    }
    if (
        len({profile[key] for key in ("trainer", "evaluator", "exporter")}) != 3
        or any(
            _token(profile[key]) == "unknown" for key in ("trainer", "evaluator", "exporter", "revision")
        )
        or profile["mapping"] != "local-csv-v1"
        or profile["purpose"] != "training"
    ):
        raise ValueError("invalid local policy profile")
    _ppm(profile["threshold"])
    return dict(profile, assets=assets, sha256=identity(assets))


def _json(bundle, name, out):
    try:
        return bundle.optional(name + ".json") or {}
    except INPUT_ERRORS:
        out["problems"].append(f"invalid {name} document")
        return {}


def _receipt(bundle, name, keys, out):
    raw = _json(bundle, name, out)
    result = {
        key: raw.get(key) if isinstance(raw.get(key), str) and HEX.fullmatch(raw[key]) else None
        for key in keys
    }
    result.update(
        id=_token(raw.get("id")),
        observer=_token(raw.get("observer")),
        sha256=bundle.reads.get(name + ".json", {}).get("sha256"),
    )
    complete = all(result.values()) and result["id"] != "unknown"
    if name == "training":
        result["environment"] = _token(raw.get("environment"))
        complete = complete and result["environment"] != "unknown"
    if name == "evaluation":
        score = _json(bundle, "results", out).get("score")
        observed = bundle.reads.get("results.json", {}).get("sha256")
        result["observed_results"] = observed
        try:
            _ppm(score)
        except ValueError:
            score = None
        result["score"] = score
        complete = complete and score is not None and observed and observed == result["results"]
    result["recorded"] = bool(complete)
    return result


def _candidate(bundle, out):
    candidate = _json(bundle, "candidate", out)
    out["requested_revision"] = _token(candidate.get("policy_revision"))
    out["requested_policy"] = _token(candidate.get("policy_sha256", out["policy"]["sha256"]))
    inputs = {}
    for key, filename in (
        ("code", "code"),
        ("config", "config"),
        ("checkpoint", "checkpoint"),
        ("served_artifact", "served"),
        ("export_config", "export-config"),
        ("oracle", "oracle"),
        ("scorer", "scorer"),
        ("inference_config", "inference"),
    ):
        try:
            inputs[key] = bundle.model_hash(filename + ".bin")
        except INPUT_ERRORS:
            inputs[key] = None
            if key != "export_config":
                out["problems"].append(f"unresolved {key} bytes")
    inputs["actual_train_snapshot"] = out["train_snapshot"]
    inputs["holdout"] = out["eval_snapshot"]
    out.update(
        candidate=inputs,
        training=_receipt(bundle, "training", TRAINING, out),
        evaluation=_receipt(bundle, "evaluation", EVALUATION + ("results",), out),
        export=_receipt(bundle, "export", EXPORT, out),
    )


def collect(root, stage, review=None):
    if stage not in {"training", "promotion"} or (review is not None and stage != "training"):
        raise ValueError("expected training or promotion with a supported input profile")
    bundle = Bundle(root)
    out, tables = inspect(bundle, review=review is not None)
    profile = policy()
    out.update(
        policy=profile,
        stage=stage,
        requested_revision=profile["revision"],
        requested_policy=profile["sha256"],
    )
    if review is not None:
        from review import summarize

        summarize(bundle, tables, review, out)
    if stage == "promotion":
        _candidate(bundle, out)
    out["files"] = bundle.reads
    return out


def facts(data):
    """One isolated snapshot. Claim identities are not authenticated witnesses."""
    rows = []
    snapshot_id = identity(data)

    def add(name, *args):
        def atom(value):
            if value is None:
                return "missing"
            if isinstance(value, bool):
                return str(value).lower()
            return str(value)

        values = [atom(v) for v in args]
        key = identity([snapshot_id, name, values])
        rows.append(
            dict(id="ev-" + key, predicate="dp_" + name, args=values, source="local-shadow:" + snapshot_id)
        )

    profile = data["policy"]
    add(
        "policy",
        profile["revision"],
        _ppm(profile["threshold"]),
        profile["trainer"],
        profile["evaluator"],
        profile["exporter"],
    )
    add("request", data["requested_revision"], data["stage"], profile["sha256"], data["requested_policy"])
    add("manifest", data["schema_valid"], data["manifest_sha256"])
    add("resources", data["resources_verified"])
    add("usage", data["lineage"], data["usage_bound"], data["purpose_authorized"])
    add("approval", data["approval_complete"])
    add("reserved_for_training", bool(data.get("holdout_train_flags")))
    add(
        "intersection", data.get("shared_ids", 0), len(set(data["train_groups"]) & set(data["eval_groups"]))
    )
    for group in data["train_groups"]:
        add("train_group", group)
    for group in data["eval_groups"]:
        add("holdout_group", group)
    for row in data["resources"]:
        add("resource", row["id"], row["observed"], row["size"])
    if data["stage"] == "promotion":
        candidate = data["candidate"]
        add(
            "inputs",
            *(candidate[k] for k in TRAINING),
            candidate["served_artifact"],
            candidate["export_config"],
        )
        add("scope", *(candidate[k] for k in EVALUATION))
        for name, keys in (("training", TRAINING), ("evaluation", EVALUATION), ("export", EXPORT)):
            record = data[name]
            extra = [_ppm(record["score"] or 0)] if name == "evaluation" else []
            add(
                name,
                record["observer"],
                *(record[k] for k in keys),
                *extra,
                "verified" if record["recorded"] else "incomplete",
            )
            add("receipt", name, record["id"], record["sha256"])
    return rows


def dependencies(data):
    """Declarative imports in a pack-owned language. No generated code is executed."""
    edges = []

    def link(parent, child, role):
        if parent and child:
            if not (HEX.fullmatch(parent) and HEX.fullmatch(child) and TOKEN.fullmatch(role)):
                raise ValueError("invalid graph identity")
            edges.append((f"sha256_{parent}", f"sha256_{child}", role))

    snapshot = identity(data)
    link(snapshot, data["policy"]["sha256"], "policy")
    link(snapshot, data["manifest_sha256"], "manifest")
    for row in data["resources"]:
        link(data["manifest_sha256"], row["observed"], row["id"])
    for name in ("usage", "provenance"):
        link(snapshot, data["files"].get(name + ".json", {}).get("sha256"), name)
    for name in ("source", "transform", "train_snapshot", "eval_snapshot"):
        link(data["manifest_sha256"], data.get(name), name)
    if data["stage"] == "promotion":
        candidate = data["candidate"]
        for role in TRAINING + EVALUATION + ("export_config",):
            link(snapshot, candidate[role], "requires_" + role)
        for name, fields in (
            ("training", TRAINING),
            ("evaluation", EVALUATION + ("results",)),
            ("export", EXPORT),
        ):
            record = data[name]
            link(snapshot, record["sha256"], name)
            for key in fields:
                link(record["sha256"], record[key], key)
    return sorted(set(edges))
