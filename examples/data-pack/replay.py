"""Synthetic receipt producer. Materialize bytes from *inputs* only."""

from __future__ import annotations

import csv
import io
import json
from pathlib import Path

from local_files import canonical, digest, identity
from prepare import add_resource, metadata


HERE = Path(__file__).resolve().parent
FIXTURE = HERE / "fixtures/acceptance-cases.json"
CONTRACT = json.loads(FIXTURE.read_bytes())


def inputs(case):
    """Apply only the input mutations, keeping the oracle outside the system."""
    snapshot = json.loads(json.dumps(CONTRACT["baseline"]))
    # Group membership on previous observations belongs to that observation.
    snapshot["training"]["groups"] = list(snapshot["dataset"]["train_groups"])
    snapshot["evaluation"]["groups"] = list(snapshot["dataset"]["eval_groups"])
    for mutation in case["mutations"]:
        *parents, key = mutation["path"].removeprefix("/").split("/")
        parent = snapshot
        for part in parents:
            parent = parent[part]
        if key not in parent:
            raise KeyError(key)
        if mutation["op"] == "replace":
            parent[key] = mutation["value"]
        elif mutation["op"] == "remove":
            del parent[key]
        else:
            raise ValueError(mutation)
    return snapshot


def _symbol(value):
    return ("synthetic:" + value + "\n").encode()


def _file_identity(value):
    return digest(_symbol(value))


def _csv(role, symbol, groups):
    result = io.StringIO()
    writer = csv.writer(result, lineterminator="\n")
    writer.writerow(["id", "source_group", "text", "approved_for_training"])
    for i, group in enumerate(groups):
        writer.writerow([f"{role}-{i}", group, f"{symbol} example {i}", role == "train"])
    return result.getvalue().encode()


def _receipt_snapshot(role, symbol, groups):
    # Independent producer contract. A receipt covers input bytes and group scope.
    return identity(["csv-v1", role, digest(_csv(role, symbol, groups)), sorted(set(groups))])


def _manifest(data):
    doc = metadata(
        "Local synthetic split",
        data["manifest_description"],
        "https://creativecommons.org/publicdomain/zero/1.0/",
        _symbol("source"),
        _symbol("transform-v1"),
    )
    if not data["schema_valid"]:
        doc["conformsTo"] = "urn:unsupported:2"
    if not data["lineage_verified"]:
        del doc["prov:wasDerivedFrom"], doc["prov:wasGeneratedBy"]
    return doc


def materialize(root: Path, inputs: dict):
    """Create a new local fixture. A real run supplies its own observed files."""
    root.mkdir(mode=0o700, parents=True, exist_ok=False)
    (root / "data").mkdir()

    def save(name, value):
        (root / name).write_bytes(canonical(value) + b"\n")

    data = inputs["dataset"]
    doc = _manifest(data)
    hashes = {}
    for role, split in (("train", "train"), ("holdout", "eval")):
        raw = _csv(role, data[split + "_snapshot"], data[split + "_groups"])
        add_resource(doc, role, raw)
        hashes[role] = digest(raw)
        if role == "train" and not data["resources_verified"]:
            raw += b"\n"
        (root / "data" / (role + ".csv")).write_bytes(raw)
    save("croissant.json", doc)
    (root / "source.bin").write_bytes(_symbol("source"))
    (root / "transform.bin").write_bytes(_symbol("transform-v1"))
    save(
        "usage.json",
        {
            "purpose": "training",
            "authorized": data["purpose_authorized"],
            "resources": hashes,
            "license": doc["license"],
            "source": _file_identity("source"),
            "transform": _file_identity("transform-v1"),
            "review": "synthetic-only",
        },
    )
    candidate = inputs["candidate"]
    names = {
        "code": "code",
        "training_config": "config",
        "checkpoint": "checkpoint",
        "served_artifact": "served",
        "oracle": "oracle",
        "scorer": "scorer",
        "inference_config": "inference",
    }
    for key, basename in names.items():
        (root / (basename + ".bin")).write_bytes(_symbol(candidate[key]))
    (root / "export-config.bin").write_bytes(_symbol("export-v1"))
    save("candidate.json", {"policy_revision": inputs["policy"]["revision"]})
    if t := inputs.get("training"):
        save(
            "training.json",
            {
                "id": t["id"],
                "observer": "trainer" if t["trusted"] else "unknown",
                "code": _file_identity(t["code"]),
                "config": _file_identity(t["config"]),
                "checkpoint": _file_identity(t["checkpoint"]),
                "environment": "synthetic-cpu-v1",
                "actual_train_snapshot": _receipt_snapshot(
                    "train", t["actual_train_snapshot"], t["groups"]
                ),
            },
        )
    if e := inputs.get("evaluation"):
        save("results.json", {"score": e["score"]})
        save(
            "evaluation.json",
            {
                "id": e["id"],
                "observer": "independent-evaluator" if e["trusted"] else "unknown",
                "served_artifact": _file_identity(e["served_artifact"]),
                "holdout": _receipt_snapshot("holdout", e["holdout"], e["groups"]),
                "oracle": _file_identity(e["oracle"]),
                "scorer": _file_identity(e["scorer"]),
                "inference_config": _file_identity(e["inference_config"]),
                "results": digest((root / "results.json").read_bytes()),
            },
        )
