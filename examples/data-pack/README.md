# Local data pack experiment

**Shadow mode only.** Check a local training input or replay a candidate decision. No command here trains a model, installs policy into your project, changes release settings or sends data to a service. A successful check measures consistency against an example policy. It grants no authority to use a dataset or deploy an artifact.

## Replay the 17 acceptance cases

From the workspace root on a POSIX host, use Python 3.12 and Rust 1.90 or newer. Install the reader into a separate environment. Keep the output private and outside the repository. Dependency installation may contact registries. The checks use local files.

```sh
umask 077
work=$(mktemp -d)
example="$PWD/examples/data-pack"
export CARGO_TARGET_DIR="$work/build"
cargo build --locked -p phronesis-mcp --bin phr-mcp
cargo build --locked --manifest-path "$example/direct/Cargo.toml"
export PHR="$CARGO_TARGET_DIR/debug/phr-mcp"
export PHR_DIRECT="$CARGO_TARGET_DIR/debug/evidence-direct"
python3.12 -m venv "$work/env"
py="$work/env/bin/python"
"$py" -m pip install -r "$example/requirements.txt"
"$py" -B -m unittest discover -v -s "$example"
"$py" -B "$example/acceptance.py" --direct "$PHR_DIRECT" --out "$work/replay"
cat "$work/replay/summary.md"
```

The archive contains local synthetic inputs, a full report and a graph source for each case. [The original fixture](fixtures/acceptance-cases.json) supplies the baseline, mutations and independent assertions. [The producer](replay.py) creates bytes for the receipt subjects separately from the requested input. Historical group membership stays fixed. Only the test harness reads expected results for comparison.

Compare `valid-bundle` with `new-weights-old-green-eval`. Both have a recorded 0.95, above the illustrative 0.90 threshold. The second training receipt covers the new checkpoint. Its evaluation still names the old served bytes. Inspect `mcp.dependencies.results` for the edges named `requires_served_artifact` and `served_artifact`, then join `decision.reasons[].evidence` to `mcp.facts[].id`. Evaluate the new artifact. A description edit changes the manifest digest while preserving both data snapshots. A new training receipt can reuse an evaluation when served bytes and evaluation scope stay identical.

[compare.py](compare.py) is a separate CI comparison on the same normalized evidence. It reads the `evidence` member of a report and ignores the decision. Its exit codes are 0 for eligible and 1 for hold. It shares the collector, so agreements test the policy and cannot establish that the collector is correct. The negative tests exercise real metadata and byte failures separately.

## Prepare a local input

Start with independently grouped, reviewed files. Each nonempty UTF-8 CSV must have the exact header `id,source_group,text,approved_for_training`. Use one stable group for every related source or paraphrase. Keep IDs unique across splits. Use literal `True` only for approved training rows and `False` for every held-out row. The caller is responsible for constructing connected groups correctly. This example does not discover semantic duplicates.

```sh
"$py" -B "$example/prepare.py" \
  --name "Local review" --description "Reviewed examples with frozen groups" \
  --license-id "$TERMS_URI" --source "$SOURCE_FILE" --transform "$TRANSFORM_FILE" \
  --train "$TRAIN_CSV" --holdout "$HOLDOUT_CSV" --out "$work/request"
"$py" -B "$example/shadow.py" training "$work/request" \
  --direct "$PHR_DIRECT" --out "$work/first-check"
```

Supply your own file paths and terms URI. The source and transformation evidence are copied as opaque bytes. The first check should return **2** because `usage-request.json` leaves authority and review unset. An independent reviewer must establish rights, terms, purpose and record-level suitability. For a separately approved receipt, repeat preparation with a fresh output directory and `--authorization /path/to/usage.json`. A review record binds the source, transform, two resource digests, a terms identifier (`https://` or `urn:`), the training purpose, an explicit `authorized` boolean and a review reference. A self-asserted string can impersonate a reviewer here. Production use needs authenticated evidence.

Run `shadow.py training` on that new bundle. Only a positive decision includes `training_input`, which identifies the exact relative train path, row count, byte digest and snapshot digest. Verify the bytes again at read time before using them in any separate process. The consumer must independently ensure permission. Preserve the original holdout and keep its text unavailable to trainers. A `--review` mapping provides a read-only diagnostic for existing Croissant 1.0 or 1.1 CSV collections. It always withholds training eligibility.

## Inspect a candidate

```sh
"$py" -B "$example/shadow.py" promotion "$work/replay/valid-bundle/bundle" \
  --direct "$PHR_DIRECT" --out "$work/candidate-check"
"$py" -B "$example/compare.py" "$work/candidate-check/report.json"
```

Use the archived example as a file layout reference. The local training profile uses Croissant 1.1 with the reader's exact inline vocabulary, optional PROV namespace, `train` and `holdout` record sets, and SHA-256 over raw CSV bytes. Each split identity hashes the sorted-key compact UTF-8 JSON array `["csv-v1", role, byte_digest, sorted_unique_groups]`. This local identity format is defined by [local_files.py](local_files.py). It is separate from the Croissant standard.

| Input | Meaning |
|---|---|
| `candidate.json` | Requested `policy_revision` and optional `policy_sha256`. Omitting the latter requests a fresh evaluation under the installed policy. |
| `code.bin`, `config.bin`, `checkpoint.bin`, `served.bin` | Actual code snapshot, training configuration, checkpoint and served bytes. |
| `training.json` | Receipt ID, observer, environment, code and config digests, actual train snapshot and checkpoint digest. |
| `export-config.bin` and `export.json` | When served bytes differ, bind the transformation configuration, original checkpoint and exported subject with the configured observer. |
| `oracle.bin`, `scorer.bin`, `inference.bin` | Independent evaluation inputs. |
| `evaluation.json` and `results.json` | Bind the actual served subject, holdout snapshot, oracle, scorer, inference configuration and raw results digest. The one example metric uses a score in [0, 1] with up to six decimal places. |

The command writes a fresh `report.json` and `snapshot.lineage`. Exit 0 denotes shadow eligibility, 2 denotes a hold or invalid CLI syntax, and execution failures are nonzero. Require a newly produced report and a successful process. Never reuse a previous decision after an error. The demonstration threshold has no production meaning.

## Boundaries

- [manifest.py](manifest.py) uses the pinned [MLCommons reader](https://pypi.org/project/mlcroissant/1.1.1/) for metadata. Local validation checks exact columns, file mappings, declared hashes and supported semantics. The original manifest stays intact. Unknown top-level fields are listed. Unknown required semantics, external JSON-LD contexts, unsupported mappings and remote resource URLs fail. This is a limited [Croissant 1.1](https://docs.mlcommons.org/croissant/docs/croissant-spec-1.1.html) profile. The reader's internal context helpers are version-specific.
- Use trusted local directories. Relative bundle reads refuse symlinks and non-regular files. Limits include 512 KiB per JSON, 8 MiB per data file, 32 MiB combined non-model inputs, 50,000 rows per table, 512 source groups per split and 8 GiB per streamed model-side file. MCP installation, serving and the embedded check launch the selected binaries with an explicit minimal environment and private local HOME, XDG and temporary directories; caller credentials, custom PATH and host configuration variables are not inherited. This is environment isolation, not a filesystem or network sandbox. Use trusted binaries and a separate offline sandbox for untrusted submissions. Checking twice cannot prevent replacement after the check.
- [evidence.py](evidence.py) emits `dp_*` observations and dependency identities. [shadow.py](shadow.py) installs [the pack](pack/pack.json) into a disposable directory, checks inventory and graph freshness, compares asserted facts and uses actual fired constraints. The embedded [Rust check](direct/src/main.rs) uses the same rules and facts. [profile.json](profile.json), the rules, pack manifest and query determine the policy digest. The observer digest covers the adapter files, interpreter version and selected binaries.
- `snapshot.lineage` uses Python import syntax solely as parser input. A pack query emits native `pack_import` edges with a dependency role as the alias. The generated file is never executed. Graph freshness covers that projection. The external bundle must be re-read on each decision.
- Synthetic receipts and named observers are unsigned. The check cannot witness training, authenticate reviewers, prove that data were consumed, certify labels, verify runtime equivalence or replace an independent held-out evaluation. Keep all inputs and reports private.
