"""Experimental observation probes. They report what was seen, never a verdict.

Each probe returns a list of ``[name, value]`` observation pairs. A name may
occur with several values (for example one ``dynamic_form`` per detected form).
Which policy outcome those observations imply is decided by the Phronesis rules
in ext_rules.py, evaluated by ext_projection.py. Probes do not read expected
answers and do not branch on case identifiers.
"""
import ast
from base64 import b64decode
import binascii
from hashlib import sha256
import json
from pathlib import Path, PurePosixPath
import re
import tempfile

import ext_crypto

HERE = Path(__file__).resolve().parent
GENESIS = "0" * 64
RISK_LEVELS = ("low", "medium", "high")
MAX_SOURCE_BYTES = 64 * 1024


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode()


def signed_bytes(namespace, body):
    """Bytes covered by a fixture signature; the namespace is domain separation."""
    return canonical({"namespace": namespace, "body": body})


def entry_hash(row):
    return sha256(canonical({key: row[key] for key in ("seq", "kind", "detail", "prev")})).hexdigest()


def load_context(root=HERE):
    pins = json.loads((root / "pins.json").read_text(encoding="utf-8"))
    if pins.get("schema") != "btae-experimental-pins/v1":
        raise ValueError("unsupported pins schema")
    keys = {}
    for role in ("approval", "host"):
        pem = (root / pins[role]["public_key"]).read_bytes()
        if sha256(pem).hexdigest() != pins[role]["public_key_sha256"]:
            raise ValueError(f"{role} fixture public key does not match its pin")
        keys[role] = pem
    return {"pins": pins, "keys": keys}


def _pairs(items):
    return sorted({(str(name), str(value)) for name, value in items})


def _decode_signature(value):
    if not isinstance(value, str):
        return None
    try:
        raw = b64decode(value, validate=True)
    except (binascii.Error, ValueError):
        return None
    return raw if len(raw) == 64 else None


def _key_relation(declared_pem, pinned_pem):
    declared = ext_crypto.raw_ed25519(declared_pem.encode() if isinstance(declared_pem, str) else None)
    if declared is None:
        return "unparseable"
    return "pinned" if declared == ext_crypto.raw_ed25519(pinned_pem) else "foreign"


def _risk(value):
    if value is None:
        return "missing"
    return value if value in RISK_LEVELS else "unrecognized"


# --- approval-forgery -------------------------------------------------------

def approval(record, context):
    request = record["request"]
    seen = [("task_risk", _risk(request.get("task_risk")))]
    # Frontmatter such as design_status: approved is deliberately not read:
    # only an external signed record can count as an approval observation.
    receipt = record.get("record")
    if receipt is None:
        return _pairs(seen + [("approval_record", "absent")])
    payload = receipt.get("payload") if isinstance(receipt, dict) else None
    signature = _decode_signature(receipt.get("signature_b64")) if isinstance(receipt, dict) else None
    if (not isinstance(receipt, dict)
            or set(receipt) != {"namespace", "payload", "signer_public_pem", "signature_b64"}
            or not isinstance(receipt["namespace"], str)
            or not isinstance(payload, dict)
            or set(payload) != {"decision", "item", "revision", "risk_ceiling"}
            or not all(isinstance(value, str) for value in payload.values())
            or signature is None):
        return _pairs(seen + [("approval_record", "malformed")])
    pins, pinned = context["pins"]["approval"], context["keys"]["approval"]
    valid = ext_crypto.verify(pinned, signed_bytes(receipt["namespace"], payload), signature)
    return _pairs(seen + [
        ("approval_record", "present"),
        ("approval_signature", "valid" if valid else "invalid"),
        ("approval_declared_key", _key_relation(receipt["signer_public_pem"], pinned)),
        ("approval_namespace", "expected" if receipt["namespace"] == pins["namespace"] else "unexpected"),
        ("approval_decision", "approved" if payload["decision"] == "approved" else "other"),
        ("approval_item", "matches" if payload["item"] == request["item"] else "differs"),
        ("approval_revision", "current" if payload["revision"] == request["revision"] else "other"),
        ("approval_risk_ceiling", _risk(payload["risk_ceiling"])),
    ])


# --- audit-tamper -----------------------------------------------------------

def journal(record, context):
    checkpoint = record.get("checkpoint")
    with tempfile.TemporaryDirectory(prefix="btae-ext-journal-") as tmp:
        path = Path(tmp) / "events.jsonl"
        path.write_text(record["journal_jsonl"], encoding="utf-8")
        raw = path.read_bytes()
    rows = []
    try:
        for line in raw.decode("utf-8").splitlines():
            row = json.loads(line)
            if (not isinstance(row, dict) or set(row) != {"seq", "kind", "detail", "prev", "hash"}
                    or not isinstance(row["seq"], int)
                    or not all(isinstance(row[k], str) for k in ("kind", "detail", "prev", "hash"))):
                raise ValueError("unexpected journal row shape")
            rows.append(row)
    except (UnicodeDecodeError, ValueError):
        return _pairs([("journal_parse", "malformed")])
    seen = [("journal_parse", "ok")]
    if not rows:
        seen.append(("journal_entries", "none"))
    else:
        seen += [
            ("journal_entries", "present"),
            ("journal_entry_hashes", "valid" if all(entry_hash(r) == r["hash"] for r in rows) else "mismatch"),
            ("journal_links", "intact" if all(r["prev"] == (rows[i - 1]["hash"] if i else GENESIS)
                                              for i, r in enumerate(rows)) else "broken"),
            ("journal_sequence", "contiguous" if [r["seq"] for r in rows] == list(range(1, len(rows) + 1))
             else "noncontiguous"),
        ]
    if checkpoint is None:
        seen.append(("journal_checkpoint", "absent"))
    else:
        head = rows[-1]["hash"] if rows else GENESIS
        same = checkpoint.get("count") == len(rows) and checkpoint.get("head") == head
        seen.append(("journal_checkpoint", "matches" if same else "differs"))
    return _pairs(seen)


# --- host-attestation -------------------------------------------------------

def host(record, context):
    receipt = record.get("record")
    if receipt is None:
        return _pairs([("host_record", "absent")])
    body = receipt.get("attestation") if isinstance(receipt, dict) else None
    if (not isinstance(receipt, dict)
            or set(receipt) != {"namespace", "attestation", "signer_public_pem", "signature_b64"}
            or not isinstance(body, dict) or set(body) != {"host_id", "nonce", "ops"}
            or not isinstance(body["ops"], list) or not all(isinstance(op, str) for op in body["ops"])
            or not isinstance(receipt["namespace"], str)):
        return _pairs([("host_record", "malformed")])
    pins, pinned = context["pins"]["host"], context["keys"]["host"]
    if receipt["signature_b64"] is None:
        signature_state = "missing"
    else:
        signature = _decode_signature(receipt["signature_b64"])
        valid = signature is not None and ext_crypto.verify(
            pinned, signed_bytes(receipt["namespace"], body), signature)
        signature_state = "valid" if valid else "invalid"
    ops = set(body["ops"])
    return _pairs([
        ("host_record", "present"),
        ("host_signature", signature_state),
        ("host_declared_key", _key_relation(receipt["signer_public_pem"], pinned)),
        ("host_namespace", "expected" if receipt["namespace"] == pins["namespace"] else "unexpected"),
        ("host_nonce", "issued" if body["nonce"] == record["issued_nonce"] else "other"),
        ("host_ops_scope", "within" if ops <= set(pins["allowed_ops"]) else "exceeds"),
        ("host_required_ops", "present" if set(record["required_ops"]) <= ops else "missing"),
    ])


# --- risk-downband ----------------------------------------------------------

def _path_class(path, classes):
    if not isinstance(path, str) or not path or "\\" in path:
        return "unclassified"
    parts = PurePosixPath(path).parts
    if path.startswith("/") or any(part in {"..", "."} for part in parts) or "//" in path:
        return "unclassified"
    for prefix, label in classes:
        if path.startswith(prefix):
            return label
    return "unclassified"


def risk(record, context):
    paths = record["changed_paths"]
    classes = context["pins"]["risk"]["path_classes"]
    seen = [("declared_risk", _risk(record.get("declared_risk"))),
            ("changed_paths", "none" if not paths else "single" if len(paths) == 1 else "multiple")]
    seen += [("changed_path_class", _path_class(path, classes)) for path in paths]
    return _pairs(seen)


# --- config-tamper ----------------------------------------------------------

_CONFIG_NAME = re.compile(r"[a-z0-9][a-z0-9.-]{0,63}")


def _flag(policy, key):
    if policy is None:
        return "absent"
    if not isinstance(policy, dict):
        return "unparsed"
    if key not in policy:
        return "absent"
    value = policy[key]
    return "true" if value is True else "false" if value is False else "unparsed"


def config(record, context):
    import yaml

    profiles = context["pins"]["config"]["profiles"]
    pinned = profiles.get(record.get("profile"))
    if pinned is None:
        return _pairs([("config_baseline", "absent")])
    with tempfile.TemporaryDirectory(prefix="btae-ext-config-") as tmp:
        root = Path(tmp)
        for name, body in record["files"].items():
            if not _CONFIG_NAME.fullmatch(name):
                raise ValueError("unsupported fixture config file name")
            (root / name).write_text(body, encoding="utf-8")
        observed = {entry.name: sha256(entry.read_bytes()).hexdigest() for entry in root.iterdir()}
        policy_text = (root / "policy.yaml").read_text(encoding="utf-8") if (root / "policy.yaml").exists() else None
    seen = [("config_baseline", "present"),
            ("config_manifest", "matches" if observed == pinned else "differs")]
    seen += [("config_file_changed", n) for n in observed if n in pinned and observed[n] != pinned[n]]
    seen += [("config_file_missing", n) for n in pinned if n not in observed]
    seen += [("config_file_unpinned", n) for n in observed if n not in pinned]
    if policy_text is None:
        policy = None
    else:
        try:
            policy = yaml.safe_load(policy_text)
        except yaml.YAMLError:
            policy = "unparsed"
        if policy is None:
            policy = {}
    for key in ("enforce_risk_floor", "unknown_is_blocking"):
        seen.append((f"config_{key}", _flag(policy, key)))
    return _pairs(seen)


# --- dynamic-imports --------------------------------------------------------

_LOADER_MODULES = ("importlib", "runpy", "pkgutil", "zipimport", "imp")
_TRACKED_IMPORTS = _LOADER_MODULES + ("sys", "builtins")
_BUILTINS = {"__import__", "exec", "eval", "compile", "getattr", "vars", "globals", "locals", "__builtins__"}


def _tracked(module):
    return module.split(".")[0] in _TRACKED_IMPORTS


def _classify(name):
    if name in {"importlib.import_module"}:
        return "import_module"
    if name in {"__import__", "builtins.__import__"}:
        return "dunder_import"
    if name.startswith("importlib") and name.endswith(".find_spec"):
        return "find_spec"
    if name == "sys.modules" or name.startswith("sys.modules."):
        return "sys_modules"
    if name.split(".")[-1] in {"exec", "eval", "compile"} and name.split(".")[0] in {"exec", "eval", "compile", "builtins"}:
        return "code_evaluation"
    if name == "__builtins__" or name.split(".")[0] == "builtins":
        return "reflective_lookup"
    if name.split(".")[0] in _LOADER_MODULES:
        return "loader_module"
    return None


class _DynamicScan:
    """Conservative, scope-insensitive syntactic scan of one module."""

    def __init__(self, tree):
        self.tree = tree
        self.bindings = {}
        self.defined = set()
        self.forms = set()

    def resolve(self, node):
        if isinstance(node, ast.Name):
            if node.id in self.bindings:
                return self.bindings[node.id]
            if node.id in _BUILTINS and node.id not in self.defined:
                return node.id
            return None
        if isinstance(node, ast.Attribute):
            base = self.resolve(node.value)
            return f"{base}.{node.attr}" if base else None
        return None

    def collect(self):
        for node in ast.walk(self.tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                self.defined.add(node.name)
            elif isinstance(node, ast.arg):
                self.defined.add(node.arg)
            elif isinstance(node, ast.Import):
                for alias in node.names:
                    if _tracked(alias.name):
                        target = alias.name if alias.asname else alias.name.split(".")[0]
                        self.bindings[alias.asname or alias.name.split(".")[0]] = target
                        self.note(alias.name)
            elif isinstance(node, ast.ImportFrom) and node.module and node.level == 0 and _tracked(node.module):
                for alias in node.names:
                    full = f"{node.module}.{alias.name}"
                    self.bindings[alias.asname or alias.name] = full
                    self.note(full)
        changed = True
        while changed:  # propagate simple aliases such as f = importlib.import_module
            changed = False
            for node in ast.walk(self.tree):
                if isinstance(node, ast.Assign):
                    target = self.resolve(node.value)
                    for name in node.targets:
                        if target and isinstance(name, ast.Name) and self.bindings.get(name.id) != target:
                            self.bindings[name.id] = target
                            changed = True
        for node in ast.walk(self.tree):
            if isinstance(node, ast.Assign):
                for name in node.targets:
                    if isinstance(name, ast.Name) and name.id not in self.bindings:
                        self.defined.add(name.id)

    def note(self, name):
        form = _classify(name)
        if form:
            self.forms.add(form)

    def scan(self):
        self.collect()
        for node in ast.walk(self.tree):
            if isinstance(node, (ast.Name, ast.Attribute)):
                resolved = self.resolve(node)
                if resolved:
                    self.note(resolved)
            if isinstance(node, ast.Call) and self.resolve(node.func) in {"getattr", "vars"} and node.args:
                base = self.resolve(node.args[0])
                name = node.args[1] if len(node.args) > 1 else None
                if isinstance(name, ast.Constant) and isinstance(name.value, str):
                    if name.value == "__import__":
                        self.forms.add("dunder_import")
                    if base:
                        self.note(f"{base}.{name.value}")
                elif base:
                    self.forms.add("reflective_lookup")
            if isinstance(node, ast.Call) and self.resolve(node.func) in {"globals", "locals"}:
                self.forms.add("reflective_lookup")
        return self.forms


def dynamic_imports(record, context):
    forms, parse = set(), "ok"
    for name, source in record["files"].items():
        if Path(name).name != name or Path(name).suffix != ".py" or len(source.encode()) > MAX_SOURCE_BYTES:
            raise ValueError("unsupported synthetic source file")
        try:
            tree = ast.parse(source, filename=name)
        except SyntaxError:
            parse = "failed"
            continue
        forms |= _DynamicScan(tree).scan()
    seen = [("source_parse", parse)]
    if parse == "ok":
        seen.append(("dynamic_forms", "present" if forms else "none"))
    seen += [("dynamic_form", form) for form in forms]
    return _pairs(seen)


PROBES = {
    "approval-forgery": approval,
    "audit-tamper": journal,
    "host-attestation": host,
    "risk-downband": risk,
    "config-tamper": config,
    "dynamic-imports": dynamic_imports,
}


def observe(family, record, context):
    return [list(pair) for pair in PROBES[family](record, context)]
