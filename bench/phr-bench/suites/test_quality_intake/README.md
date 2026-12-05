# Benchmark intake: SWT-Bench Lite and TestGenEvalLite

The intake check verifies source and input identity; it does not run either
upstream evaluator, execute repository code, or call a model. Python 3.11+
and Git are enough for these checks. This adds no dependency to Rust phr-bench.

    python3 -m unittest -q test_inspect_assets
    python3 inspect_assets.py swt-bench-lite --harness /path/to/swt-bench --data /path/to/test.parquet
    python3 inspect_assets.py testgenevallite --harness /path/to/testgeneval

Use out-of-repository local copies. The SWT-Bench code is MIT; the public
author-linked test Parquet was staged for the local intake check without
redistributing its source-derived content. It supplies prompts and must not
be confused with the upstream evaluator input or scored as an evaluation.
The upstream documentation shows a SWE-bench Lite evaluation dataset; before
a live paired pilot, lock that evaluator input and exact task IDs as well.
Separate fields needed for verification from prompts.

TestGenEvalLite's source and dataset identity are pinned. The harness files
were downloaded for inspection; the dataset is not staged because its
applicable reuse terms were not independently established. This is not an
evaluator adapter or a scored run. The harness README indicates that most
code is CC BY-NC and third-party files may be subject to different terms.

Before running either suite, use an isolated Docker-capable executor,
review the selected inputs and licenses, pin image digests, establish a
no-effect baseline smoke test, and agree on a live-model budget. Keep these
source and data pins separate from score receipts.
