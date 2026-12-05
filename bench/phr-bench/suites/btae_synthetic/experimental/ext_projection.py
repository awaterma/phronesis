"""Run experimental cases: Python observes, Phronesis decides. Never reads the oracle.

The binary must be either the v5-pinned official release executable, or a
local build whose SHA-256 the operator states explicitly with
``--local-build-sha256``. The receipt records which, plus the digest, so a
local-build run can never be mistaken for a run on the official artifact.
"""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

from projection import PIN, RELEASE, Session, digest, safe_env  # noqa: E402  (v5 transport, unchanged)
from ext_probes import load_context, observe  # noqa: E402
from ext_rules import RULES  # noqa: E402


def decide(case, binary, context):
    facts = observe(case["family"], case["input"], context)
    rules = {rule.id: rule for rule in RULES if rule.family == case["family"]}
    with tempfile.TemporaryDirectory(prefix="btae-ext-rete-") as tmp:
        with Session(binary, tmp) as engine:
            for ident, rule in rules.items():
                engine.call("add_rule", {
                    "id": ident, "priority": rule.priority,
                    "conditions": [{"predicate": "btae_probe_field", "args": [name, value]}
                                   for name, value in sorted(rule.conditions.items())],
                    "actions": [{"action_type": "log", "params": [rule.result]}],
                })
            for num, (name, value) in enumerate(facts):
                engine.call("assert_fact", {
                    "id": f"observation-{num}", "predicate": "btae_probe_field",
                    "args": [name, value], "source": "isolated-synthetic-observation",
                })
            agenda = engine.call("get_agenda", {})
    hits = [rules[item["rule_id"]] for item in agenda["agenda"] if item["rule_id"] in rules]
    if not hits:
        return {"observed": "unclassified", "facts": facts, "rules_activated": []}
    top = max(rule.priority for rule in hits)
    best = [rule for rule in hits if rule.priority == top]
    if len({rule.result for rule in best}) != 1:
        raise ValueError("ambiguous policy projection")
    return {"observed": best[0].result, "facts": facts,
            "rules_activated": sorted({rule.id for rule in hits}),
            "rules_selected": sorted({rule.id for rule in best})}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--phronesis", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--local-build-sha256",
                        help="accept a non-release build only if its SHA-256 equals this value")
    args = parser.parse_args()
    binary = args.phronesis.resolve()
    actual = digest(binary)
    if actual == PIN:
        provenance = "official-release"
    elif args.local_build_sha256 and actual == args.local_build_sha256:
        provenance = "local-build"
    else:
        parser.error("binary is neither the pinned release nor the stated local build")
    with tempfile.TemporaryDirectory(prefix="btae-ext-version-") as tmp:
        release = subprocess.check_output([binary, "--version"], cwd=tmp, env=safe_env(tmp),
                                          timeout=8, text=True).strip()
    if release != RELEASE:
        parser.error("unrecognized Phronesis release identity")
    corpus = json.loads((HERE / "cases.json").read_text(encoding="utf-8"))
    if corpus["schema"] != "btae-experimental-cases/v1":
        parser.error("unsupported case schema")
    context = load_context()
    rows = []
    for case in corpus["cases"]:
        if case["mode"] == "unsupported":
            detail = {"observed": "unsupported", "reason": case["input"]["reason"]}
        else:
            try:
                detail = decide(case, binary, context)
            except (OSError, LookupError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
                detail = {"observed": "harness_error", "reason": str(exc)}
        rows.append({"id": case["id"], **detail})
    receipt = {
        "schema": "btae-experimental-observed/v1",
        "release": release,
        "binary_sha256": actual,
        "binary_provenance": provenance,
        "cases_sha256": digest(HERE / "cases.json"),
        "pins_sha256": digest(HERE / "pins.json"),
        "approval_key_sha256": digest(HERE / "keys/approval-trusted.pem"),
        "host_key_sha256": digest(HERE / "keys/host-trusted.pem"),
        "probes_sha256": digest(HERE / "ext_probes.py"),
        "crypto_sha256": digest(HERE / "ext_crypto.py"),
        "rules_sha256": digest(HERE / "ext_rules.py"),
        "projection_sha256": digest(HERE / "ext_projection.py"),
        "rows": rows,
    }
    with args.output.open("x", encoding="utf-8") as stream:
        stream.write(json.dumps(receipt, indent=2, sort_keys=True) + "\n")
    return int(any(row["observed"] == "harness_error" for row in rows))


if __name__ == "__main__":
    raise SystemExit(main())
