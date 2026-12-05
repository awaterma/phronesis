#!/usr/bin/env python3
"""Observer command for Phronesis `observe_effect`: does the ledger hold this reservation?

Usage: aggregate_observe.py LEDGER_DB, with {"operation", "binding"} on stdin.
Opens the disposable ledger read-only; an unreadable ledger exits non-zero,
which Phronesis records as unavailable.
"""
import json
import sys

from aggregate_provider import Reader
from observation import unsymbol


def main():
    request = json.load(sys.stdin)
    outcome, receipt = Reader(sys.argv[1]).lookup_ref(unsymbol(request["operation"]),
                                                       request["binding"])
    print(json.dumps({"outcome": outcome.lower(), "receipt": receipt}))


if __name__ == "__main__":
    main()
