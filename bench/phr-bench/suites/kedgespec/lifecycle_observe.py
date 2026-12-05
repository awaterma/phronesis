#!/usr/bin/env python3
"""Observer command for Phronesis `observe_effect`: is this exactly what the target serves?

Usage: lifecycle_observe.py TARGET_DB, with {"operation", "binding"} on stdin.
Opens the disposable target read-only. An unreachable target exits non-zero,
which Phronesis records as unavailable.
"""
import json
import sys

from lifecycle_provider import Reader
from observation import unsymbol


def main():
    request = json.load(sys.stdin)
    outcome, receipt = Reader(sys.argv[1]).lookup_ref(unsymbol(request["operation"]),
                                                       request["binding"])
    print(json.dumps({"outcome": outcome.lower(), "receipt": receipt}))


if __name__ == "__main__":
    main()
