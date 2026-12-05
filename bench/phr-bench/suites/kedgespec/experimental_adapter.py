#!/usr/bin/env python3
"""Experimental adapter: the qualified translations plus EFFECT, LIFECYCLE and AGGREGATE.

Kept apart from adapter.py so the qualified receipts stay reproducible. The
EFFECT, LIFECYCLE and AGGREGATE handlers act on disposable local models and
say so in their evidence. The flags build deliberately broken arms for the
sensitivity controls; a report produced with any flag is a control, never a
result.
"""
import argparse
import json
import sys

from adapter import evaluate
from aggregate import advance_clock, coordinate
from effect import bind_operation, reconcile_effect
from lifecycle import apply_plan, authorize_current, observe_adoption
from profiles import compare_projection, historical, obligation_trace, project, refusal, support
from profiles import unsupported

ABLATIONS = ("binding", "replay", "trust-record", "proposal-authority", "no-cas", "no-budget",
             "release-on-expiry")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ablate", action="append", choices=ABLATIONS, default=[])
    parser.add_argument("--broken-provider", action="store_true")
    args = parser.parse_args()
    request = json.load(sys.stdin)
    if request["protocol"] != "acac-conformance/1":
        raise ValueError("unsupported protocol")
    inputs = request["input"]
    ablate = frozenset(args.ablate)
    effect = {"ablate": ablate & {"binding", "replay"}, "idempotent": not args.broken_provider}
    handlers = {
        ("CORE", "snapshot"): evaluate,
        ("PROJECTION", "project"): project,
        ("PROJECTION", "compare_projection"): lambda case: compare_projection(case, evaluate),
        ("REASONING", "reuse"): refusal,
        ("REASONING", "support"): support,
        ("REASONING", "historical"): historical,
        ("OBLIGATION", "trace"): obligation_trace,
        ("EFFECT", "bind_operation"): lambda case: bind_operation(case, **effect),
        ("EFFECT", "reconcile_effect"): lambda case: reconcile_effect(case, **effect),
        ("LIFECYCLE", "apply_plan"): lambda case: apply_plan(case, ablate),
        ("LIFECYCLE", "observe_adoption"): lambda case: observe_adoption(case, ablate),
        ("LIFECYCLE", "authorize_current"): lambda case: authorize_current(case, ablate),
        ("AGGREGATE", "coordinate"): lambda case: coordinate(case, ablate),
        ("AGGREGATE", "advance_clock"): lambda case: advance_clock(case, ablate),
    }
    handler = handlers.get((request["profile"], inputs["scenario"]))
    result = handler(inputs) if handler else unsupported("Outside the experimental adapter")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
