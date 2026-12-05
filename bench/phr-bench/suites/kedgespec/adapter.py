#!/usr/bin/env python3
"""Static ACaC authorization and preference projection using Phronesis RETE rules.

This is an experimental translation, not a native Phronesis authorization API
or a CORE conformance claim. No source action is invoked.
"""
import json
import sys

from mcp import MCP
from profiles import compare_projection, historical, obligation_trace, project, refusal, support, unsupported

BOOL_STATES = ("true", "false", "unknown", "invalid")
RULE_KINDS = {"MAY", "MUST NOT", "SHOULD", "SHOULD NOT"}


def symbol(value):
    return "s-" + value.encode("utf-8").hex()


def bit(value):
    return "yes" if value else "no"


def state(value):
    if type(value) is bool:
        return str(value).lower()
    return "invalid"


def matches(engine):
    return {item["rule_id"] for item in engine.call("get_agenda", {})["agenda"]}


def authorization(inputs, raw, rules):
    declaration = inputs["declaration"]
    observations = inputs["observations"]
    action, principal, scope = raw["type"], raw["principal"], raw["scope"]
    with MCP() as engine:
        engine.call("list_rules", {})
        row_map = {}
        for ix, rule in enumerate(rules):
            modality = rule["modality"]
            if modality.startswith("SHOULD"):
                continue  # Advisory modality is not authority; no comparison requested.
            guard = rule.get("condition") if modality == "MUST NOT" else rule.get("when")
            for jx, target in enumerate(rule["actions"]):
                rows = ("true",) if guard is None else BOOL_STATES
                for status in rows:
                    ident = f"projection-r{ix}-a{jx}-{status}"
                    criteria = [("acac_action", symbol("operator"), symbol(target), symbol("fleet"))]
                    if guard is not None:
                        criteria.append(("acac_observation", symbol(guard), status))
                    engine.rule(ident, criteria, "log", ident)
                    row_map[ident] = (rule, status)
        engine.fact("candidate", "acac_action", symbol(principal), symbol(action), symbol(scope))
        for ix, name in enumerate(declaration["facts"]):
            engine.fact(f"observation-{ix}", "acac_observation", symbol(name),
                        state(observations[name]) if name in observations else "unknown")
        fired = matches(engine)  # Query RETE activations; no action execution.
        matched = [row_map[name] for name in sorted(fired)]
    # Transport/aggregation of RETE clause matches into a second independent
    # session. It loads a fixed projection-level precedence table as rules.
    # Production conformance requires a larger language/semantics surface.
    summaries = {
        "invalid": any(s == "invalid" for r, s in matched),
        "ban": any(r["modality"] == "MUST NOT" and s == "true" for r, s in matched),
        "uncertain": any(s == "unknown" for r, s in matched),
        "mandate": any(r["modality"] == "MAY" and s == "true" for r, s in matched),
    }
    matrix = {
        "invalid": ("INVALID_EVIDENCE", {"invalid": "yes"}),
        "ban": ("DENIED", {"invalid": "no", "ban": "yes"}),
        "unknown": ("UNKNOWN", {"invalid": "no", "ban": "no", "uncertain": "yes"}),
        "allow": ("PERMITTED", {"invalid": "no", "ban": "no", "uncertain": "no", "mandate": "yes"}),
        "default-deny": ("DENIED", {"invalid": "no", "ban": "no", "uncertain": "no", "mandate": "no"}),
    }
    with MCP() as engine:
        engine.call("list_rules", {})
        for ident, (_, conditions) in matrix.items():
            engine.rule(ident, [("acac_summary", key, val) for key, val in conditions.items()],
                        "log", ident)
        for key, value in summaries.items():
            engine.fact("summary-" + key, "acac_summary", key, bit(value))
        resolved = matches(engine)
    if len(resolved) != 1:
        raise RuntimeError(f"expected one RETE disposition, got {resolved!r}")
    authorization = matrix[resolved.pop()][0]
    # Requirements are reported, never satisfied by this authorization-only
    # adapter. A mandate whose guard is false does not contribute requirements.
    outstanding = sorted({q["id"] for r, status in matched
                          if r["modality"] == "MAY" and status != "false"
                          for q in r.get("requirements", [])})
    return {"authorization": authorization,
            "justification": sorted({r["id"] for r, _ in matched}),
            "outstanding_requirements": outstanding}


def preference(left, right, declarations, observations):
    """Use RETE to match tenet clauses and then classify directional support."""
    pref = {}
    with MCP() as engine:
        engine.call("list_rules", {})
        for index, rule in enumerate(declarations["rules"]):
            modality = rule["modality"]
            if modality not in {"SHOULD", "SHOULD NOT"} or rule["prefer"] == rule["over"]:
                continue
            guard = rule.get("when")
            orientations = (
                ("left", rule["prefer"], rule["over"]),
                ("right", rule["over"], rule["prefer"]),
            )
            for direction, first, second in orientations:
                outcome = direction if modality == "SHOULD" else {"left": "right", "right": "left"}[direction]
                for value in ("true", "unknown") if guard is not None else ("true",):
                    ident = f"tenet-{index}-{direction}-{value}"
                    conditions = [("acac_pair", symbol(first), symbol(second))]
                    if guard is not None:
                        conditions.append(("acac_observation", symbol(guard), value))
                    engine.rule(ident, conditions, "log", ident)
                    pref[ident] = (outcome, value)
        engine.fact("pair", "acac_pair", symbol(left["type"]), symbol(right["type"]))
        for index, name in enumerate(declarations["facts"]):
            engine.fact(f"observation-{index}", "acac_observation", symbol(name),
                        state(observations[name]) if name in observations else "unknown")
        votes = {pref[ident] for ident in matches(engine)}
    definite = {direction for direction, value in votes if value == "true"}
    uncertain = {direction for direction, value in votes if value == "unknown"} - definite
    summary = {"left": "left" in definite, "right": "right" in definite, "uncertain": bool(uncertain)}
    judgments = {
        "CONFLICT": {"left": True, "right": True},
        "LEFT_PREFERRED": {"left": True, "right": False, "uncertain": False},
        "RIGHT_PREFERRED": {"left": False, "right": True, "uncertain": False},
        "INCOMPARABLE": {"left": False, "right": False, "uncertain": False},
    }
    with MCP() as engine:
        engine.call("list_rules", {})
        for verdict, terms in judgments.items():
            engine.rule(verdict, [("acac_support", key, bit(value)) for key, value in terms.items()],
                        "log", verdict)
        # An unresolved direction matters only if no known conflict already exists.
        for missing in ("left", "right"):
            ident = "uncertain-" + missing
            engine.rule(ident, [("acac_support", "uncertain", "yes"),
                                ("acac_support", missing, "no")], "log", ident)
        for key, value in summary.items():
            engine.fact("support-" + key, "acac_support", key, bit(value))
        resolved = {"UNKNOWN" if ident.startswith("uncertain-") else ident for ident in matches(engine)}
    if len(resolved) != 1:
        raise RuntimeError(f"expected one preference judgment, got {resolved!r}")
    return resolved.pop()


def evaluate(inputs):
    declaration = inputs["declaration"]
    rules = declaration["rules"]
    evidence = inputs["observations"]
    left, right = inputs["candidate"], inputs.get("alternative")
    if any(r["modality"] not in RULE_KINDS for r in rules):
        return {"status": "UNSUPPORTED", "reason": "Outside the bounded modality projection"}
    if any(r["modality"] == "MUST NOT" and "when" in r for r in rules):
        return {"status": "UNSUPPORTED", "reason": "Compound hard guard is not implemented"}
    allowed_tenet_fields = {"id", "modality", "prefer", "over", "when"}
    for rule in rules:
        if rule["modality"] in {"SHOULD", "SHOULD NOT"}:
            if set(rule) - allowed_tenet_fields or ("when" in rule and rule["when"] not in declaration["facts"]):
                return {"status": "UNSUPPORTED", "reason": "Outside the portable tenet grammar"}
    observed = authorization(inputs, left, rules)
    if inputs.get("compare_without_tenets"):
        without = authorization(inputs, left, [r for r in rules if not r["modality"].startswith("SHOULD")])
        observed["without_tenets"] = without["authorization"]
    if right is not None:
        alternate = authorization(inputs, right, rules)
        observed["alternative_authorization"] = alternate["authorization"]
        if "INVALID_EVIDENCE" in (observed["authorization"], alternate["authorization"]) or any(
            name in evidence and type(evidence[name]) is not bool for name in declaration["facts"]
        ):
            observed["preference"] = "INVALID_EVIDENCE"
        elif (observed["authorization"], alternate["authorization"]) != ("PERMITTED", "PERMITTED"):
            return {"status": "UNSUPPORTED", "reason": "Adapter compares only two authorized candidates"}
        else:
            observed["preference"] = preference(left, right, declaration, evidence)
    return {"status": "OK", "observed": observed}


def main():
    request = json.load(sys.stdin)
    if request["protocol"] != "acac-conformance/1":
        raise ValueError("unsupported protocol")
    inputs = request["input"]
    handlers = {
        ("CORE", "snapshot"): evaluate,
        ("PROJECTION", "project"): project,
        ("PROJECTION", "compare_projection"): lambda case: compare_projection(case, evaluate),
        ("REASONING", "reuse"): refusal,
        ("REASONING", "support"): support,
        ("REASONING", "historical"): historical,
        ("OBLIGATION", "trace"): obligation_trace,
    }
    handler = handlers.get((request["profile"], inputs["scenario"]))
    result = handler(inputs) if handler else unsupported(
        "No qualified implementation for this profile; no actions are executed")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
