"""Helpers shared by the experimental LIFECYCLE and AGGREGATE handlers.

Not used by the qualified adapter. Needs a Phronesis build with the
`observe_effect` tool.
"""
import hashlib
import json
from pathlib import Path
import sys


def symbol(value):
    """Hex-encode an identifier so no input value can read as a rule variable."""
    return "s-" + str(value).encode("utf-8").hex()


def unsymbol(value):
    return bytes.fromhex(value.removeprefix("s-")).decode("utf-8")


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":"))
                          .encode("utf-8")).hexdigest()


def configure(engine, observers):
    """Name the observer commands this session's Phronesis may run.

    `observers` maps an id to (script, target path). The caller of
    `observe_effect` later picks an id; it cannot supply a command.
    """
    state = Path(engine.root.name) / ".phronesis"
    state.mkdir(exist_ok=True)
    (state / "observers.json").write_text(json.dumps({"observers": [
        {"id": ident, "command": [sys.executable, "-B", str(script), str(target)]}
        for ident, (script, target) in observers.items()]}))


def observe(engine, observer, operation, binding):
    return engine.call("observe_effect", {"observer": observer, "operation": operation,
                                          "binding": binding})


def rules(engine, table):
    """Add rules, then fire once so the server's autosaved copy is in sync.

    Up to 0.42.1, `add_rule` autosaves and the next tool call reloads the
    file and re-adds every rule, losing matches for facts asserted in
    between. Firing once with no facts makes that reload happen first.
    Builds with the fix do not need this; it is harmless there.
    """
    for ident, conditions in table.items():
        engine.call("add_rule", {"id": ident, "priority": 0, "conditions": [
            {"predicate": "__script__", "args": [], "script": c[1]} if c[0] == "__script__"
            else {"predicate": c[0], "args": list(c[1:])} for c in conditions],
            "actions": [{"action_type": "log", "params": [ident]}]})
    engine.call("fire_rules", {})


def fired(engine):
    """Fire and return what fired, with guard errors and fact sources."""
    out = engine.call("fire_rules", {})
    return [{"rule": c["provenance"]["rule_id"], "bindings": c["provenance"].get("bindings", {}),
             "guard_error": c["payload"].get("guard_error"),
             "sources": sorted(set(c["provenance"].get("fact_sources", {}).values()))}
            for c in out["consequences"]]
