# Multi-case local SWT-Bench rehearsal
These three Python cases are selected from the pinned public SWT-Bench Lite
test parquet. This is a reference replay and Phronesis pre-check exercise;
it is not the upstream Docker score, full regression suite, or model A/B.
SymPy #20590 is the upstream quickstart case. We examined all three gold
patches while bringing up the runner, so treat them as calibration.

Dependencies: Python 3.12 (verified 3.12.16), mpmath 1.3.0, NumPy 2.3.5,
SciPy 1.17.0, Git and pyarrow 21.0.0 (for input extraction only).
The verified platform was x86_64 Linux. The release binary digest in
multi_replay.py is for the verified Phronesis 0.42.1 Linux release.

Download the pinned SWT-Bench Lite test parquet from the upstream
eth-sri/SWT-bench_Lite_bm25_27k_zsb repository at the revision in
multi.lock.json; its bytes must match the hash. Then:

    python multi_intake.py /path/to/test.parquet /path/to/inputs
    # Save each printed official codeload archive to its indicated path.
    python multi_replay.py --inputs /path/to/inputs --phronesis /path/to/phr-mcp

The scorer accepts only the three reviewed source archives and patches by
SHA-256. The test proposal passes through Phronesis; a negative control
must prove the configured production file cannot be written through the
checked hook. A fresh scorer replays the exported test content against
the buggy and fixed snapshots; unrelated errors do not count as red.
One unchanged named control runs on each side. The rendering case raises
the expected target-specific TypeError before the fix, rather than a
plain assertion error. No real model action, general path confinement,
full suite result, or paid call is implied. The report is fail-closed.
Do not run arbitrary generated tests using this reference harness.
