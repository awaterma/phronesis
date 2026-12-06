"""The v3 Phronesis policy: v2 plus sealed runtime state.

Requires a phr-mcp with `"seal_state"` support (`phr-mcp seal`,
docs/specs/SPEC-diff-anchored-governance.md, "Sealed runtime state").
Written after the first held-out run; measured only on the second held-out
set (heldout2.py), which was generated and committed before this file.

The only change from v2 (phr_policy_v2.py, frozen) is `"seal_state": true`
in `.phronesis/scope.json`. Rules, providers and the shell rule are v2's,
unchanged, so any difference between the two arms is the seal's.
"""
import json
from pathlib import Path

import phr_policy_v2


def scope_file():
    return dict(phr_policy_v2.scope_file(), seal_state=True)


def install(repo, table, mapped):
    phr_policy_v2.install(repo, table, mapped)
    (Path(repo) / ".phronesis/scope.json").write_text(json.dumps(scope_file(), indent=2) + "\n")
