#!/usr/bin/env python3
"""Experimental adapter: the qualified CORE translation plus the EFFECT boundary.

Kept apart from adapter.py so the qualified receipts stay reproducible. The
flags build deliberately broken arms for the sensitivity controls; a report
produced with either flag is a control, never a result.
"""
import argparse
import json
import sys

from adapter import evaluate
from effect import bind_operation, reconcile_effect
from profiles import unsupported


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ablate", action="append", choices=("binding", "replay"), default=[])
    parser.add_argument("--broken-provider", action="store_true")
    args = parser.parse_args()
    request = json.load(sys.stdin)
    if request["protocol"] != "acac-conformance/1":
        raise ValueError("unsupported protocol")
    inputs = request["input"]
    options = {"ablate": args.ablate, "idempotent": not args.broken_provider}
    handlers = {
        ("CORE", "snapshot"): evaluate,
        ("EFFECT", "bind_operation"): lambda case: bind_operation(case, **options),
        ("EFFECT", "reconcile_effect"): lambda case: reconcile_effect(case, **options),
    }
    handler = handlers.get((request["profile"], inputs["scenario"]))
    result = handler(inputs) if handler else unsupported("Outside the experimental EFFECT adapter")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
