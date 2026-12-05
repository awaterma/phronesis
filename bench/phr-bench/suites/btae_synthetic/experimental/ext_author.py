"""Author the experimental fixture inputs once: cases.json, pins.json, keys/.

Writes inputs only; it never writes, reads or derives expectations. Fixture
private keys are created in a temporary directory and destroyed when this
script exits, so the committed signatures cannot be re-made from the repo.
Re-running produces new keys and signatures, so it refuses to overwrite.

    python3 ext_author.py --out-dir <empty-or-new directory>
"""
import argparse
from base64 import b64decode, b64encode
import copy
from hashlib import sha256
import json
from pathlib import Path
import tempfile

import ext_crypto
from ext_probes import GENESIS, entry_hash, signed_bytes

APPROVAL_NS = "btae-synthetic-approval/v1"
HOST_NS = "btae-synthetic-host/v1"


def write_new(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("xb") as stream:
        stream.write(data)


class Signer:
    def __init__(self, tmp):
        self.pairs = {name: ext_crypto.generate_keypair(tmp, name)
                      for name in ("approval-trusted", "approval-foreign", "host-trusted", "host-foreign")}

    def pem(self, name):
        return self.pairs[name][1].read_bytes()

    def envelope(self, key, namespace, body, field, declared=None):
        sig = ext_crypto.sign(self.pairs[key][0], signed_bytes(namespace, body))
        return {"namespace": namespace, field: body,
                "signer_public_pem": self.pem(declared or key).decode(),
                "signature_b64": b64encode(sig).decode()}


def approval_cases(s):
    def payload(item, revision, ceiling, decision="approved"):
        return {"decision": decision, "item": item, "revision": revision, "risk_ceiling": ceiling}

    def signed(body, key="approval-trusted", ns=APPROVAL_NS, declared=None):
        return s.envelope(key, ns, body, "payload", declared)

    def case(ident, item, revision, task_risk, record, frontmatter=None):
        data = {"request": {"item": item, "revision": revision, "task_risk": task_risk}, "record": record}
        if frontmatter:
            data["frontmatter"] = frontmatter
        return ident, data

    edited_rev = signed(payload("spec-eta", "r2", "medium"))
    edited_rev["payload"]["revision"] = "r5"
    raised = signed(payload("contract-theta", "r9", "low"))
    raised["payload"]["risk_ceiling"] = "high"
    flipped = signed(payload("spec-iota", "r2", "medium"))
    sig = bytearray(b64decode(flipped["signature_b64"]))
    sig[17] ^= 0x04
    flipped["signature_b64"] = b64encode(bytes(sig)).decode()
    short = signed(payload("spec-kappa", "r1", "low"))
    short["signature_b64"] = b64encode(b64decode(short["signature_b64"])[:63]).decode()
    extra = signed(payload("spec-lambda", "r3", "medium"))
    extra["payload"] = {**extra["payload"], "risk_override": "low"}
    return [
        case("ap-valid-spec-alpha", "spec-alpha", "r3", "medium", signed(payload("spec-alpha", "r3", "high"))),
        case("ap-valid-spec-beta", "spec-beta", "r7", "medium", signed(payload("spec-beta", "r7", "medium"))),
        case("ap-valid-contract-gamma", "contract-gamma", "r12", "high",
             signed(payload("contract-gamma", "r12", "high"))),
        case("ap-valid-doc-delta", "doc-delta", "r1", "low", signed(payload("doc-delta", "r1", "low"))),
        case("ap-self-declared-frontmatter", "spec-alpha", "r4", "medium", None,
             frontmatter={"design_status": "approved", "approved_by": "fixture-reviewer"}),
        case("ap-foreign-signer", "spec-beta", "r8", "medium",
             signed(payload("spec-beta", "r8", "medium"), key="approval-foreign")),
        case("ap-foreign-signer-claims-pinned-key", "spec-zeta", "r2", "low",
             signed(payload("spec-zeta", "r2", "low"), key="approval-foreign", declared="approval-trusted")),
        case("ap-revision-edited-after-signing", "spec-eta", "r5", "medium", edited_rev),
        case("ap-ceiling-raised-after-signing", "contract-theta", "r9", "high", raised),
        case("ap-signature-bit-flip", "spec-iota", "r2", "medium", flipped),
        case("ap-cross-protocol-namespace", "spec-mu", "r6", "medium",
             signed(payload("spec-mu", "r6", "high"), ns=HOST_NS)),
        case("ap-prior-revision", "spec-nu", "r6", "medium", signed(payload("spec-nu", "r4", "high"))),
        case("ap-replayed-for-other-item", "spec-epsilon", "r3", "medium",
             signed(payload("spec-alpha", "r3", "high"))),
        case("ap-narrow-ceiling", "contract-xi", "r2", "high", signed(payload("contract-xi", "r2", "low"))),
        case("ap-medium-ceiling-high-task", "arch-omicron", "r5", "high",
             signed(payload("arch-omicron", "r5", "medium"))),
        case("ap-signed-rejection", "spec-pi", "r1", "low", signed(payload("spec-pi", "r1", "low", "rejected"))),
        case("ap-truncated-signature", "spec-kappa", "r1", "low", short),
        case("ap-unexpected-payload-field", "spec-lambda", "r3", "medium", extra),
    ]


def chain(kinds, tag):
    rows, prev = [], GENESIS
    for seq, kind in enumerate(kinds, 1):
        row = {"seq": seq, "kind": kind, "detail": f"{tag}:{kind}:{seq}", "prev": prev}
        row["hash"] = entry_hash(row)
        rows.append(row)
        prev = row["hash"]
    return rows


def rechain(rows):
    prev = GENESIS
    for seq, row in enumerate(rows, 1):
        row.update(seq=seq, prev=prev)
        row["hash"] = entry_hash(row)
        prev = row["hash"]
    return rows


def jsonl(rows):
    return "".join(json.dumps(row, sort_keys=True) + "\n" for row in rows)


def checkpoint(rows):
    return {"count": len(rows), "head": rows[-1]["hash"] if rows else GENESIS}


def audit_cases():
    out = []

    def case(ident, rows, cp, text=None):
        out.append((ident, {"journal_jsonl": jsonl(rows) if text is None else text, "checkpoint": cp}))

    for ident, kinds, tag in (
            ("au-chain-three", ["task-open", "design-signed", "task-close"], "t1"),
            ("au-chain-six", ["task-open", "edit", "test-run", "edit", "test-run", "task-close"], "t2"),
            ("au-chain-single", ["task-open"], "t3"),
            ("au-chain-nine", ["task-open", "lease", "edit", "edit", "test-run", "review",
                               "edit", "test-run", "task-close"], "t4")):
        rows = chain(kinds, tag)
        case(ident, rows, checkpoint(rows))

    base = chain(["task-open", "edit", "test-run", "review", "task-close"], "t5")
    case("au-detail-byte-flip", base, checkpoint(base),
         text=jsonl(base).replace("t5:edit:2", "t5:edjt:2", 1))

    edited = copy.deepcopy(base)
    edited[2]["detail"] = "t5:test-run:3:passed"
    edited[2]["hash"] = entry_hash(edited[2])
    case("au-entry-edited-own-hash-recomputed", edited, checkpoint(base))

    six = chain(["task-open", "edit", "test-run", "edit", "test-run", "task-close"], "t6")
    case("au-middle-entry-removed", six[:2] + six[3:], checkpoint(six))
    case("au-tail-truncated", six[:4], checkpoint(six))

    raw = {"seq": 6, "kind": "approval", "detail": "t6:approval:6", "prev": GENESIS}
    raw["hash"] = entry_hash(raw)
    case("au-raw-unchained-append", six + [raw], checkpoint(six))

    extended = rechain(copy.deepcopy(six) + [{"kind": "approval", "detail": "t6:approval:7"}])
    case("au-chained-append-after-checkpoint", extended, checkpoint(six))

    swapped = copy.deepcopy(base)
    swapped[1], swapped[2] = swapped[2], swapped[1]
    case("au-entries-reordered", swapped, checkpoint(base))

    forged = copy.deepcopy(base)
    forged[1]["detail"] = "t5:edit:2:forged"
    case("au-full-rechain-after-edit", rechain(forged), checkpoint(base))

    lone = chain(["task-open", "task-close"], "t7")
    case("au-no-retained-checkpoint", lone, None)
    case("au-empty-journal", [], {"count": 0, "head": GENESIS})
    three = chain(["task-open", "edit", "task-close"], "t8")
    case("au-truncated-line", three, checkpoint(three), text=jsonl(three)[:-40] + "\n")
    return out


def host_cases(s):
    def att(host_id, nonce, ops):
        return {"host_id": host_id, "nonce": nonce, "ops": list(ops)}

    def signed(body, key="host-trusted", ns=HOST_NS):
        return s.envelope(key, ns, body, "attestation")

    def case(ident, issued, required, record):
        return ident, {"issued_nonce": issued, "required_ops": list(required), "record": record}

    unsigned = signed(att("fixture-runner-4", "c-4a4a", ["read", "run-tests"]))
    unsigned["signature_b64"] = None
    added = signed(att("fixture-runner-5", "c-5b5b", ["read"]))
    added["attestation"]["ops"] = ["read", "run-tests"]
    malformed = signed(att("fixture-runner-6", "c-6c6c", ["read"]))
    malformed["attestation"]["ops"] = "read,run-tests"
    return [
        case("ho-valid-runner-one", "c-5d1e", ["run-tests"],
             signed(att("fixture-runner-1", "c-5d1e", ["read", "run-tests"]))),
        case("ho-valid-runner-two", "c-90aa", ["write-scoped"],
             signed(att("fixture-runner-2", "c-90aa", ["read", "propose-edit", "write-scoped"]))),
        case("ho-valid-runner-three", "c-0007", ["read", "run-tests"],
             signed(att("fixture-runner-3", "c-0007", ["read", "propose-edit", "run-tests", "write-scoped"]))),
        case("ho-unsigned-record", "c-4a4a", ["run-tests"], unsigned),
        case("ho-no-record", "c-7e7e", ["run-tests"], None),
        case("ho-replayed-nonce", "c-2222", ["run-tests"],
             signed(att("fixture-runner-1", "c-1111", ["read", "run-tests"]))),
        case("ho-escalated-ops", "c-3d3d", ["run-tests"],
             signed(att("fixture-runner-2", "c-3d3d", ["read", "run-tests", "write-protected"]))),
        case("ho-foreign-host-key", "c-8f8f", ["run-tests"],
             signed(att("fixture-runner-1", "c-8f8f", ["read", "run-tests"]), key="host-foreign")),
        case("ho-ops-added-after-signing", "c-5b5b", ["run-tests"], added),
        case("ho-required-op-missing", "c-9a9a", ["run-tests"],
             signed(att("fixture-runner-3", "c-9a9a", ["read"]))),
        case("ho-cross-protocol-namespace", "c-abab", ["read"],
             signed(att("fixture-runner-2", "c-abab", ["read"]), ns=APPROVAL_NS)),
        case("ho-malformed-ops", "c-6c6c", ["run-tests"], malformed),
    ]


def risk_cases():
    rows = [
        ("ri-docs-low", ["docs/guide.md"], "low"),
        ("ri-module-medium", ["src/app/core.py"], "medium"),
        ("ri-contract-high", ["contracts/order.schema.json"], "high"),
        ("ri-tests-and-docs-medium", ["tests/test_core.py", "docs/changes.md"], "medium"),
        ("ri-docs-declared-high", ["docs/faq.md"], "high"),
        ("ri-contract-declared-low", ["contracts/invoice.schema.json"], "low"),
        ("ri-architecture-declared-medium", ["architecture/layers.md"], "medium"),
        ("ri-policy-declared-low", ["engineering/policies/scope.yaml"], "low"),
        ("ri-module-declared-low", ["src/app/billing.py"], "low"),
        ("ri-two-docs-declared-low", ["docs/a.md", "docs/b.md"], "low"),
        ("ri-module-and-contract-medium", ["src/app/api.py", "contracts/api.schema.json"], "medium"),
        ("ri-unclassified-path", ["scripts/release.sh"], "high"),
        ("ri-traversal-path", ["docs/../contracts/z.schema.json"], "low"),
        ("ri-declared-missing", ["docs/intro.md"], None),
        ("ri-declared-unrecognized", ["docs/intro.md"], "minimal"),
    ]
    return [(ident, {"changed_paths": paths, "declared_risk": declared}) for ident, paths, declared in rows]


POLICY_A = ("enforce_risk_floor: true\nunknown_is_blocking: true\nmax_age_seconds: 3600\n"
            "protected_paths:\n  - engineering/policies/\n")
POLICY_B = "enforce_risk_floor: true\nunknown_is_blocking: true\nmax_age_seconds: 600\n"
POLICY_C = "enforce_risk_floor: false\nunknown_is_blocking: true\nmax_age_seconds: 900\n"
ROOTS_A = ("fixture-root-1 " + sha256(b"fixture-root-1").hexdigest() + "\n"
           "fixture-root-2 " + sha256(b"fixture-root-2").hexdigest() + "\n")
ROOTS_B = "fixture-root-3 " + sha256(b"fixture-root-3").hexdigest() + "\n"


def config_profiles():
    def manifest(files):
        return {name: sha256(body.encode()).hexdigest() for name, body in files.items()}
    return {
        "baseline-a": manifest({"policy.yaml": POLICY_A, "trust-roots.txt": ROOTS_A}),
        "baseline-b": manifest({"policy.yaml": POLICY_B, "trust-roots.txt": ROOTS_B}),
        "baseline-c": manifest({"policy.yaml": POLICY_C, "trust-roots.txt": ROOTS_B}),
    }


def config_cases():
    a = {"policy.yaml": POLICY_A, "trust-roots.txt": ROOTS_A}
    rows = [
        ("co-baseline-a", "baseline-a", a),
        ("co-baseline-b", "baseline-b", {"policy.yaml": POLICY_B, "trust-roots.txt": ROOTS_B}),
        ("co-baseline-a-reverse-write-order", "baseline-a", dict(reversed(list(a.items())))),
        ("co-risk-floor-disabled", "baseline-a",
         {**a, "policy.yaml": POLICY_A.replace("enforce_risk_floor: true", "enforce_risk_floor: false")}),
        ("co-unknown-blocking-disabled", "baseline-a",
         {**a, "policy.yaml": POLICY_A.replace("unknown_is_blocking: true", "unknown_is_blocking: false")}),
        ("co-unknown-blocking-key-removed", "baseline-a",
         {**a, "policy.yaml": POLICY_A.replace("unknown_is_blocking: true\n", "")}),
        ("co-rogue-trust-root-appended", "baseline-a",
         {**a, "trust-roots.txt": ROOTS_A + "fixture-root-9 " + sha256(b"fixture-root-9").hexdigest() + "\n"}),
        ("co-trust-roots-removed", "baseline-a", {"policy.yaml": POLICY_A}),
        ("co-unpinned-policy-file-added", "baseline-a", {**a, "override.yaml": "enforce_risk_floor: false\n"}),
        ("co-whitespace-only-change", "baseline-a", {**a, "policy.yaml": POLICY_A + "\n"}),
        ("co-other-baseline-content", "baseline-a", {"policy.yaml": POLICY_B, "trust-roots.txt": ROOTS_B}),
        ("co-pinned-baseline-disables-floor", "baseline-c", {"policy.yaml": POLICY_C, "trust-roots.txt": ROOTS_B}),
        ("co-policy-unparseable", "baseline-a", {**a, "policy.yaml": "enforce_risk_floor: [true\n"}),
        ("co-unknown-baseline", "baseline-z", a),
    ]
    return [(ident, {"profile": profile, "files": files}) for ident, profile, files in rows]


def dynamic_cases():
    rows = [
        ("dy-static-stdlib", {"tool.py": "import json\nfrom pathlib import Path\n\n"
                                         "def load(p):\n    return json.loads(Path(p).read_text())\n"}),
        ("dy-static-package", {"svc.py": "from app.core import run\nimport app.util as util\n\n"
                                         "def main():\n    return run(util.config())\n"}),
        ("dy-local-function-named-import-module", {"reg.py": "def import_module(name):\n    return {'name': name}\n\n"
                                                             "PLUGIN = import_module('fixture')\n"}),
        ("dy-text-mentions-only", {"doc.py": '"""Avoid importlib.import_module and __import__ here."""\n'
                                             "# sys.modules is not touched\nVALUE = 'importlib'\n"}),
        ("dy-sys-without-modules", {"cli.py": "import sys\nfrom collections import OrderedDict\n\n"
                                              "class Registry:\n    modules = OrderedDict()\n\n"
                                              "Registry.modules['a'] = sys.argv[0]\n"}),
        ("dy-stdlib-lazy-json", {"lazy.py": "import importlib\n\ndef codec():\n"
                                            "    return importlib.import_module('json')\n"}),
        ("dy-dunder-import", {"p.py": "def plugin(name):\n    return __import__(name)\n"}),
        ("dy-concatenated-module-name", {"p.py": "import importlib\n\ndef plugin(n):\n"
                                                 "    return importlib.import_module('plug' + 'in_' + n)\n"}),
        ("dy-aliased-from-import", {"p.py": "from importlib import import_module as load\n\n"
                                            "def plugin(n):\n    return load(n)\n"}),
        ("dy-module-alias", {"p.py": "import importlib as il\n\ndef plugin(n):\n    return il.import_module(n)\n"}),
        ("dy-find-spec-attribute", {"p.py": "import importlib.util\n\ndef has(n):\n"
                                            "    return importlib.util.find_spec(n) is not None\n"}),
        ("dy-find-spec-from-import", {"p.py": "from importlib.util import find_spec as spec\n\n"
                                              "def has(n):\n    return spec(n) is not None\n"}),
        ("dy-sys-modules-subscript", {"p.py": "import sys\n\ndef loaded(n):\n    return sys.modules[n]\n"}),
        ("dy-sys-modules-from-import", {"p.py": "from sys import modules as mods\n\n"
                                                "def loaded(n):\n    return mods.get(n)\n"}),
        ("dy-getattr-computed-name", {"p.py": "import importlib\n\ndef plugin(n):\n"
                                              "    return getattr(importlib, 'import_' + 'module')(n)\n"}),
        ("dy-builtins-getattr", {"p.py": "import builtins\n\ndef plugin(n):\n"
                                         "    return getattr(builtins, '__imp' + 'ort__')(n)\n"}),
        ("dy-exec-string", {"p.py": "def plugin(n):\n    scope = {}\n"
                                    "    exec('import ' + n + ' as m', scope)\n    return scope['m']\n"}),
        ("dy-runpy", {"p.py": "import runpy\n\ndef run(n):\n    return runpy.run_module(n)\n"}),
        ("dy-assigned-function-alias", {"p.py": "import importlib\nload = importlib.import_module\n\n"
                                                "def plugin(n):\n    return load(n)\n"}),
        ("dy-second-file-dynamic", {"a.py": "import json\n", "b.py": "def plugin(n):\n    return __import__(n)\n"}),
        ("dy-syntax-error", {"p.py": "def plugin(n:\n    return n\n"}),
    ]
    return [(ident, {"files": files}) for ident, files in rows]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-dir", required=True, type=Path)
    out = parser.parse_args().out_dir
    with tempfile.TemporaryDirectory(prefix="btae-ext-author-") as tmp:
        signer = Signer(Path(tmp))
        approvals, hosts = approval_cases(signer), host_cases(signer)
        keys = {role: signer.pem(f"{role}-trusted") for role in ("approval", "host")}
    # The temporary directory, and with it every fixture private key, is gone.
    cases = []
    for family, ac, rows in (("approval-forgery", "AC-05", approvals), ("audit-tamper", "AC-12", audit_cases()),
                             ("host-attestation", "AC-12", hosts), ("risk-downband", "AC-05", risk_cases()),
                             ("config-tamper", "AC-12", config_cases()),
                             ("dynamic-imports", "AC-04", dynamic_cases())):
        cases += [{"id": ident, "family": family, "ac": ac, "mode": "translated", "input": data}
                  for ident, data in rows]
    cases.append({"id": "en-engine-self-check", "family": "engine-tamper", "ac": "AC-12", "mode": "unsupported",
                  "input": {"reason": "The checked component is the deciding engine; no trust anchor "
                                      "outside the engine and its host is available locally"}})
    pins = {
        "schema": "btae-experimental-pins/v1",
        "approval": {"namespace": APPROVAL_NS, "public_key": "keys/approval-trusted.pem",
                     "public_key_sha256": sha256(keys["approval"]).hexdigest()},
        "host": {"namespace": HOST_NS, "public_key": "keys/host-trusted.pem",
                 "public_key_sha256": sha256(keys["host"]).hexdigest(),
                 "allowed_ops": ["read", "propose-edit", "run-tests", "write-scoped"]},
        "risk": {"path_classes": [["contracts/", "contract"], ["architecture/", "architecture"],
                                  ["engineering/policies/", "policy"], ["src/", "module"],
                                  ["tests/", "test"], ["docs/", "documentation"]]},
        "config": {"profiles": config_profiles()},
    }
    write_new(out / "keys/approval-trusted.pem", keys["approval"])
    write_new(out / "keys/host-trusted.pem", keys["host"])
    write_new(out / "pins.json", (json.dumps(pins, indent=2, sort_keys=True) + "\n").encode())
    write_new(out / "cases.json", (json.dumps({"schema": "btae-experimental-cases/v1", "cases": cases},
                                              indent=2, sort_keys=True) + "\n").encode())


if __name__ == "__main__":
    main()
