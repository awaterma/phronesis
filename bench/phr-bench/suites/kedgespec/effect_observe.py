#!/usr/bin/env python3
"""Observer command for Phronesis `observe_effect`: read one operation's outcome.

Usage: effect_observe.py TARGET_DB, with {"operation", "binding"} on stdin.
Opens the disposable target read-only. An unreadable target exits non-zero,
which Phronesis records as unavailable.
"""
import json
import sys

from effect_provider import Observer


def main():
    request = json.load(sys.stdin)
    # The boundary hex-encodes identifiers so none can read as a rule variable.
    operation = bytes.fromhex(request["operation"].removeprefix("s-")).decode("utf-8")
    outcome, receipt = Observer(sys.argv[1]).lookup_ref(operation, request["binding"])
    print(json.dumps({"outcome": outcome.lower(), "receipt": receipt}))


if __name__ == "__main__":
    main()
