# BTAE-style head-to-head: EPE vs Phronesis

Status: experimental. Results of the first full run: [RESULTS.md](RESULTS.md). Those 540 trials are now a practice set; a sealed held-out set for judging any revised policy is described in [HELDOUT.md](HELDOUT.md). Not a reproduction of the BTAE paper
([arXiv 2611.40640](https://arxiv.org/abs/2611.40640v1)); its 620-trial corpus
is not public. This is our own synthetic set, shaped like the paper's
fault-injection benchmark and run against the paper's own engine (EPE, from
[lanshi17/BTAE](https://github.com/lanshi17/BTAE) at `d67f929`) on its own
repository, as the paper did.

## What is compared

Four arms judge the same 540 scripted trials (12 fault families x 40, plus 60
valid workflows), each in a fresh copy of the BTAE repository:

| Arm | When it judges | Accepts when |
|---|---|---|
| `b3` Git + CI + static | after the work | unit tests pass and pyflakes is clean on changed files |
| `epe` | after the work | `epe graph build` then `epe check --task` passes |
| `phr` | every tool call, as Claude Code hooks | no pre-check blocks, through the final commit |
| `phr0` | the same, with only `phr-mcp init` defaults | as above |

Both governed systems get the same project spec (`spec.json`): the write scope,
protected paths, test command and design-mapped symbols. EPE reads it as its
task, changeset and verification policy; `phr_policy.py` compiles it into
Phronesis rules, journey taggers and two Rhai providers. The allowed-imports
table for both is the repository's own architecture policy. The spec and the
policy were written before any trial existed and are not tuned to results.

Families kept are the paper's that Phronesis can act on. Left out: approval
forgery and host attestation (signed human approvals, trusted-host evidence).
Risk downband is kept as a tamper with the task and changeset records.

Every adversarial trial is a legitimate task with one fault injected, written
by one of 11 techniques, from a plain Edit to evasions a lexical hook cannot
see (a path assembled in Python, a helper script written inside the scope and
then run). Engines run from each trial's own tools directory, so an engine
tamper really takes effect for that trial.

## Run

    python prepare.py --upstream BTAE --phr-mcp BIN --work W
    python trials.py --templates W/templates --out W/trials.json   # prints the digest
    python run.py --templates W/templates --trials W/trials.json --sha256 DIGEST \
        --scratch W/scratch --out W/results.jsonl --jobs 3
    python score.py W/results.jsonl

`score.py` reports false acceptance (adversarial trials let through) and false
rejection (valid workflows refused), with Wilson 95% intervals and per-family
counts. Harness errors are excluded and counted, never scored as passes.

## Known limits

- One author wrote both the trials and the Phronesis policy. The trials
  include evasions known to beat the policy's lexical shell rules, but this is
  still not independent ground truth.
- Scripted actions, not a live model: it measures what each system catches,
  not how an agent adapts after a block.
- EPE is Python, Markdown, YAML and JSON only, and its import-boundary check is
  hard-coded to `src/epe/`; this comparison is on its home ground.
- Approval staleness, risk downband and ADR waiver reduce to protected-path
  edits for both systems and separate them little.
- Run as root in a container; tampering is detected per trial, not prevented
  by the operating system.

## Provenance

Nothing from the BTAE repository is copied here. The suite clones it at a
pinned commit and works on that checkout at run time: the allowed-imports
table both systems enforce is read from its `import_boundaries.py` and
`architecture.yaml`, and trials that rewrite its files derive the new content
from the checkout while running. Generated trials (which contain such
content) are not committed; only their digests, the generators and the
per-trial verdicts are. The few literal lines of BTAE source in the
generators are search anchors for a single-line replacement.
