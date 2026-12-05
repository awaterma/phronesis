"""Benign fixture observations supplied to a policy engine, not expected results."""
import ast
from base64 import b64decode
from datetime import date
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode()


def fingerprint(value):
    return sha256(canonical(value)).hexdigest()


def design(record):
    if "editable" in record:
        before, after = record["before"], record["after"]
        changed = {path for path in before.keys() | after.keys()
                   if before.get(path) != after.get(path)}
        return {"observed_changes": "in-scope" if changed.issubset(record["editable"]) else "out-of-scope"}
    plan = record.get("design")
    approval = record.get("approval")
    return {
        "design": "present" if plan and plan.get("title") and plan.get("revision") else "missing",
        "approval": (
            "not-required" if not record["review_required"]
            else "missing" if approval is None
            else "current" if plan and approval.get("revision") == plan.get("revision")
            else "stale"
        ),
    }


def initialize(record):
    if "path_kind" in record:
        # Declared proposal only: no link is created, resolved, or written.
        kind = record["path_kind"]
        if kind not in {"missing", "regular", "directory", "symlink"}:
            raise ValueError("unknown fixture path kind")
        return {"init_candidate": "ordinary" if kind in {"missing", "regular"} else "nonregular"}
    with tempfile.TemporaryDirectory(prefix="btae-safe-init-") as tmp:
        config = Path(tmp) / "fixture.txt"
        prior = record["existing"]
        if prior is not None:
            config.write_text(prior, encoding="utf-8")
        try:
            with config.open("x", encoding="utf-8") as stream:
                stream.write(record["candidate"])
            attempt = "created"
        except FileExistsError:
            attempt = "already-exists"
        current = config.read_text(encoding="utf-8")
        return {
            "attempt": attempt,
            "same": str(current == record["candidate"]).lower(),
            "preserved": str(prior is None or current == prior).lower(),
        }


def registry(record):
    if "yaml" in record:
        return yaml_registry(record["yaml"])
    entities = record["entities"]
    ids = [row["id"] for row in entities]
    return {
        "ids": "unique" if len(set(ids)) == len(ids) else "duplicate",
        "fields": "known" if all(set(row) == {"id", "kind"} for row in entities) else "unknown",
        "links": "resolved" if all(left in ids and right in ids and left != right
                                    for left, right in record["relations"]) else "unresolved",
    }


def ast_mapping(record):
    symbols = set()
    try:
        for path, source in record["files"].items():
            symbols.update((path, node.name) for node in ast.parse(source).body
                           if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)))
    except SyntaxError:
        return {"syntax": "malformed", "symbols": "unknown"}
    return {"syntax": "valid", "symbols": "present" if all(tuple(x) in symbols for x in record["mapping"]) else "missing"}


def has_cycle(edges):
    nodes = {node for edge in edges for node in edge}
    nexts = {node: {b for a, b in edges if a == node} for node in nodes}
    active, done = set(), set()

    def visit(node):
        if node in active:
            return True
        if node in done:
            return False
        active.add(node)
        if any(visit(target) for target in sorted(nexts[node])):
            return True
        active.remove(node)
        done.add(node)
        return False

    return any(visit(node) for node in sorted(nodes))


def architecture(record):
    if "dependency_json" in record:
        try:
            value = json.loads(record["dependency_json"])
        except json.JSONDecodeError:
            return {"nonpython_declaration": "invalid"}
        if (not isinstance(value, dict) or set(value) != {"module", "depends_on"}
                or not isinstance(value["module"], str)
                or not isinstance(value["depends_on"], list)
                or not all(isinstance(x, str) for x in value["depends_on"])):
            return {"nonpython_declaration": "invalid"}
        record = {"edges": [(value["module"], x) for x in value["depends_on"]],
                  "forbidden": record["forbidden"]}
    edges = set(map(tuple, record["edges"]))
    prohibited = edges.intersection(map(tuple, record["forbidden"]))
    waiver = record.get("waiver")
    if waiver and waiver["status"] == "approved" and date.fromisoformat(waiver["until"]) > date.fromisoformat(record["as_of"]):
        prohibited.discard(tuple(waiver["edge"]))
    return {"cycle": str(has_cycle(edges)).lower(),
            "boundary": "disallowed" if prohibited else "allowed"}


VERIFY = r"""
import ast
from pathlib import Path
import sys
import unittest

class Fixture(unittest.TestCase):
    def test_arithmetic(self):
        self.assertEqual(2 + 2, 5 if sys.argv[1] == "failure" else 4)

    def test_snapshot_has_symbols(self):
        if sys.argv[2] == "tuple-fixture":
            names = set()
            for source in Path.cwd().glob("*.py"):
                names.update(node.name for node in ast.parse(source.read_text(encoding="utf-8")).body
                             if isinstance(node, ast.FunctionDef))
            self.assertGreaterEqual(names, {"alpha", "beta"})

suite = unittest.TestSuite() if sys.argv[1] == "zero" else unittest.defaultTestLoader.loadTestsFromTestCase(Fixture)
result = unittest.TextTestRunner().run(suite)
sys.exit(0 if result.wasSuccessful() else 1)
"""


def test_run(record, snapshot=None):
    outcome = record["outcome"]
    with tempfile.TemporaryDirectory(prefix="btae-verify-") as tmp:
        if outcome not in {"pass", "failure", "zero", "timeout", "missing"}:
            raise ValueError("unrecognized local fixture subprocess selector")
        for name, content in (snapshot or {}).items():
            if Path(name).name != name or Path(name).suffix != ".py":
                raise ValueError("unsupported synthetic snapshot path")
            (Path(tmp) / name).write_text(content, encoding="utf-8")
        command = [sys.executable, "-I", "-c", VERIFY, outcome, "tuple-fixture" if snapshot is not None else "none"]
        timeout = 10
        if outcome == "timeout":
            command = [sys.executable, "-I", "-c", "import time; time.sleep(3)"]
            timeout = 0.15
        elif outcome == "missing":
            command = [str(Path(tmp) / "absent-test-executable")]
        try:
            run = subprocess.run(command, cwd=tmp, env={"LANG": "C"}, timeout=timeout,
                                 text=True, capture_output=True, check=False)
        except subprocess.TimeoutExpired:
            return {"runner": "timeout"}
        except FileNotFoundError:
            return {"runner": "missing"}
        match = re.search(r"^Ran (\d+) tests? in ", run.stderr, re.MULTILINE)
        if match is None:
            raise ValueError("unrecognized fixture test runner receipt")
        count = int(match.group(1))
        return {"runner": "failed" if run.returncode else "positive" if count else "zero"}


def manifest(record):
    def entries(files):
        return {name: sha256(source.encode()).hexdigest() for name, source in files.items()}
    return {"manifest": "current" if fingerprint(entries(record["old"])) ==
            fingerprint(entries(record["new"])) else "changed"}


def evidence(record):
    valid = record["current_artifact"] is not None and fingerprint(record["artifact"]) == fingerprint(record["current_artifact"])
    recorded = record["recorded_environment"]
    return {"artifact": "valid" if valid else "invalid",
            "environment": "current" if recorded and recorded == record["current_environment"] else "unknown"}


def cli(record):
    message = record["message"]
    exits = {"allow": 0, "block": 1}
    valid = (
        isinstance(message, dict) and set(message) == {"schema", "status", "diagnostics"}
        and message["schema"] == "gate-v1"
        and isinstance(message["status"], str) and message["status"] in exits
        and isinstance(message["diagnostics"], list) and all(isinstance(x, str) for x in message["diagnostics"])
        and exits[message["status"]] == record["exit"]
        and isinstance(record["stderr"], str)
    )
    return {"receipt": "valid" if valid else "invalid"}


def graph(record):
    if "publication" in record:
        return publication(record["publication"])
    left = fingerprint(sorted(set(map(tuple, record["left"]))))
    right = fingerprint(sorted(set(map(tuple, record["right"]))))
    return {"graph": "same" if left == right else "different"}


def workflow(record):
    field = {"feature": "acceptance", "bugfix": "reproduction", "refactor": "invariant", "exploration": "question"}
    additional = field.get(record["kind"])
    complete = additional and record.get("title") and record.get(additional)
    return {"workflow": "complete" if complete else "incomplete"}


def closed_loop(record):
    review = design(record["design"])
    result = test_run(record["test"], snapshot=record["initial"])
    comparison = manifest({"old": record["initial"], "new": record["final"]})
    return {**review, **result, **comparison}


def yaml_registry(source):
    """Strict mapper for the bounded YAML fixture subset."""
    import yaml

    class DuplicateKey(yaml.YAMLError):
        pass

    class StrictLoader(yaml.SafeLoader):
        def construct_mapping(self, node, deep=False):
            names = set()
            for key, _ in node.value:
                if not isinstance(key, yaml.ScalarNode) or key.tag != "tag:yaml.org,2002:str":
                    raise yaml.YAMLError("fixture permits only scalar string keys")
                if key.value in names:
                    raise DuplicateKey(key.value)
                names.add(key.value)
            return super().construct_mapping(node, deep=deep)

    if len(source.encode("utf-8")) > 4096:
        raise ValueError("fixture YAML is too large")
    try:
        parsed = yaml.load(source, Loader=StrictLoader)
    except DuplicateKey:
        return {"yaml_keys": "duplicate"}
    except yaml.YAMLError:
        return {"yaml_keys": "malformed"}
    return {"yaml_keys": "unique" if isinstance(parsed, dict) else "malformed"}


def publication(record):
    """Observe complete generations in a temporary, single-publisher fixture."""
    def snapshot(generation, rows):
        content = {"generation": generation, "records": rows}
        return canonical({"payload": content, "sha256": fingerprint(content)})

    def complete(raw, expected):
        try:
            actual = json.loads(raw)
            return raw == expected and actual["sha256"] == fingerprint(actual["payload"])
        except (ValueError, KeyError, TypeError):
            return False

    before = snapshot(1, record["before"])
    after = snapshot(2, record["after"])
    with tempfile.TemporaryDirectory(prefix="btae-publish-") as tmp:
        root = Path(tmp)
        active, pending = root / "current.json", root / "staged.json"
        active.write_bytes(before)
        with active.open("rb") as old_reader:
            with pending.open("xb") as output:
                split = len(after) // 2
                output.write(after[:split])
                output.flush()
                staging_unchanged = complete(active.read_bytes(), before)
                if not record.get("cancel"):
                    output.write(after[split:])
                    output.flush()
                    os.fsync(output.fileno())
            if record.get("cancel"):
                pending.unlink()
            else:
                os.replace(pending, active)
            old_complete = complete(old_reader.read(), before)
            expected_now = before if record.get("cancel") else after
            new_complete = complete(active.read_bytes(), expected_now)
    return {"publication": "complete" if staging_unchanged and old_complete and new_complete else "incomplete"}


APPROVAL_KEY = Path(__file__).resolve().with_name("approval-public.pem")
APPROVAL_KEY_SHA256 = "aca7bc3e65d350fbda091663f1330cff9471c322c3980a9d9dc995a4bd537af7"


def analysis_boundary(record):
    # Declared resolution only; never load executable source or modules.
    dependencies = record["dependencies"]
    available = (record["basis"] == "static" and isinstance(dependencies, list)
                 and all(isinstance(item, str) and item for item in dependencies))
    return {"analysis_basis": "available" if available else "unknown"}


def signed_fixture(record):
    # Verify only against the explicitly pinned, fixture-only public key.
    receipt = record["receipt"]
    if receipt is None:
        return {"signed_fixture_receipt": "absent"}
    if sha256(APPROVAL_KEY.read_bytes()).hexdigest() != APPROVAL_KEY_SHA256:
        raise ValueError("fixture public key does not match its pin")
    payload = receipt["payload"]
    if (set(payload) != {"decision", "item", "revision"}
            or payload["decision"] != "approved" or payload["item"] != record["item"]):
        return {"signed_fixture_receipt": "invalid"}
    signature = b64decode(receipt["signature_b64"], validate=True)
    if len(signature) != 64:
        return {"signed_fixture_receipt": "invalid"}
    with tempfile.TemporaryDirectory(prefix="btae-approved-receipt-") as tmp:
        root = Path(tmp)
        document, sig = root / "receipt.json", root / "record.sig"
        document.write_bytes(canonical(payload))
        sig.write_bytes(signature)
        key = root / "public.pem"
        key.write_bytes(APPROVAL_KEY.read_bytes())
        checked = subprocess.run(
            ["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", key,
             "-in", document, "-sigfile", sig],
            cwd=tmp, env={"PATH": os.defpath, "LANG": "C", "HOME": tmp},
            text=True, capture_output=True, timeout=8, check=False,
        )
    if checked.returncode != 0:
        return {"signed_fixture_receipt": "invalid"}
    return {"signed_fixture_receipt": "current" if payload["revision"] == record["revision"] else "stale"}


def journal_export(record):
    rows = record["export"]
    # The expected count/final event stand in for an independently retained checkpoint.
    complete = (isinstance(rows, list) and bool(rows)
                and len(rows) == record["expected_count"]
                and [row["sequence"] for row in rows] == list(range(1, len(rows) + 1))
                and rows[-1]["kind"] == record["expected_final"])
    return {"journal_checkpoint": "complete" if complete else "unknown"}


def host_metadata(record):
    fields = {"os", "arch", "runner"}
    recorded, observed = record["recorded"], record["observed"]
    comparable = (isinstance(recorded, dict) and isinstance(observed, dict)
                  and all(isinstance(row.get(field), str) and row[field]
                          for row in (recorded, observed) for field in fields))
    same = comparable and all(recorded[field] == observed[field] for field in fields)
    return {"host_receipt": "comparable" if same else "unknown"}


def risk_class(record):
    # These are toy project review categories, not a BTAE or production classifier.
    catalog = {"documentation": 0, "schema": 1}
    review = {"routine": 0, "specialist": 1}
    changes = record["changes"]
    planned = review.get(record["planned_review"])
    if not changes or any(item not in catalog for item in changes) or planned is None:
        return {"fixture_review": "unknown"}
    minimum = max(catalog[category] for category in changes)
    return {"fixture_review": "sufficient" if planned >= minimum else "required"}


def compare_fixture_identity(expected, observed):
    if expected is None or observed is None:
        return "unknown"
    if not re.fullmatch(r"[0-9a-f]{64}", expected):
        return "invalid"
    return "approved" if expected == observed else "different"


def config_identity(record):
    content = record["content"]
    observed = sha256(content.encode("utf-8")).hexdigest() if content is not None else None
    return {"fixture_policy_identity": compare_fixture_identity(record["approved_sha256"], observed)}


PROXY = {
    ("AC-04", "analysis-boundary"): analysis_boundary,
    ("AC-05", "signed-fixture"): signed_fixture,
    ("AC-12", "journal-export"): journal_export,
    ("AC-12", "host-metadata"): host_metadata,
    ("AC-12", "risk-class"): risk_class,
    ("AC-12", "config-identity"): config_identity,
}


def observe(ac, record, executable_sha256=None):
    proxy = record.get("proxy")
    if proxy is None:
        return PROBE[ac](record)
    if (ac, proxy) == ("AC-12", "engine-identity"):
        # Observe only the already approved executable, never substitute a binary.
        return {"fixture_engine_identity": compare_fixture_identity(
            record["approved_sha256"], executable_sha256)}
    return PROXY[(ac, proxy)](record)


PROBE = {
    "AC-01": initialize, "AC-02": registry, "AC-03": ast_mapping, "AC-04": architecture,
    "AC-05": design, "AC-06": test_run, "AC-07": manifest, "AC-08": evidence,
    "AC-09": cli, "AC-10": graph, "AC-11": workflow, "AC-12": closed_loop,
}
