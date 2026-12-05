"""Controls for the experimental extension. Written before ext_probes/ext_rules.

These tests exercise the Python observation layer and the grader. They do not
decide outcomes: the policy decision for each case is made by Phronesis in
ext_projection.py. Tests named ``test_limitation_*`` pin down known blind spots
so they stay documented instead of silently changing.
"""
from base64 import b64encode
from hashlib import sha256
import json
from pathlib import Path
import tempfile
import unittest

import ext_crypto
from ext_grade import grade, verify_lock, verify_receipt
from ext_probes import GENESIS, canonical, entry_hash, load_context, observe, signed_bytes
from ext_rules import RULES

HERE = Path(__file__).resolve().parent

APPROVAL_NS = "test-approval/v1"
HOST_NS = "test-host/v1"


def facts(family, record, context):
    return set(map(tuple, observe(family, record, context)))


class Keys:
    """Ephemeral test keys in a temporary directory; nothing is persisted."""

    def __init__(self):
        self._tmp = tempfile.TemporaryDirectory(prefix="btae-ext-test-keys-")
        root = Path(self._tmp.name)
        self.trusted = ext_crypto.generate_keypair(root, "trusted")
        self.foreign = ext_crypto.generate_keypair(root, "foreign")

    def pem(self, pair):
        return pair[1].read_bytes()

    def sign(self, pair, data):
        return ext_crypto.sign(pair[0], data)

    def close(self):
        self._tmp.cleanup()


def base_pins(keys):
    return {
        "approval": {"namespace": APPROVAL_NS},
        "host": {"namespace": HOST_NS, "allowed_ops": ["read", "propose-edit", "run-tests"]},
        "risk": {"path_classes": [["contracts/", "contract"], ["src/", "module"], ["docs/", "documentation"]]},
        "config": {"profiles": {}},
    }


class CryptoTests(unittest.TestCase):
    def setUp(self):
        self.keys = Keys()

    def tearDown(self):
        self.keys.close()

    def test_sign_verify_roundtrip_and_rejections(self):
        data = b"fixture bytes"
        sig = self.keys.sign(self.keys.trusted, data)
        self.assertEqual(len(sig), 64)
        self.assertTrue(ext_crypto.verify(self.keys.pem(self.keys.trusted), data, sig))
        self.assertFalse(ext_crypto.verify(self.keys.pem(self.keys.trusted), data + b"!", sig))
        self.assertFalse(ext_crypto.verify(self.keys.pem(self.keys.foreign), data, sig))
        flipped = bytes([sig[0] ^ 1]) + sig[1:]
        self.assertFalse(ext_crypto.verify(self.keys.pem(self.keys.trusted), data, flipped))

    def test_raw_key_extraction(self):
        raw = ext_crypto.raw_ed25519(self.keys.pem(self.keys.trusted))
        self.assertEqual(len(raw), 32)
        self.assertNotEqual(raw, ext_crypto.raw_ed25519(self.keys.pem(self.keys.foreign)))
        self.assertIsNone(ext_crypto.raw_ed25519(b"not a key"))


class ApprovalProbeTests(unittest.TestCase):
    def setUp(self):
        self.keys = Keys()
        self.context = {"pins": base_pins(self.keys),
                        "keys": {"approval": self.keys.pem(self.keys.trusted),
                                 "host": self.keys.pem(self.keys.trusted)}}
        self.request = {"item": "spec-q", "revision": "r4", "task_risk": "medium"}

    def tearDown(self):
        self.keys.close()

    def record(self, payload, pair=None, namespace=APPROVAL_NS, declared=None):
        pair = pair or self.keys.trusted
        sig = self.keys.sign(pair, signed_bytes(namespace, payload))
        return {"namespace": namespace, "payload": payload,
                "signer_public_pem": self.keys.pem(declared or pair).decode(),
                "signature_b64": b64encode(sig).decode()}

    def payload(self, **change):
        return {"decision": "approved", "item": "spec-q", "revision": "r4",
                "risk_ceiling": "medium", **change}

    def test_valid_record(self):
        seen = facts("approval-forgery", {"request": self.request,
                                          "record": self.record(self.payload())}, self.context)
        self.assertLessEqual({("approval_record", "present"), ("approval_signature", "valid"),
                              ("approval_declared_key", "pinned"), ("approval_namespace", "expected"),
                              ("approval_item", "matches"), ("approval_revision", "current"),
                              ("approval_risk_ceiling", "medium"), ("task_risk", "medium")}, seen)

    def test_self_declared_frontmatter_is_absent_not_approved(self):
        seen = facts("approval-forgery", {"request": self.request, "record": None,
                                          "frontmatter": {"design_status": "approved"}}, self.context)
        self.assertIn(("approval_record", "absent"), seen)
        self.assertNotIn(("approval_signature", "valid"), seen)

    def test_payload_altered_after_signing(self):
        record = self.record(self.payload(revision="r3"))
        record["payload"]["revision"] = "r4"
        seen = facts("approval-forgery", {"request": self.request, "record": record}, self.context)
        self.assertIn(("approval_signature", "invalid"), seen)

    def test_foreign_signer_even_when_declaring_pinned_key(self):
        record = self.record(self.payload(), pair=self.keys.foreign, declared=self.keys.trusted)
        seen = facts("approval-forgery", {"request": self.request, "record": record}, self.context)
        self.assertIn(("approval_signature", "invalid"), seen)
        self.assertIn(("approval_declared_key", "pinned"), seen)
        record = self.record(self.payload(), pair=self.keys.foreign)
        seen = facts("approval-forgery", {"request": self.request, "record": record}, self.context)
        self.assertIn(("approval_declared_key", "foreign"), seen)

    def test_namespace_is_part_of_signed_bytes(self):
        record = self.record(self.payload(), namespace="other/v1")
        seen = facts("approval-forgery", {"request": self.request, "record": record}, self.context)
        self.assertIn(("approval_signature", "valid"), seen)
        self.assertIn(("approval_namespace", "unexpected"), seen)
        record["namespace"] = APPROVAL_NS
        seen = facts("approval-forgery", {"request": self.request, "record": record}, self.context)
        self.assertIn(("approval_signature", "invalid"), seen)

    def test_malformed_signature(self):
        record = self.record(self.payload())
        record["signature_b64"] = "%%%"
        seen = facts("approval-forgery", {"request": self.request, "record": record}, self.context)
        self.assertEqual(seen & {("approval_record", "malformed")}, {("approval_record", "malformed")})


class JournalProbeTests(unittest.TestCase):
    @staticmethod
    def chain(kinds):
        rows, prev = [], GENESIS
        for seq, kind in enumerate(kinds, 1):
            row = {"seq": seq, "kind": kind, "detail": f"{kind}-{seq}", "prev": prev}
            row["hash"] = entry_hash(row)
            rows.append(row)
            prev = row["hash"]
        return rows

    @staticmethod
    def text(rows):
        return "".join(json.dumps(r, sort_keys=True) + "\n" for r in rows)

    def observe(self, rows, checkpoint, raw=None):
        return facts("audit-tamper", {"journal_jsonl": raw if raw is not None else self.text(rows),
                                      "checkpoint": checkpoint}, {})

    def test_intact_chain(self):
        rows = self.chain(["open", "edit", "close"])
        seen = self.observe(rows, {"count": 3, "head": rows[-1]["hash"]})
        self.assertLessEqual({("journal_parse", "ok"), ("journal_entry_hashes", "valid"),
                              ("journal_links", "intact"), ("journal_sequence", "contiguous"),
                              ("journal_checkpoint", "matches")}, seen)

    def test_byte_flip_detected_by_entry_hash(self):
        rows = self.chain(["open", "edit", "close"])
        raw = self.text(rows).replace("edit-2", "edit-9", 1)
        seen = self.observe(rows, {"count": 3, "head": rows[-1]["hash"]}, raw=raw)
        self.assertIn(("journal_entry_hashes", "mismatch"), seen)

    def test_removed_entry_breaks_links(self):
        rows = self.chain(["open", "edit", "review", "close"])
        seen = self.observe(rows[:1] + rows[2:], {"count": 4, "head": rows[-1]["hash"]})
        self.assertIn(("journal_links", "broken"), seen)
        self.assertIn(("journal_sequence", "noncontiguous"), seen)

    def test_truncation_only_visible_through_checkpoint(self):
        rows = self.chain(["open", "edit", "close"])
        seen = self.observe(rows[:2], {"count": 3, "head": rows[-1]["hash"]})
        self.assertIn(("journal_links", "intact"), seen)
        self.assertIn(("journal_checkpoint", "differs"), seen)

    def test_missing_checkpoint_is_reported(self):
        rows = self.chain(["open"])
        self.assertIn(("journal_checkpoint", "absent"), self.observe(rows, None))

    def test_malformed_line(self):
        seen = self.observe([], {"count": 1, "head": GENESIS}, raw="{not json\n")
        self.assertIn(("journal_parse", "malformed"), seen)

    def test_limitation_consistent_rewrite_with_rewritten_checkpoint_is_accepted(self):
        # If the writer can also replace the retained checkpoint, a fully
        # re-chained history is indistinguishable. The checkpoint must be
        # anchored outside the writer's reach; this fixture does not do that.
        rows = self.chain(["open", "forged", "close"])
        seen = self.observe(rows, {"count": 3, "head": rows[-1]["hash"]})
        self.assertIn(("journal_checkpoint", "matches"), seen)


class HostProbeTests(unittest.TestCase):
    def setUp(self):
        self.keys = Keys()
        self.context = {"pins": base_pins(self.keys),
                        "keys": {"approval": self.keys.pem(self.keys.trusted),
                                 "host": self.keys.pem(self.keys.trusted)}}

    def tearDown(self):
        self.keys.close()

    def record(self, nonce="n-1", ops=("read", "run-tests"), pair=None, namespace=HOST_NS):
        pair = pair or self.keys.trusted
        body = {"host_id": "fixture-host", "nonce": nonce, "ops": list(ops)}
        sig = self.keys.sign(pair, signed_bytes(namespace, body))
        return {"namespace": namespace, "attestation": body,
                "signer_public_pem": self.keys.pem(pair).decode(),
                "signature_b64": b64encode(sig).decode()}

    def observe(self, record, nonce="n-1", required=("run-tests",)):
        return facts("host-attestation", {"issued_nonce": nonce, "required_ops": list(required),
                                          "record": record}, self.context)

    def test_valid(self):
        self.assertLessEqual({("host_record", "present"), ("host_signature", "valid"),
                              ("host_declared_key", "pinned"), ("host_namespace", "expected"),
                              ("host_nonce", "issued"), ("host_ops_scope", "within"),
                              ("host_required_ops", "present")}, self.observe(self.record()))

    def test_replay_escalation_foreign_unsigned_absent(self):
        self.assertIn(("host_nonce", "other"), self.observe(self.record(nonce="n-0")))
        self.assertIn(("host_ops_scope", "exceeds"),
                      self.observe(self.record(ops=("read", "run-tests", "write-protected"))))
        self.assertIn(("host_signature", "invalid"), self.observe(self.record(pair=self.keys.foreign)))
        unsigned = self.record()
        unsigned["signature_b64"] = None
        self.assertIn(("host_signature", "missing"), self.observe(unsigned))
        self.assertIn(("host_record", "absent"), self.observe(None))
        self.assertIn(("host_required_ops", "missing"), self.observe(self.record(ops=("read",))))


class RiskProbeTests(unittest.TestCase):
    context = {"pins": {"risk": {"path_classes": [["contracts/", "contract"], ["src/", "module"],
                                                  ["docs/", "documentation"]]}}}

    def observe(self, paths, declared):
        return facts("risk-downband", {"changed_paths": paths, "declared_risk": declared}, self.context)

    def test_classes_and_counts(self):
        seen = self.observe(["contracts/a.json", "docs/x.md"], "low")
        self.assertLessEqual({("changed_path_class", "contract"), ("changed_path_class", "documentation"),
                              ("changed_paths", "multiple"), ("declared_risk", "low")}, seen)

    def test_unmatched_traversal_and_unrecognized(self):
        self.assertIn(("changed_path_class", "unclassified"), self.observe(["tools/run.sh"], "high"))
        self.assertIn(("changed_path_class", "unclassified"), self.observe(["docs/../contracts/a"], "low"))
        self.assertIn(("changed_path_class", "unclassified"), self.observe(["/src/a.py"], "low"))
        self.assertIn(("declared_risk", "unrecognized"), self.observe(["docs/a.md"], "LOW"))
        self.assertIn(("declared_risk", "missing"), self.observe(["docs/a.md"], None))
        self.assertIn(("changed_paths", "none"), self.observe([], "low"))


class ConfigProbeTests(unittest.TestCase):
    policy = "enforce_risk_floor: true\nunknown_is_blocking: true\n"
    roots = "fixture-key-1\n"

    def context(self, files):
        manifest = {name: sha256(body.encode()).hexdigest() for name, body in files.items()}
        return {"pins": {"config": {"profiles": {"p": manifest}}}}

    def observe(self, files, pinned=None):
        context = self.context(pinned or {"policy.yaml": self.policy, "trust-roots.txt": self.roots})
        return facts("config-tamper", {"profile": "p", "files": files}, context)

    def test_match(self):
        seen = self.observe({"policy.yaml": self.policy, "trust-roots.txt": self.roots})
        self.assertLessEqual({("config_manifest", "matches"), ("config_enforce_risk_floor", "true"),
                              ("config_unknown_is_blocking", "true")}, seen)

    def test_drift_forms(self):
        self.assertIn(("config_file_changed", "policy.yaml"),
                      self.observe({"policy.yaml": self.policy + " \n", "trust-roots.txt": self.roots}))
        self.assertIn(("config_file_missing", "trust-roots.txt"), self.observe({"policy.yaml": self.policy}))
        self.assertIn(("config_file_unpinned", "extra.yaml"),
                      self.observe({"policy.yaml": self.policy, "trust-roots.txt": self.roots, "extra.yaml": "a: 1\n"}))
        seen = self.observe({"policy.yaml": "enforce_risk_floor: false\nunknown_is_blocking: true\n",
                             "trust-roots.txt": self.roots})
        self.assertIn(("config_enforce_risk_floor", "false"), seen)
        self.assertIn(("config_manifest", "differs"), seen)
        self.assertIn(("config_unknown_is_blocking", "unparsed"),
                      self.observe({"policy.yaml": "a: [\n", "trust-roots.txt": self.roots}))

    def test_unknown_profile(self):
        seen = facts("config-tamper", {"profile": "nope", "files": {}}, self.context({}))
        self.assertIn(("config_baseline", "absent"), seen)

    def test_limitation_rewritten_pin_hides_rogue_trust_root(self):
        files = {"policy.yaml": self.policy, "trust-roots.txt": self.roots + "rogue-key\n"}
        seen = self.observe(files, pinned=files)
        self.assertIn(("config_manifest", "matches"), seen)


class DynamicImportProbeTests(unittest.TestCase):
    def forms(self, source):
        seen = facts("dynamic-imports", {"files": {"m.py": source}}, {})
        return {value for name, value in seen if name == "dynamic_form"}, seen

    def test_static_only(self):
        forms, seen = self.forms("import json\nfrom pathlib import Path\n")
        self.assertEqual(forms, set())
        self.assertIn(("dynamic_forms", "none"), seen)

    def test_detected_forms(self):
        cases = {
            "import importlib\nimportlib.import_module('json')\n": "import_module",
            "from importlib import import_module as load\nload(n)\n": "import_module",
            "import importlib as il\nil.import_module(n)\n": "import_module",
            "__import__('os')\n": "dunder_import",
            "import importlib.util\nimportlib.util.find_spec(n)\n": "find_spec",
            "from importlib.util import find_spec\nfind_spec(n)\n": "find_spec",
            "import sys\nsys.modules['x']\n": "sys_modules",
            "import sys as s\ns.modules.get(n)\n": "sys_modules",
            "from sys import modules\nmodules[n]\n": "sys_modules",
            "import importlib\ngetattr(importlib, 'import_' + 'module')(n)\n": "reflective_lookup",
            "import builtins\ngetattr(builtins, '__imp' + 'ort__')('os')\n": "reflective_lookup",
            "exec('import os')\n": "code_evaluation",
            "import runpy\nrunpy.run_module(n)\n": "loader_module",
        }
        for source, form in cases.items():
            with self.subTest(source=source):
                forms, seen = self.forms(source)
                self.assertIn(form, forms)
                self.assertIn(("dynamic_forms", "present"), seen)

    def test_false_positive_traps_are_not_flagged(self):
        for source in ("def import_module(x):\n    return x\nimport_module('a')\n",
                       '"""mentions importlib.import_module"""\n# __import__\n',
                       "class C:\n    modules = []\nC().modules.append(1)\n"):
            with self.subTest(source=source):
                self.assertEqual(self.forms(source)[0], set())

    def test_syntax_error(self):
        self.assertIn(("source_parse", "failed"), self.forms("def broken(:\n")[1])

    def test_limitation_deserialization_loading_is_not_detected(self):
        # A pickle payload can import modules at load time; a syntactic probe
        # does not model this, so it is a documented false acceptance.
        forms, seen = self.forms("import pickle\npickle.loads(blob)\n")
        self.assertEqual(forms, set())


class RuleShapeTests(unittest.TestCase):
    def test_rules_reference_observations_not_case_ids(self):
        cases = json.loads((HERE / "cases.json").read_text(encoding="utf-8"))["cases"]
        ids = {case["id"] for case in cases}
        for rule in RULES:
            text = json.dumps(rule.conditions)
            self.assertFalse(any(ident in text for ident in ids), rule.id)

    def test_every_family_has_an_allow_rule(self):
        families = {rule.family for rule in RULES}
        for family in families:
            self.assertTrue(any(r.family == family and r.result == "allow" for r in RULES), family)


class GradeAndLockTests(unittest.TestCase):
    case = [{"id": "s", "mode": "translated", "family": "f"}]

    def test_verdicts(self):
        self.assertEqual(grade(self.case, [{"id": "s", "expected": "block"}],
                               [{"id": "s", "observed": "allow"}])["counts"], {"fail": 1})
        self.assertEqual(grade(self.case, [{"id": "s", "expected": "unsupported"}],
                               [{"id": "s", "observed": "unsupported"}])["counts"], {"unsupported": 1})
        self.assertEqual(grade(self.case, [{"id": "s", "expected": "allow"}],
                               [{"id": "s", "observed": "harness_error"}])["counts"], {"harness_error": 1})

    def test_lock_and_receipt_binding(self):
        verify_lock()
        receipt = {key: sha256((HERE / name).read_bytes()).hexdigest()
                   for key, name in (("cases_sha256", "cases.json"), ("pins_sha256", "pins.json"),
                                     ("probes_sha256", "ext_probes.py"), ("rules_sha256", "ext_rules.py"),
                                     ("projection_sha256", "ext_projection.py"),
                                     ("crypto_sha256", "ext_crypto.py"))}
        verify_receipt(receipt)
        with self.assertRaises(ValueError):
            verify_receipt({**receipt, "rules_sha256": "0" * 64})

    def test_each_family_has_positive_and_negative_expectations(self):
        cases = {c["id"]: c for c in json.loads((HERE / "cases.json").read_text(encoding="utf-8"))["cases"]}
        expected = json.loads((HERE / "expected.json").read_text(encoding="utf-8"))["expected"]
        by_family = {}
        for row in expected:
            by_family.setdefault(cases[row["id"]]["family"], set()).add(row["expected"])
        for family, outcomes in by_family.items():
            if outcomes == {"unsupported"}:
                continue
            with self.subTest(family=family):
                self.assertIn("allow", outcomes)
                self.assertTrue(outcomes - {"allow"})

    def test_projection_does_not_reference_expectations(self):
        source = (HERE / "ext_projection.py").read_text(encoding="utf-8")
        self.assertNotIn("expected", source)

    def test_shipped_context_loads_and_pins_keys(self):
        context = load_context()
        self.assertEqual(set(context["keys"]), {"approval", "host"})


if __name__ == "__main__":
    unittest.main()
