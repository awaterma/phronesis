"""Review frozen CSV packs without treating proposed prose as training labels."""

from collections import Counter, defaultdict

from local_files import digest, identity
from manifest import INPUT_ERRORS, MAX_GROUPS


def _identified(value):
    return (
        isinstance(value, str)
        and value.strip() == value
        and value.lower() not in {"", "unknown", "null", "none"}
    )


def _partitions(tables, mapping):
    pool, reserves = mapping["pool"], mapping["reserves"]
    phases = {pool, *reserves}
    if not reserves or len(phases) != 1 + len(reserves) or not mapping["links"]:
        raise ValueError("ambiguous review mapping")
    key, group, partition = (mapping[k] for k in ("key", "group", "partition"))
    examples = tables[mapping["examples"]]
    sources = tables[mapping["witnesses"]]
    index = {row[key]: row for row in examples}
    if (
        not index
        or len(index) != len(examples)
        or any(
            row[partition] not in phases or not _identified(row[group]) or not _identified(row[key])
            for row in examples
        )
    ):
        raise ValueError("unrecognized partition or ambiguous example")
    if phases != {row[partition] for row in examples}:
        raise ValueError("empty pool or missing reserve")

    # Union source links as well as declared components. A new bridge between
    # a review group and a reserve must stay visible to the policy join.
    parent = {row[group]: row[group] for row in examples}

    def find(value):
        while parent[value] != value:
            parent[value] = parent[parent[value]]
            value = parent[value]
        return value

    seen = set()
    owner_by_link = {}
    optional = set(mapping.get("optional", []))
    for row in sources:
        expected = index[row[key]]
        seen.add(row[key])
        if row[group] != expected[group] or row[partition] != expected[partition]:
            raise ValueError("observation disagrees with example")
        for field in mapping["links"]:
            value = row[field]
            if not _identified(value):
                if field in optional and value in {"", "unknown"}:
                    continue
                raise ValueError("source link absent")
            peer = owner_by_link.setdefault((field, value), row[group])
            a, b = find(row[group]), find(peer)
            parent[max(a, b)] = min(a, b)
    if seen != index.keys():
        raise ValueError("examples missing observation support")

    groups = defaultdict(set)
    for row in examples:
        groups[row[partition]].add(identity(find(row[group])))
    held = set()
    for phase in reserves:
        if held.intersection(groups[phase]):
            raise ValueError("a connected component spans distinct reserves")
        held.update(groups[phase])
    if max(len(held), len(groups[pool])) > MAX_GROUPS:
        raise ValueError("too many source groups for local profile")
    counts = dict(Counter(row[partition] for row in examples))
    return dict(
        train_groups=sorted(groups[pool]),
        eval_groups=sorted(held),
        training_rows=counts[pool],
        partitions=counts,
        partition_groups={k: len(v) for k, v in groups.items()},
        approved=sum(
            row.get("approved_for_training") == "True" for row in examples if row[partition] == pool
        ),
        approved_by_table={
            name: sum(r.get("approved_for_training") == "True" for r in entries)
            for name, entries in tables.items()
        },
    )


def summarize(bundle, tables, mapping, out):
    """Existing reserves are diagnostic. Never create a split or issue permission."""
    out.update(approval_complete=False, review_only=True, mapping_sha256=identity(mapping))
    if not tables:
        return
    try:
        if "manifest_sha256" in mapping and mapping["manifest_sha256"] != out["manifest_sha256"]:
            raise ValueError("frozen manifest changed")
        if "provenance_sha256" in mapping:
            recorded = digest(bundle.read("provenance.json"))
            if mapping["provenance_sha256"] != recorded:
                raise ValueError("frozen provenance changed")
            out["source"] = recorded
        out.update(_partitions(tables, mapping))
        out["problems"].append("Review-only profile. No training approval or certified input-use receipt.")
    except INPUT_ERRORS as exc:
        out["resources_verified"] = False
        out["problems"].append(f"unverified review mapping: {exc}")
