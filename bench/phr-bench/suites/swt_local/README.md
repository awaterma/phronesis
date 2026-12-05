# Local SWT-Bench reference calibration

This standard-library runner replays a reviewed SymPy case without Docker.
It is not the upstream evaluator and is not an agent-vs-agent comparison.
Use a clean Python 3.12 virtual environment with mpmath 1.3.0.

Obtain the public test-split row `sympy__sympy-14774` from the SWT-Bench Lite
dataset (eth-sri/SWT-bench_Lite_bm25_27k_zsb). Copy the decoded `patch` and
`test_patch` values verbatim to `implementation.diff` and `test_patch.diff`.
No patch content is distributed here. The runner verifies both hashes.
Provide a SymPy Git repository with commit
`8fc63c2d71752389a44367b8ef4aba8a91af6a45` present locally.

    python replay.py --repo /path/to/sympy --fixture /path/to/fixture > receipt.json

The runner reconstructs three fresh snapshots: buggy, known partial fix, and
upstream reference fix. They receive the exact same test patch. A mismatch,
timeout, unrecognized failure, or failed control exits without a score. The
inverse-secant assertion is a supplemental coverage check, not upstream gold.
No model, full regression suite, or production policy enforcement is tested.

This command accepts only the pinned, reviewed input. Do not use it to execute
unreviewed generated tests. Before a live A/B, provide an isolated local
process/VM executor and a matched agent configuration; report upstream score,
observed red-to-green receipts, and partial-fix discrimination separately.
