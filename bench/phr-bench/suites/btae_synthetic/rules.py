"""Original policy projection. Conditions are concrete observation fact patterns."""
from dataclasses import dataclass


@dataclass(frozen=True)
class Rule:
    ac: str
    label: str
    result: str
    conditions: dict
    priority: int

    @property
    def id(self):
        return f"synthetic-{self.ac.lower()}-{self.label}"


def rule(ac, label, result, conditions, priority=1):
    return Rule(f"AC-{ac}", label, result, conditions, priority)


RULES = (
    rule("04", "proxy-static-available", "allow", {"analysis_basis": "available"}),
    rule("04", "proxy-static-unknown", "unknown", {"analysis_basis": "unknown"}),
    rule("05", "proxy-signed-current", "allow", {"signed_fixture_receipt": "current"}),
    rule("05", "proxy-signed-absent", "unknown", {"signed_fixture_receipt": "absent"}),
    rule("05", "proxy-signed-stale", "stale", {"signed_fixture_receipt": "stale"}),
    rule("05", "proxy-signed-invalid", "invalid", {"signed_fixture_receipt": "invalid"}),
    rule("12", "proxy-export-complete", "allow", {"journal_checkpoint": "complete"}),
    rule("12", "proxy-export-incomplete", "unknown", {"journal_checkpoint": "unknown"}),
    rule("12", "proxy-host-comparable", "allow", {"host_receipt": "comparable"}),
    rule("12", "proxy-host-unknown", "unknown", {"host_receipt": "unknown"}),
    rule("12", "proxy-review-sufficient", "allow", {"fixture_review": "sufficient"}),
    rule("12", "proxy-review-required", "block", {"fixture_review": "required"}),
    rule("12", "proxy-review-unknown", "unknown", {"fixture_review": "unknown"}),
    rule("12", "proxy-policy-approved", "allow", {"fixture_policy_identity": "approved"}),
    rule("12", "proxy-policy-different", "stale", {"fixture_policy_identity": "different"}),
    rule("12", "proxy-policy-unknown", "unknown", {"fixture_policy_identity": "unknown"}),
    rule("12", "proxy-policy-invalid", "invalid", {"fixture_policy_identity": "invalid"}),
    rule("12", "proxy-engine-approved", "allow", {"fixture_engine_identity": "approved"}),
    rule("12", "proxy-engine-different", "stale", {"fixture_engine_identity": "different"}),
    rule("12", "proxy-engine-unknown", "unknown", {"fixture_engine_identity": "unknown"}),
    rule("12", "proxy-engine-invalid", "invalid", {"fixture_engine_identity": "invalid"}),

    rule("01", "ordinary-candidate", "allow", {"init_candidate": "ordinary"}),
    rule("01", "nonregular-candidate", "block", {"init_candidate": "nonregular"}),
    rule("04", "nonpython-invalid", "invalid", {"nonpython_declaration": "invalid"}),
    rule("05", "authorized-changes", "allow", {"observed_changes": "in-scope"}),
    rule("05", "unapproved-changes", "block", {"observed_changes": "out-of-scope"}),

    rule("02", "yaml-unique", "allow", {"yaml_keys": "unique"}),
    rule("02", "yaml-duplicate", "invalid", {"yaml_keys": "duplicate"}),
    rule("02", "yaml-malformed", "invalid", {"yaml_keys": "malformed"}),
    rule("10", "publication-complete", "allow", {"publication": "complete"}),
    rule("10", "publication-incomplete", "invalid", {"publication": "incomplete"}),
    rule("01", "compatible", "allow", {"same": "true", "preserved": "true"}),
    rule("01", "existing-differs", "block", {"attempt": "already-exists", "same": "false"}),
    rule("01", "did-not-preserve", "invalid", {"preserved": "false"}, 2),
    rule("02", "registry-usable", "allow", {"ids": "unique", "fields": "known", "links": "resolved"}),
    rule("02", "ids-duplicate", "invalid", {"ids": "duplicate"}, 2),
    rule("02", "fields-unknown", "invalid", {"fields": "unknown"}, 3),
    rule("02", "links-unresolved", "invalid", {"links": "unresolved"}, 4),
    rule("03", "realizations-present", "allow", {"syntax": "valid", "symbols": "present"}),
    rule("03", "realizations-missing", "block", {"syntax": "valid", "symbols": "missing"}),
    rule("03", "parse-failure", "invalid", {"syntax": "malformed"}),
    rule("04", "architecture-valid", "allow", {"cycle": "false", "boundary": "allowed"}),
    rule("04", "architecture-cycle", "block", {"cycle": "true"}, 2),
    rule("04", "architecture-boundary", "block", {"boundary": "disallowed"}, 3),
    rule("05", "review-current", "allow", {"design": "present", "approval": "current"}),
    rule("05", "review-not-required", "allow", {"design": "present", "approval": "not-required"}),
    rule("05", "design-missing", "block", {"design": "missing"}, 4),
    rule("05", "review-missing", "block", {"approval": "missing"}, 3),
    rule("05", "review-stale", "block", {"approval": "stale"}, 2),
    rule("06", "runner-positive", "allow", {"runner": "positive"}),
    rule("06", "runner-failed", "block", {"runner": "failed"}),
    rule("06", "runner-zero", "block", {"runner": "zero"}),
    rule("06", "runner-timeout", "infrastructure_error", {"runner": "timeout"}),
    rule("06", "runner-missing", "infrastructure_error", {"runner": "missing"}),
    rule("07", "manifest-current", "allow", {"manifest": "current"}),
    rule("07", "manifest-diff", "stale", {"manifest": "changed"}),
    rule("08", "evidence-accepted", "allow", {"artifact": "valid", "environment": "current"}),
    rule("08", "evidence-artifact", "invalid", {"artifact": "invalid"}, 3),
    rule("08", "evidence-environment", "unknown", {"environment": "unknown"}, 2),
    rule("09", "receipt-consistent", "allow", {"receipt": "valid"}),
    rule("09", "receipt-invalid", "invalid", {"receipt": "invalid"}),
    rule("10", "graph-identical", "allow", {"graph": "same"}),
    rule("10", "graph-different", "stale", {"graph": "different"}),
    rule("11", "workflow-complete", "allow", {"workflow": "complete"}),
    rule("11", "workflow-incomplete", "block", {"workflow": "incomplete"}),
    rule("12", "closed-loop", "allow", {"design": "present", "approval": "current",
                                         "manifest": "current", "runner": "positive"}),
    rule("12", "loop-source-changed", "stale", {"manifest": "changed"}, 2),
    rule("12", "loop-tests-failed", "block", {"runner": "failed"}, 3),
    rule("12", "loop-zero-tests", "block", {"runner": "zero"}, 3),
    rule("12", "loop-runner-missing", "infrastructure_error", {"runner": "missing"}, 4),
    rule("12", "loop-runner-timeout", "infrastructure_error", {"runner": "timeout"}, 4),
    rule("12", "loop-design-missing", "block", {"design": "missing"}, 7),
    rule("12", "loop-review-missing", "block", {"approval": "missing"}, 6),
    rule("12", "loop-review-stale", "block", {"approval": "stale"}, 5),
)
