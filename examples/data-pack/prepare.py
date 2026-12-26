"""Prepare a new local Croissant bundle and an unsigned usage request."""

import argparse
from pathlib import Path

from mlcroissant._src.core.context import Context, CroissantVersion
from mlcroissant._src.core.rdf import make_context

from local_files import Bundle, MAX_FILE, MAX_JSON, canonical, digest, document
from manifest import PROV, SPEC


def metadata(name, description, license_id, source, transform):
    context = make_context(Context(conforms_to=CroissantVersion.V_1_1), prov=PROV)
    return {
        "@context": context,
        "@type": "sc:Dataset",
        "conformsTo": SPEC,
        "name": {"en": name},
        "version": "1.0.0",
        "description": {"en": description},
        "license": license_id,
        "distribution": [],
        "recordSet": [],
        "prov:wasDerivedFrom": {"@id": "urn:sha256:" + digest(source)},
        "prov:wasGeneratedBy": {
            "@type": "prov:Activity",
            "@id": "urn:sha256:" + digest(transform),
            "prov:label": "local-transform-v1",
        },
    }


def add_resource(doc, role, raw):
    name = role + ".csv"
    doc["distribution"].append(
        {
            "@type": "cr:FileObject",
            "@id": name,
            "name": name,
            "description": role,
            "contentUrl": "data/" + name,
            "encodingFormat": "text/csv",
            "sha256": digest(raw),
        }
    )
    fields = []
    for key in ("id", "source_group", "text", "approved_for_training"):
        fields.append(
            {
                "@type": "cr:Field",
                "@id": role + "/" + key,
                "name": key,
                "description": key,
                "dataType": "sc:Boolean" if key.startswith("approved") else "sc:Text",
                "source": {"fileObject": {"@id": name}, "extract": {"column": key}},
            }
        )
    doc["recordSet"].append(
        {
            "@type": "cr:RecordSet",
            "@id": role,
            "name": role,
            "description": role,
            "key": {"@id": role + "/id"},
            "field": fields,
        }
    )


def _read(path, limit=MAX_FILE):
    path = Path(path)
    return Bundle(path.parent).read(path.name, limit)


def build(out, *, train, holdout, source, transform, name, description, license_id, authorization=None):
    """Copy exact bytes, never run a transform, assign groups or infer permission."""
    out = Path(out)
    origin, script = _read(source), _read(transform)
    data = {"train": _read(train), "holdout": _read(holdout)}
    if (
        not origin
        or not script
        or sum(map(len, data.values())) > 12 * 1024**2
        or not all(
            isinstance(s, str) and 0 < len(s.strip()) <= 1024 for s in (name, description, license_id)
        )
    ):
        raise ValueError("empty source, invalid metadata or input outside local profile")
    doc = metadata(name, description, license_id, origin, script)
    for role, raw in data.items():
        add_resource(doc, role, raw)
    request = {
        "purpose": "training",
        "authorized": None,
        "review": None,
        "resources": {key: digest(value) for key, value in data.items()},
        "license": license_id,
        "source": digest(origin),
        "transform": digest(script),
    }
    external = None
    if authorization is not None:
        external = _read(authorization, MAX_JSON)
        document(external)
    out.mkdir(mode=0o700, parents=True, exist_ok=False)
    (out / "data").mkdir(mode=0o700)
    for role, raw in data.items():
        (out / "data" / (role + ".csv")).write_bytes(raw)
    (out / "source.bin").write_bytes(origin)
    (out / "transform.bin").write_bytes(script)
    (out / "croissant.json").write_bytes(canonical(doc) + b"\n")
    (out / "usage-request.json").write_bytes(canonical(request) + b"\n")
    if external is not None:
        (out / "usage.json").write_bytes(external)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    for key in ("train", "holdout", "source", "transform", "out"):
        cli.add_argument("--" + key, required=True, type=Path)
    for key in ("name", "description", "license-id"):
        cli.add_argument("--" + key, required=True)
    cli.add_argument("--authorization", type=Path, help="Separately reviewed usage record")
    args = cli.parse_args()
    build(**vars(args))
    print("Bundle prepared. Run shadow.py training to check it before use.")


if __name__ == "__main__":
    main()
