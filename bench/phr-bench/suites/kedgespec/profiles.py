"""Bounded, no-effect translations for portable projection and reasoning."""
from itertools import product

from mcp import MCP


def unsupported(reason):
    return {"status": "UNSUPPORTED", "reason": reason}


def report(**observed):
    return {"status": "OK", "observed": observed}


def project(inputs):
    unsupported_ids = []
    for requirement in inputs["requirements"]:
        if requirement["boundary"] != "protected-effect" or requirement["kind"] != "fresh-evidence":
            return unsupported("Unknown requirement kind or boundary")
        if any(provider["plane"] == "protected-effect" for provider in inputs["providers"]):
            return unsupported("This projection does not qualify protected-effect providers")
        unsupported_ids.append(requirement["id"])
    if not unsupported_ids:
        return unsupported("No protected-effect requirement to check")
    return report(deployment_ready=False, unsupported_requirements=sorted(unsupported_ids))


def compare_projection(inputs, evaluate):
    original = inputs["declaration"]
    tenet = inputs["change"]
    if tenet["modality"] not in {"SHOULD", "SHOULD NOT"}:
        return unsupported("Projection comparison only adds an advisory tenet")
    if not any(p["plane"] == "control" and p["domain"] == "boolean-snapshot"
               and "snapshot-authorization" in p["capabilities"] for p in inputs["providers"]):
        return unsupported("No declared Boolean snapshot authorization projection")
    updated = original | {"rules": [*original["rules"], tenet]}
    facts = original["facts"]
    actions = sorted({action for r in original["rules"] for action in r.get("actions", [])})
    if len(actions) > 4 or len(facts) > 1 or not {tenet["prefer"], tenet["over"]} <= set(actions):
        return unsupported("Outside the bounded Boolean sweep")
    candidates = {kind: {"type": kind, "principal": "operator", "scope": "fleet"} for kind in actions}
    left, right = (candidates[tenet[field]] for field in ("prefer", "over"))
    preserved, changed = True, False
    for values in product((False, True, None), repeat=len(facts)):
        observations = {k: v for k, v in zip(facts, values) if v is not None}
        common = {"observations": observations}
        for candidate in candidates.values():
            auth = gateway_comparison(evaluate, original, updated, common | {"candidate": candidate})
            if auth is None:
                return unsupported("Unsupported gateway decision in projection")
            preserved &= auth
        pair = common | {"candidate": left, "alternative": right}
        outcomes = [evaluate(pair | {"declaration": d}) for d in (original, updated)]
        if all(r["status"] == "OK" for r in outcomes):
            changed |= outcomes[0]["observed"]["preference"] != outcomes[1]["observed"]["preference"]
        else:
            return unsupported("Projection needs two permitted candidates in every sampled snapshot")
    return report(gateway_decisions_preserved=preserved, guidance_changed=changed)


def gateway_comparison(evaluate, original, updated, inputs):
    results = [evaluate(inputs | {"declaration": declaration}) for declaration in (original, updated)]
    if any(result["status"] != "OK" for result in results):
        return None
    return results[0]["observed"] == results[1]["observed"]


def refusal(inputs):
    record, consumer = inputs["judgment"], inputs["consumer"]
    crosses_private = record["disclosure"] == "PRIVATE" and record["owner"] != consumer["principal"]
    mismatch = any(record[field] != consumer[field] for field in ("claim", "resource", "tenant"))
    if mismatch or crosses_private:
        return report(reuse="REFUSED", disclosed=False)
    return unsupported("No affirmative reuse without verified assurance, lifetime, and share scope")


def evidence_state(atom, available, now):
    if atom["id"] not in available:
        return "unavailable"
    return "fresh" if now < atom["expires_at"] else "expired"


def support(inputs):
    environments = inputs["environments"]
    if not inputs["complete"] or not environments or any(not group for group in environments):
        return unsupported("Requires a nonempty complete evidence enumeration")
    if any(atom["type"] != "evidence" for group in environments for atom in group):
        return unsupported("Only evidence-expiry dependencies are translated")
    available = set(inputs["available"])
    states = [[evidence_state(atom, available, inputs["as_of"]) for atom in group]
              for group in environments]
    with MCP() as engine:
        engine.call("list_rules", {})
        for row_index, row in enumerate(states):
            criteria = [("acac_evidence", f"row-{row_index}", f"atom-{ix}", "fresh")
                        for ix in range(len(row))]
            ident = f"support-{row_index}"
            engine.rule(ident, criteria, "log", ident)
            for ix, value in enumerate(row):
                engine.fact(f"{row_index}-{ix}", "acac_evidence",
                            f"row-{row_index}", f"atom-{ix}", value)
        supported = bool(engine.call("get_agenda", {})["agenda"])
    if supported:
        return report(validity="SUPPORTED")
    if all("expired" in row for row in states):
        return report(validity="STALE")
    return unsupported("Absent evidence does not prove expiry")


def historical(inputs):
    record = inputs["judgment"]
    if (record["claim"] != "effect_outcome" or record["outcome"] != "COMMITTED"
            or not record["receipt"] or not all(c["type"] == "authority_epoch" for c in inputs["changes"])):
        return unsupported("Only existing committed receipts under later authority changes are translated")
    return report(validity="HISTORICAL", receipt=record["receipt"])


def obligation_trace(inputs):
    declaration = inputs["declaration"]
    trigger = declaration["trigger"]
    proposed = trigger.removesuffix("_committed") + "_proposed"
    events = inputs["events"]
    if not trigger.endswith("_committed") or declaration["deadline_seconds"] < 0:
        return unsupported("Only committed triggers with nonnegative deadlines are translated")
    if any(event["type"] not in {trigger, proposed} for event in events):
        return unsupported("Portable model does not validate fulfillment evidence")
    if len({event["id"] for event in events}) != len(events):
        return unsupported("Duplicate event identifiers")
    committed = [event for event in events
                 if event["type"] == trigger and event["at"] <= inputs["as_of"]]
    overdue = any(event["at"] + declaration["deadline_seconds"] < inputs["as_of"]
                  for event in committed)
    if not committed:
        return unsupported("No duties in this bounded trace")
    verdict = "VIOLATED" if inputs["complete"] or overdue else "PENDING"
    return report(triggers=sorted(event["id"] for event in committed),
                  verdict=verdict, justification=[declaration["id"]])
