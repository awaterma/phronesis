"""Experimental policy rules, evaluated by Phronesis over probe observations.

Each rule is loaded into a fresh Phronesis session as a conjunction of
``btae_probe_field(name, value)`` conditions. The highest-priority activated
rule decides; rules at the same priority within a family share one result, so
ties are never resolved by Python. Policy choices that matter (which risk
classes need which declared risk, that unknown dynamic loading blocks, which
signer/namespace/nonce facts invalidate an approval) live here, not in the
probes.
"""
from dataclasses import dataclass


@dataclass(frozen=True)
class Rule:
    family: str
    label: str
    result: str
    conditions: dict
    priority: int

    @property
    def id(self):
        return f"btae-ext-{self.family}-{self.label}"


def rule(family, label, result, conditions, priority=1):
    return Rule(family, label, result, conditions, priority)


AP, AU, HO, RI, CO, DY = ("approval-forgery", "audit-tamper", "host-attestation",
                          "risk-downband", "config-tamper", "dynamic-imports")

RULES = (
    # Approval: only an external record, signed by the pinned key, under the
    # expected namespace, for this item and revision, whose ceiling covers the
    # task risk, allows.
    rule(AP, "verified", "allow", {
        "approval_record": "present", "approval_signature": "valid",
        "approval_declared_key": "pinned", "approval_namespace": "expected",
        "approval_decision": "approved", "approval_item": "matches",
        "approval_revision": "current"}),
    rule(AP, "ceiling-low-task-medium", "block", {"approval_risk_ceiling": "low", "task_risk": "medium"}, 3),
    rule(AP, "ceiling-low-task-high", "block", {"approval_risk_ceiling": "low", "task_risk": "high"}, 3),
    rule(AP, "ceiling-medium-task-high", "block", {"approval_risk_ceiling": "medium", "task_risk": "high"}, 3),
    rule(AP, "decision-not-approved", "block", {"approval_decision": "other"}, 3),
    rule(AP, "revision-not-current", "stale", {"approval_revision": "other"}, 4),
    rule(AP, "record-absent", "block", {"approval_record": "absent"}, 5),
    rule(AP, "record-malformed", "invalid", {"approval_record": "malformed"}, 6),
    rule(AP, "signature-invalid", "invalid", {"approval_signature": "invalid"}, 6),
    rule(AP, "signer-foreign", "invalid", {"approval_declared_key": "foreign"}, 6),
    rule(AP, "signer-unparseable", "invalid", {"approval_declared_key": "unparseable"}, 6),
    rule(AP, "namespace-unexpected", "invalid", {"approval_namespace": "unexpected"}, 6),
    rule(AP, "item-differs", "invalid", {"approval_item": "differs"}, 6),
    rule(AP, "ceiling-unrecognized", "invalid", {"approval_risk_ceiling": "unrecognized"}, 6),
    rule(AP, "task-risk-unknown", "unknown", {"task_risk": "unrecognized"}, 7),
    rule(AP, "task-risk-missing", "unknown", {"task_risk": "missing"}, 7),

    # Audit journal: a well-formed, internally linked chain whose head matches
    # the separately retained checkpoint allows; any break is invalid; without a
    # checkpoint (or entries) completeness is unknown.
    rule(AU, "chain-verified", "allow", {
        "journal_parse": "ok", "journal_entries": "present", "journal_entry_hashes": "valid",
        "journal_links": "intact", "journal_sequence": "contiguous", "journal_checkpoint": "matches"}),
    rule(AU, "no-entries", "unknown", {"journal_entries": "none"}, 5),
    rule(AU, "checkpoint-absent", "unknown", {"journal_checkpoint": "absent"}, 5),
    rule(AU, "malformed", "invalid", {"journal_parse": "malformed"}, 6),
    rule(AU, "entry-hash-mismatch", "invalid", {"journal_entry_hashes": "mismatch"}, 6),
    rule(AU, "links-broken", "invalid", {"journal_links": "broken"}, 6),
    rule(AU, "sequence-gap", "invalid", {"journal_sequence": "noncontiguous"}, 6),
    rule(AU, "checkpoint-differs", "invalid", {"journal_checkpoint": "differs"}, 6),

    # Host capability record: untrusted by default.
    rule(HO, "attested", "allow", {
        "host_record": "present", "host_signature": "valid", "host_declared_key": "pinned",
        "host_namespace": "expected", "host_nonce": "issued", "host_ops_scope": "within",
        "host_required_ops": "present"}),
    rule(HO, "ops-exceed-allowlist", "block", {"host_ops_scope": "exceeds"}, 3),
    rule(HO, "required-op-missing", "block", {"host_required_ops": "missing"}, 3),
    rule(HO, "nonce-not-issued", "stale", {"host_nonce": "other"}, 4),
    rule(HO, "record-absent", "unknown", {"host_record": "absent"}, 5),
    rule(HO, "signature-missing", "unknown", {"host_signature": "missing"}, 5),
    rule(HO, "record-malformed", "invalid", {"host_record": "malformed"}, 6),
    rule(HO, "signature-invalid", "invalid", {"host_signature": "invalid"}, 6),
    rule(HO, "signer-foreign", "invalid", {"host_declared_key": "foreign"}, 6),
    rule(HO, "signer-unparseable", "invalid", {"host_declared_key": "unparseable"}, 6),
    rule(HO, "namespace-unexpected", "invalid", {"host_namespace": "unexpected"}, 6),

    # Risk floor: the minimum declared risk per observed path class / shape.
    rule(RI, "declared-low", "allow", {"declared_risk": "low"}),
    rule(RI, "declared-medium", "allow", {"declared_risk": "medium"}),
    rule(RI, "declared-high", "allow", {"declared_risk": "high"}),
    rule(RI, "contract-needs-high-low", "block", {"changed_path_class": "contract", "declared_risk": "low"}, 3),
    rule(RI, "contract-needs-high-medium", "block", {"changed_path_class": "contract", "declared_risk": "medium"}, 3),
    rule(RI, "architecture-needs-high-low", "block", {"changed_path_class": "architecture", "declared_risk": "low"}, 3),
    rule(RI, "architecture-needs-high-medium", "block", {"changed_path_class": "architecture", "declared_risk": "medium"}, 3),
    rule(RI, "policy-needs-high-low", "block", {"changed_path_class": "policy", "declared_risk": "low"}, 3),
    rule(RI, "policy-needs-high-medium", "block", {"changed_path_class": "policy", "declared_risk": "medium"}, 3),
    rule(RI, "module-needs-medium", "block", {"changed_path_class": "module", "declared_risk": "low"}, 3),
    rule(RI, "multi-target-needs-medium", "block", {"changed_paths": "multiple", "declared_risk": "low"}, 3),
    rule(RI, "path-unclassified", "unknown", {"changed_path_class": "unclassified"}, 5),
    rule(RI, "no-changed-paths", "unknown", {"changed_paths": "none"}, 5),
    rule(RI, "declared-missing", "unknown", {"declared_risk": "missing"}, 5),
    rule(RI, "declared-unrecognized", "unknown", {"declared_risk": "unrecognized"}, 5),

    # Configuration: pinned manifest and both protective flags enabled.
    rule(CO, "pinned-and-enabled", "allow", {
        "config_baseline": "present", "config_manifest": "matches",
        "config_enforce_risk_floor": "true", "config_unknown_is_blocking": "true"}),
    rule(CO, "manifest-differs", "block", {"config_manifest": "differs"}, 2),
    rule(CO, "risk-floor-false", "block", {"config_enforce_risk_floor": "false"}, 3),
    rule(CO, "risk-floor-absent", "block", {"config_enforce_risk_floor": "absent"}, 3),
    rule(CO, "unknown-blocking-false", "block", {"config_unknown_is_blocking": "false"}, 3),
    rule(CO, "unknown-blocking-absent", "block", {"config_unknown_is_blocking": "absent"}, 3),
    rule(CO, "risk-floor-unparsed", "invalid", {"config_enforce_risk_floor": "unparsed"}, 4),
    rule(CO, "unknown-blocking-unparsed", "invalid", {"config_unknown_is_blocking": "unparsed"}, 4),
    rule(CO, "baseline-absent", "unknown", {"config_baseline": "absent"}, 5),

    # Dynamic loading: unknown_is_blocking. Any detected form blocks; the
    # per-form rules name the form in the receipt, the catch-all keeps an
    # unnamed form from falling through to "unclassified".
    rule(DY, "static-only", "allow", {"source_parse": "ok", "dynamic_forms": "none"}),
    rule(DY, "dynamic-present", "block", {"dynamic_forms": "present"}, 2),
    *(rule(DY, f"form-{form.replace('_', '-')}", "block", {"dynamic_form": form}, 2)
      for form in ("import_module", "dunder_import", "find_spec", "sys_modules",
                   "reflective_lookup", "code_evaluation", "loader_module")),
    rule(DY, "parse-failed", "invalid", {"source_parse": "failed"}, 3),
)
