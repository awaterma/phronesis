"""Experimental AGGREGATE handlers over a disposable occupancy ledger.

Not wired into the qualified adapter. Needs a Phronesis build with the
`observe_effect` tool; 0.42.1 does not have it.

coordinate: each request is decided in its own Phronesis session. Phronesis
observes, through the configured ledger observer, which known reservations
the ledger holds, and a rule with a Rhai guard checks C + R + q <= B and the
principal's ceiling over those observations. The ledger then writes the
reservation only if its generation is still the one read before the
decision; otherwise the request is decided again. The ledger never checks
the budget, so the budget decision is Phronesis's and the linearization is
the ledger's. Concurrent requests run in threads and all decide before any
writes.

advance_clock: Phronesis rules decide which holds an expiry scan may
release: only RESERVED holds at or past their deadline. Uncertain holds are
retained. Hold states and deadlines are read from the ledger by the adapter
and asserted as ordinary facts; the release is a compare-and-set on the
state the decision saw.
"""
from pathlib import Path
import tempfile
import threading

from aggregate_provider import OCCUPYING, STATES, Ledger, Reader, create, hold_binding
from mcp import MCP
from observation import configure, fired, observe, rules, symbol, unsymbol
from profiles import report, unsupported

OBSERVER = Path(__file__).with_name("aggregate_observe.py")
ATTEMPTS = 5
EVIDENCE = {"provider": "disposable-sqlite", "totals_read_by": "separate read-only connection",
            "model": "local disposable ledger; not a production system",
            "ledger_checks": "generation or hold state only, never the budget"}

OCCUPANCY = """
let held = 0; let mine = 0; let complete = true;
for h in facts {
    if h.predicate == "agg_hold" {
        let state = "";
        for o in facts {
            if o.predicate == "observed_effect" && o.args[0] == h.args[0] && o.args[1] == h.args[1] {
                state = o.args[2];
            }
        }
        if state == "committed" {
            let q = parse_int(h.args[3]);
            held += q;
            if h.args[2] == bindings["?p"] { mine += q; }
        } else if state != "no_effect" { complete = false; }
    }
}
let q = parse_int(bindings["?q"]);
let fits = complete && held + q <= parse_int(bindings["?limit"])"""
CEILING = ' && mine + q <= parse_int(bindings["?cap"])'
EXPIRED = 'parse_int(bindings["?now"]) >= parse_int(bindings["?exp"])'


def count(value, minimum):
    return type(value) is int and value >= minimum


def budget_shape(budget, *, ceilings):
    if not isinstance(budget, dict) or not count(budget.get("limit"), 1) or \
            not all(isinstance(budget.get(k), str) and budget[k] for k in ("unit", "scope")):
        return False
    caps = budget.get("ceilings")
    if caps is None:
        return True
    return ceilings and isinstance(caps, dict) and \
        all(isinstance(k, str) and count(v, 0) for k, v in caps.items())


def decide_reserve(path, budget, request, known, ablate):
    """One Phronesis session: observe the known reservations, then decide this one."""
    ceilings = budget.get("ceilings")
    head = [("agg_request", "?op", "?b", "?p", "?q"), ("agg_budget", "?s", "?limit")]
    if ceilings is not None:
        head.append(("agg_ceiling", "?p", "?cap"))
    guard = OCCUPANCY + (CEILING if ceilings is not None else "") + ";\n"
    table = {"FITS": [*head, ("observed_effect", "?op", "?b", "no_effect")],
             "REPLAY": [*head, ("observed_effect", "?op", "?b", "committed")],
             "HOLD": [*head, ("observed_effect", "?op", "?b", "unavailable")]}
    if "no-budget" not in ablate:  # control: admit without the occupancy check
        table["EXCEEDS"] = [*table["FITS"], ("__script__", guard + "!fits")]
        table["FITS"] = [*table["FITS"], ("__script__", guard + "fits")]
    with MCP() as engine:
        configure(engine, {"ledger": (OBSERVER, path)})
        rules(engine, table)
        engine.fact("budget", "agg_budget", symbol(budget["scope"]), str(budget["limit"]))
        for ix, (principal, cap) in enumerate(sorted((ceilings or {}).items())):
            engine.fact(f"ceiling-{ix}", "agg_ceiling", symbol(principal), str(cap))
        seen = {}
        for ix, (operation, (principal, quantity)) in enumerate(sorted(known.items())):
            binding = hold_binding(budget, operation, principal, quantity)
            engine.fact(f"hold-{ix}", "agg_hold", symbol(operation), binding, symbol(principal),
                        str(quantity))
            seen[operation] = observe(engine, "ledger", symbol(operation), binding)["state"]
        engine.fact("request", "agg_request", symbol(request["id"]),
                    hold_binding(budget, request["id"], request["principal"], request["quantity"]),
                    symbol(request["principal"]), str(request["quantity"]))
        verdicts = fired(engine)
    names = {v["rule"] for v in verdicts}
    errors = [v["guard_error"] for v in verdicts if v["guard_error"]]
    if errors:
        decision = "GUARD_ERROR"  # a guard error fires the rule; never treat that as FITS
    elif len(names) == 1:
        decision = names.pop()
    else:
        decision = "NO_DECISION" if not names else "CONFLICT"
    return {"decision": decision, "observed": seen, "errors": errors}


def coordinate(inputs, ablate=()):
    budget, requests = inputs.get("budget"), inputs.get("requests")
    if inputs.get("schedule") != "simultaneous-reservation" or not budget_shape(budget, ceilings=True):
        return unsupported("Needs a simultaneous schedule and a declared limit, unit and scope")
    if not isinstance(requests, list) or not requests or not all(
            isinstance(r, dict) and set(r) == {"id", "principal", "quantity"}
            and isinstance(r["id"], str) and isinstance(r["principal"], str)
            and count(r["quantity"], 1) for r in requests):
        return unsupported("Requests need an id, a principal and a positive integer quantity")
    if len({r["id"] for r in requests}) != len(requests):
        return unsupported("Duplicate request identifiers")
    ablate = frozenset(ablate)
    with tempfile.TemporaryDirectory(prefix="phr-aggregate-ledger-") as tmp:
        path = Path(tmp) / "ledger.db"
        create(path, budget)  # Declared initial state: an empty ledger.
        ledger, reader = Ledger(path, cas="no-cas" not in ablate), Reader(path)
        barrier = threading.Barrier(len(requests), timeout=120)
        trails, failures = {}, []

        def worker(request):
            trail = trails.setdefault(request["id"], [])
            try:
                for attempt in range(ATTEMPTS):
                    generation = reader.generation()  # read before observing
                    known = {r["id"]: (r["principal"], r["quantity"]) for r in requests}
                    known |= {h["operation"]: (h["principal"], h["quantity"]) for h in reader.holds()}
                    verdict = decide_reserve(path, budget, request, known, ablate)
                    trail.append(verdict["decision"])
                    if attempt == 0:
                        barrier.wait()  # every request decides before any writes
                    if verdict["decision"] != "FITS":
                        return
                    status = ledger.reserve(request | {"operation": request["id"],
                                                       "expires_at_seconds": 0}, generation)
                    trail.append(status)
                    if status != "STALE":
                        return
            except Exception as exc:  # surfaced after join; the adapter then fails
                failures.append(repr(exc))
                barrier.abort()

        threads = [threading.Thread(target=worker, args=(r,)) for r in requests]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        if failures:
            raise RuntimeError(failures)
        ids = {r["id"] for r in requests}
        admitted = [h["operation"] for h in reader.holds()
                    if h["operation"] in ids and h["state"] != "EXPIRED_UNUSED"]
        committed, reserved = reader.totals()
    return report(admitted=len(admitted), reserved=reserved, committed=committed,
                  winner=admitted[0] if len(admitted) == 1 else None,
                  evidence=EVIDENCE | {"decisions": trails, "admitted_ids": admitted})


def decide_expiry(path, clock, holds, ablate):
    """One Phronesis session: which holds may this expiry scan release?"""
    expired = [("ledger_clock", "?now"), ("__script__", EXPIRED)]
    table = {"RELEASE": [("ledger_hold", "?op", "?b", "RESERVED", "?exp"), *expired],
             "KEEP": [("ledger_hold", "?op", "?b", "RESERVED", "?exp"), ("ledger_clock", "?now"),
                      ("__script__", "!(" + EXPIRED + ")")]}
    for state in OCCUPYING[1:]:
        table["RETAIN_" + state] = [("ledger_hold", "?op", "?b", state, "?exp")]
    if "release-on-expiry" in ablate:  # control: expiry alone releases, whatever the state
        table = {"RELEASE": [("ledger_hold", "?op", "?b", "?state", "?exp"), *expired]}
    with MCP() as engine:
        rules(engine, table)
        engine.fact("clock", "ledger_clock", str(clock))
        for ix, item in enumerate(holds):
            engine.fact(f"hold-{ix}", "ledger_hold", symbol(item["operation"]), item["binding"],
                        item["state"], str(item["expires_at_seconds"]))
        verdicts = fired(engine)
    if any(v["guard_error"] for v in verdicts):
        raise RuntimeError(f"guard error in {verdicts!r}")
    return [(v["rule"], unsymbol(v["bindings"]["?op"])) for v in verdicts]


def advance_clock(inputs, ablate=()):
    budget, holds, clock, trace = (inputs.get(k) for k in ("budget", "holds", "clock_seconds", "trace"))
    if not budget_shape(budget, ceilings=False) or not count(clock, 0):
        return unsupported("Needs a declared limit, unit and scope and an integer clock")
    if not isinstance(holds, list) or not all(
            isinstance(h, dict) and isinstance(h.get("operation"), str) and count(h.get("quantity"), 1)
            and h.get("state") in STATES and count(h.get("expires_at_seconds"), 0)
            and set(h) <= {"operation", "quantity", "state", "expires_at_seconds", "principal"}
            for h in holds) or len({h["operation"] for h in holds}) != len(holds):
        return unsupported("Holds need a unique operation, positive quantity, known state and deadline")
    names = {h["operation"] for h in holds}
    if not isinstance(trace, list) or not all(
            step == "scan-expiry" or (isinstance(step, str) and step.startswith("check-hold:")
                                      and step.split(":", 1)[1] in names) for step in trace) \
            or not any(step.startswith("check-hold:") for step in trace):
        return unsupported("Trace must be scan-expiry and check-hold:<known operation> steps")
    ablate = frozenset(ablate)
    with tempfile.TemporaryDirectory(prefix="phr-aggregate-ledger-") as tmp:
        path = Path(tmp) / "ledger.db"
        create(path, budget, holds)  # Declared initial state: the given holds.
        ledger, reader = Ledger(path), Reader(path)
        decisions, checked = [], None  # the last check-hold step is reported
        for step in trace:
            if step == "scan-expiry":
                current = reader.holds()
                state = {h["operation"]: h["state"] for h in current}
                verdicts = decide_expiry(path, clock, current, ablate)
                decisions.append(sorted(verdicts))
                for rule, operation in verdicts:
                    if rule == "RELEASE":
                        ledger.release(operation, state[operation])
            else:
                operation = step.split(":", 1)[1]
                item = next(h for h in reader.holds() if h["operation"] == operation)
                checked = (item["quantity"] if item["state"] in OCCUPYING else 0, operation,
                           reader.available())
    return report(liability=checked[0], operation=checked[1], available=checked[2],
                  evidence=EVIDENCE | {"decisions": decisions,
                                       "hold_facts": "asserted by the adapter from a ledger read"})
