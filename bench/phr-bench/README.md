# phr-bench

A standalone benchmark runner for Phronesis. This branch restores only the
runner from db581ef6b54183f4179b436d3e783d16d543844c. It does not restore
the old pilot outputs or unrelated engine changes.

## Verify the runner

From this directory, use Rust and a pinned Phronesis executable on PATH:

    cargo test --locked --workspace

The verifier separates attempts by arm and rejects stale, partial, or
unsuccessful evaluator output instead of counting it as a result.

## Run a reviewed local suite

- [SWT-Bench Lite reference replay](suites/swt_local/MULTI.md): three
  pinned SymPy cases, no Docker. Uses an independently replayed reference
  test and a narrow Phronesis scope check, not generated tests or an
  official SWT-Bench score. The [original replay](suites/swt_local/README.md)
  separately demonstrates a missed partial fix.
- [KedgeSpec](suites/kedgespec/README.md): upstream scorer and fixtures
  from a pinned local checkout. Keep profile status and case status
  separate. CORE, PROJECTION, and REASONING are the qualified profiles.
- [Synthetic BTAE-inspired suite](suites/btae_synthetic/README.md):
  locally created controls and independent ground truth. Not a BTAE
  reproduction. Unsupported mechanisms remain visible.
- [Dataset intake](suites/test_quality_intake/README.md): verify local
  source and dataset identity. Intake alone does not produce scores.

Use separate directories for authoring and scoring. Do not pass gold
tests or fixes to the authoring arm. No model is used by the reference
suites; the live SWT-Bench comparison still needs an authenticated model
provider and an isolated way to run generated tests. Do not treat a
successful reference replay as measured Phronesis lift.
