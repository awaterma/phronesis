# KedgeSpec portable benchmark

Runs the pinned [Apache-2.0 KedgeSpec](https://github.com/openkedge/kedgespec)
runner and vectors without altering fixtures or expected results. Supply a
local Git repository containing the revision in upstream.lock.json.
Use Python 3.12+; the CORE reference needs PyYAML >=6.0.1,<7 and
jsonschema >=4.22,<5. The Phronesis arm uses its locked executable. No
models, credentials, or live actions are used.

    python3 run_reference.py /path/to/kedgespec /new/path/reference.json
    python3 run_reference.py /path/to/kedgespec /new/path/phronesis.json --phronesis /path/to/locked/phr-mcp --profile PROJECTION --profile REASONING

To run the adapter's local controls, set the same pinned executable:

    PHR_MCP=/path/to/locked/phr-mcp python3 -m unittest -q test_adapter test_profiles

The default is CORE. To inventory the remaining portable vectors, repeat
`--profile` with LIFECYCLE, EFFECT, AGGREGATE and OBLIGATION as well. The
upstream scorer owns expected observations and checks profile dependencies.
It exits nonzero when a required vector is unsupported; the report still
records individual evidence. Its packaged reference adapter is CORE only.

- CORE translates Boolean authorization and pairwise preference using RETE.
- PROJECTION checks missing protected-effect coverage and sweeps a small
  Boolean snapshot domain to verify that adding an advisory tenet leaves
  authorization unchanged. It does not qualify live providers.
- REASONING checks offline evidence support (RETE), definite refusal, and
  read-only attribution of committed receipt inputs. It is not a ledger or
  verified cross-principal sharing implementation.
- OBLIGATION evaluates unfulfilled, already recorded finite traces only.
  Its own vectors can pass, but its EFFECT dependency is unsupported. Read
  the vector and profile statuses separately.
- LIFECYCLE, EFFECT and AGGREGATE still require qualified operational
  implementations; the adapter reports those vectors unsupported.
  [EFFECT.md](EFFECT.md) describes an experimental EFFECT boundary over a
  disposable provider. It is kept out of the qualified adapter.
  [EXPERIMENTAL.md](EXPERIMENTAL.md) does the same for LIFECYCLE and
  AGGREGATE over disposable local models.

The benchmark is language-neutral; no native language packs enter the
paper-policy arm. Keep preconfigured language packs in separate native-rules
coding workloads.
