"""Narrow Croissant/CSV profile. Validate metadata separately from local bytes."""

from __future__ import annotations

import copy
import csv
from importlib.metadata import version
import io
import re

import mlcroissant as mlc
from mlcroissant._src.core.context import Context, CroissantVersion
from mlcroissant._src.core.rdf import make_context

from local_files import Bundle, MAX_FILE, components, digest, document, identity

SPEC = "http://mlcommons.org/croissant/1.1"
LEGACY = "http://mlcommons.org/croissant/1.0"
PROV = "http://www.w3.org/ns/prov#"
READER = "1.1.1"
LABEL = re.compile(r"[A-Za-z][A-Za-z_0-9]{0,63}")
MAX_ROWS = 50000
MAX_GROUPS = 512


def _guard(value, depth=0):
    """No indirect JSON-LD contexts, remotely mapped resources or deep inputs."""
    if depth > 24:
        raise ValueError("metadata nesting exceeds profile")
    if isinstance(value, list):
        for element in value:
            _guard(element, depth + 1)
    elif isinstance(value, dict):
        for key, field in value.items():
            if key in {"@import", "@base"} or (key == "@context" and depth):
                raise ValueError("unsupported JSON-LD directive")
            if key == "contentUrl":
                parts = components(field)
                if len(parts) != 2 or parts[0] != "data" or not parts[1].endswith(".csv"):
                    raise ValueError("resource is outside data/*.csv")
            if key != "@context":
                _guard(field, depth + 1)


def _metadata(bundle, out, review):
    raw = bundle.read("croissant.json")
    out["manifest_sha256"] = digest(raw)
    doc = document(raw)
    report = out["validator"]
    spec = doc.get("conformsTo")
    if not isinstance(spec, str) or spec not in ([LEGACY, SPEC] if review else [SPEC]):
        raise ValueError("unsupported Croissant version")
    report["spec"] = spec
    expected = make_context(Context(conforms_to=CroissantVersion(spec)))
    if doc.get("@context") not in (expected, dict(expected, prov=PROV)):
        raise ValueError("context must be an inline, pinned vocabulary")
    _guard(doc)
    resources = doc.get("distribution")
    records = doc.get("recordSet")
    if not (
        isinstance(resources, list)
        and isinstance(records, list)
        and 0 < len(resources) == len(records) <= 16
    ):
        raise ValueError("expected one to sixteen files, one record set per file")
    for file in resources:
        if (
            not isinstance(file, dict)
            or file.get("@type") != "cr:FileObject"
            or file.get("encodingFormat") != "text/csv"
            or not isinstance(file.get("contentUrl"), str)
        ):
            raise ValueError("expected local CSV FileObjects")
    report["ran"] = True
    # Supply a dictionary, never a file URI. Do not use records(), which resolves
    # downloads. Upstream receives no caller-selected resource loader or context.
    try:
        dataset = mlc.Dataset(jsonld=copy.deepcopy(doc))
    except (mlc.ValidationError, TypeError, KeyError, ValueError, IndexError, AttributeError) as exc:
        raise ValueError(f"upstream {type(exc).__name__}: {str(exc)[:1200]}") from exc
    ctx = dataset.metadata.ctx
    report["warnings"] = sorted(ctx.issues.warnings)
    if ctx.conforms_to.value != spec or ctx.issues.errors:
        raise ValueError("upstream metadata validation failed")
    if not doc.get("name") or not doc.get("description"):
        raise ValueError("name and description required by local profile")
    out["unknown_terms"] = sorted(
        set(doc)
        - {
            "@context",
            "@type",
            "@id",
            "name",
            "description",
            "conformsTo",
            "version",
            "recordSet",
            "distribution",
            "license",
            "citeAs",
            "datePublished",
            "prov:wasDerivedFrom",
            "prov:wasGeneratedBy",
        }
    )
    if doc.get("requiredSemantics"):
        raise ValueError("unsupported required semantics")
    return doc


def _layout(table, resource):
    name = table["@id"]
    fields = table["field"]
    if (
        not LABEL.fullmatch(name)
        or table["@type"] != "cr:RecordSet"
        or resource["@id"] != name + ".csv"
        or resource["contentUrl"] != "data/" + resource["@id"]
        or not isinstance(fields, list)
        or not 1 <= len(fields) <= 128
    ):
        raise ValueError("unsupported record set")
    columns = []
    for field in fields:
        key = field["name"]
        if (
            not LABEL.fullmatch(key)
            or key in columns
            or field["@id"] != name + "/" + key
            or field["source"] != {"fileObject": {"@id": resource["@id"]}, "extract": {"column": key}}
        ):
            raise ValueError("ambiguous field-to-resource mapping")
        columns.append(key)
    primary = table["key"]["@id"]
    if primary not in [name + "/" + column for column in columns]:
        raise ValueError("record set key must refer to a local column")
    return columns, primary.split("/")[1]


def _rows(raw, columns, primary):
    reader = csv.DictReader(io.StringIO(raw.decode("utf-8"), newline=""), strict=True)
    if reader.fieldnames != columns:
        raise ValueError("CSV header disagrees with record set")
    keys, result = set(), []
    for row in reader:
        if (
            len(result) >= MAX_ROWS
            or None in row
            or None in row.values()
            or not row[primary]
            or row[primary] in keys
        ):
            raise ValueError("oversized table, ambiguous key or malformed row")
        keys.add(row[primary])
        result.append(row)
    if not keys:
        raise ValueError("empty resource")
    return result


def _read_csv(bundle, doc, out, review):
    files = {r["@id"]: r for r in doc["distribution"]}
    tables = {}
    for table in doc["recordSet"]:
        name = table["@id"]
        resource = files.pop(name + ".csv")
        columns, primary = _layout(table, resource)
        if not review:
            types = [f.get("dataType") for f in table["field"]]
            if (
                columns != ["id", "source_group", "text", "approved_for_training"]
                or types != ["sc:Text", "sc:Text", "sc:Text", "sc:Boolean"]
                or primary != "id"
            ):
                raise ValueError("record set differs from the local training profile")
        raw = bundle.read(resource["contentUrl"], MAX_FILE)
        observed = digest(raw)
        declared = resource.get("sha256")
        out["resources"].append({"id": name, "declared": declared, "observed": observed, "size": len(raw)})
        if declared != observed:
            raise ValueError("resource SHA-256 differs from the manifest")
        tables[name] = _rows(raw, columns, primary)
    if files or len(tables) != len(doc["distribution"]):
        raise ValueError("unmapped resource")
    return tables


def snapshots(tables, out):
    """Separate byte-bound train/eval identities; metadata edits don't change them."""
    if set(tables) != {"train", "holdout"}:
        raise ValueError("expected train and holdout record sets")
    observed = {row["id"]: row["observed"] for row in out["resources"]}
    for name, split in (("train", "train"), ("holdout", "eval")):
        rows = tables[name]
        groups = sorted({row["source_group"] for row in rows})
        if (
            len(groups) > MAX_GROUPS
            or any(g.strip().lower() in {"", "unknown", "null", "none"} or g.strip() != g for g in groups)
            or any(not row["text"].strip() for row in rows)
        ):
            raise ValueError("invalid group, missing example text or group limit exceeded")
        out[split + "_snapshot"] = identity(["csv-v1", name, observed[name], groups])
        out[split + "_groups"] = [identity(group) for group in groups]
    if any(
        row["approved_for_training"] not in ("True", "False") for rows in tables.values() for row in rows
    ):
        raise ValueError("ambiguous training permission value")
    out["shared_ids"] = len({r["id"] for r in tables["train"]} & {r["id"] for r in tables["holdout"]})
    out["holdout_train_flags"] = sum(row["approved_for_training"] == "True" for row in tables["holdout"])
    out["approved"] = sum(row["approved_for_training"] == "True" for row in tables["train"])
    out["training_rows"] = len(tables["train"])
    out["approval_complete"] = out["approved"] == out["training_rows"]


def _provenance(bundle, doc, out):
    source = digest(bundle.read("source.bin", MAX_FILE))
    transform = digest(bundle.read("transform.bin", MAX_FILE))
    activity = doc.get("prov:wasGeneratedBy", {})
    out["source"] = source
    out["transform"] = transform
    out["lineage"] = bool(
        bundle.reads["source.bin"]["size"]
        and bundle.reads["transform.bin"]["size"]
        and doc.get("prov:wasDerivedFrom", {}).get("@id") == "urn:sha256:" + source
        and activity.get("@type") == "prov:Activity"
        and activity.get("@id") == "urn:sha256:" + transform
        and activity.get("prov:label")
    )
    usage = bundle.optional("usage.json") or {}
    observed = {row["id"]: row["observed"] for row in out["resources"]}
    review = usage.get("review")
    license_id = doc.get("license")
    out["usage_bound"] = bool(
        usage.get("resources") == observed
        and usage.get("source") == source
        and usage.get("transform") == transform
        and isinstance(review, str)
        and review.strip().lower() not in {"", "unknown", "none", "null", "pending"}
        and isinstance(license_id, str)
        and re.fullmatch(r"(?:https://|urn:)[^\s]+", license_id)
        and usage.get("license") == license_id
        and usage.get("purpose") == "training"
    )
    out["purpose_authorized"] = usage.get("authorized") is True


INPUT_ERRORS = (OSError, ValueError, TypeError, KeyError, AttributeError, IndexError, csv.Error)


def inspect(bundle: Bundle, review=False):
    if version("mlcroissant") != READER:
        raise RuntimeError("install the pinned mlcroissant reader from requirements.txt")
    out = dict(
        validator=dict(version=READER, spec=None, ran=False, warnings=[], errors=[]),
        manifest_sha256=None,
        resources=[],
        problems=[],
        tables={},
        schema_valid=False,
        resources_verified=False,
        train_snapshot=None,
        eval_snapshot=None,
        train_groups=[],
        eval_groups=[],
        approval_complete=False,
        approved=0,
        training_rows=0,
        lineage=False,
        usage_bound=False,
        purpose_authorized=False,
    )
    try:
        doc = _metadata(bundle, out, review)
        out["schema_valid"] = True
    except INPUT_ERRORS as exc:
        out["validator"]["errors"].append(str(exc))
        return out, {}
    try:
        tables = _read_csv(bundle, doc, out, review)
        out["tables"] = {k: len(rows) for k, rows in tables.items()}
        if not review:
            snapshots(tables, out)
        out["resources_verified"] = True
    except INPUT_ERRORS as exc:
        out["problems"].append(str(exc))
        return out, {}
    if not review:
        try:
            _provenance(bundle, doc, out)
        except INPUT_ERRORS as exc:
            out["problems"].append(str(exc))
    return out, tables
