---
title: "SPEC: Unified test evidence for functions"
status: shipped
---

# SPEC: Unified test evidence for functions

> **Lifecycle status: shipped** — reconciled against this branch on 2026-12-27. The [graph](../../crates/phronesis-graph/src/derive.rs) and [coverage region map](../../crates/phronesis-coverage/src/region_map.rs) feed the [shared resolver](../../crates/phronesis-mcp/src/test_evidence.rs). The [CLI](../../crates/phronesis-mcp/src/cli/graph.rs), [MCP tool](../../crates/phronesis-mcp/src/server/graph.rs) and [structural starters](../../crates/phronesis-mcp/src/init/rules_other.rs) use it. See the [Rust module tests](../../crates/phronesis-graph/src/sync/rust_modules_tests.rs), [public query tests](../../crates/phronesis-mcp/tests/test_evidence_cli.rs), [hook tests](../../crates/phronesis-mcp/src/graph/tests.rs) and [audit tests](../../crates/phronesis-mcp/src/graph_audit.rs). This status describes the implementation. No release tag is claimed.

## Problem and goal

A developer investigating a risky function needs to know which tests might reach it, which ones actually ran it, and what Phronesis could check. A test can reach a function through a helper, an executable, an HTTP request or a script callback. A missing direct link answers only the first step in that investigation.

In a local Rust workspace measurement based on `22a69d19` with the attribution fixes applied, 2,136 production-classified identities lacked a direct link. Of those, 1,997 executed under LLVM instrumentation, 131 matched zero entries and eight could not be matched. The workspace run accounted for 1,991 of the hits and a separate `embedding-host` run added six. All 22 risky-call warning targets ran in isolated tests. Eleven had indirect paths, eight lacked a static path and three were test helpers. These figures describe that checkout only. Aggregate execution cannot identify a test, and a line hit cannot prove that an error case was asserted.

Provide a shared explanation for a single canonical function and a more precise warning for production functions. Preserve existing direct-only queries. Never convert a test launch, a guessed name or a historical hit into proof of execution.

## 1. Evidence semantics

| Kind | Supporting data | What it establishes |
|---|---|---|
| `direct` | `tested_by(fn, test)` | The extractor attributed a call directly to the function. |
| `static_reach` | `test_reaches(test, fn)` | The graph contains a resolved path, which may include a direct call. |
| `binary_reach` | `test_reaches(test, main)` joined to `bin_reaches(main, fn)` | A test can launch a binary whose static closure includes the function. The invoked subcommand can be unknown. |
| `observed` | A verified, current per-test hit for a uniquely matched region | The recorded test executed the region. Preserve the exact revision and region IDs. |

Report each distinct kind independently. A single test can supply several kinds. When the Rust extractor identifies an ordinary test helper, keep its raw `tested_by` links for compatibility. The `rust_test_helper(helper_id)` marker excludes the helper as an independent test origin in this view and in static [test selection](../../crates/phronesis-coverage/src/select.rs). Retain the path through it from a real test. No kind proves assertion quality, panic-path coverage or the absence of unrecorded tests. Do not run tests as a side effect of a query.

## 2. Static graph and Rust attribution

Use the existing edges in [derive.rs](../../crates/phronesis-graph/src/derive.rs) and [query.rs](../../crates/phronesis-graph/src/query.rs) as the source of truth. This revision supersedes the draft’s duplicate serialized `test_evidence_static` relation. Project direct and reach rows when needed. Source changes retract evidence through the normal rebuild and on-save paths. The graph remains revision independent.

For one function, find its matching binary mains, then the tests reaching those mains. For rules, collect the set of reached mains once and mark the functions in their closures. Never materialize, serialize or hydrate the repository-wide cross product. Deduplicate by canonical identity. Bound rule-side work by graph edges and coverage records, including on high-fan-out CLI projects.

### Rust classification and resolution

- Propagate a definite `#[cfg(test)] mod name;` through external Rust modules, including children. Keep helpers out of production warnings. Preserve genuine test calls and distinguish ordinary helpers from test entry points. Avoid guessing from a filename, ambiguous module path or mixed production/test inclusion. Recompute when a declaration is removed or a file is moved.
- Resolve binary-local module calls such as `mod cli; cli::run().await` across the binary and package namespaces only with unambiguous declaration and target evidence. Respect import, shadowing, nested-module and package boundaries. A binary launch must never give every reachable function a direct test link.
- Invalidate caches when extraction semantics change. A format 27 graph can report a fresh index after the first save of a test-only module while leaving its children in production. Require format 28 and request a rebuild for older indexes.
- Verify incremental and clean rebuilds agree. Exercise first saves of both conventional and `#[path]` modules, ignored files and equivalent relative paths. If the file or ignore rules change before the write, reject a mismatched cached graph as stale. When a Rust module declaration changes, use the saved buffer to recompute which children it includes under a test gate, even if the editor writes to disk later. Honor ignored files and remove obsolete links. A graph that differs from disk must report drift until the file contents agree. Retain the existing import-shadowing and generic-call regressions.

## 3. Revision-bound observations

Keep the [coverage store](../../crates/phronesis-coverage/src/store.rs) separate. Follow the current-revision requirement in [SPEC-coverage-evidence](SPEC-coverage-evidence.md). Validate integrity and compare with the project HEAD. Exclude records marked `+unverified`, even when the store itself passes its integrity check. When `--allow-dirty` overrides a tracked-file mismatch, apply this marker to Rust collection and LCOV or JaCoCo directory imports. It must survive restoring the files. Passing the option on a clean checkout has no effect on its own. A hit cannot credit a changed source file whose contents no longer match the recorded revision. Unknown revisions, ambiguous matches, unreadable sources and unavailable stores contribute no hits. Scope freshness checks so unrelated working tree changes do not discard good evidence.

Match an exact repository-relative file and an unambiguous enclosing item from the coverage region map. Match a branch to its enclosing function before the branch anchor and ordinal. For Rust trait methods, derive both identities from the parsed source. Keep trait qualification in the coverage region and reject collisions on the graph identity, even when only one of those sites received a hit. The [Rust collector](../../crates/phronesis-coverage/src/collect.rs) recognizes nested generic arguments in LLVM symbols. Require a positive count at a matching source site. For a named Rust async function, constructing the future is insufficient. Accept a compiler-generated body only when its symbol and exact source location unambiguously identify the async body and that body has a positive execution count. Exclude ordinary closures, nested closures, unpolled futures and mismatched locations. Reject coarse `file:` IDs, malformed or legacy unqualified IDs, conflicting qualifiers and collisions. Preserve the original IDs and group sorted unique regions by test. Use the same check for CLI, MCP and rules. Missing, stale, busy, corrupt and unavailable stores are distinguishable from a successful lookup with zero hits. Never load raw coverage lines as trusted evidence.

Check the LLVM file index as well as the symbol, receiver and source range. Withhold ambiguous matches. A dropped future must give no execution credit to a different method sharing its name and line.

When a Rust collection includes an async body hit, mark the complete batch with `cargo-llvm-cov+body-v1`. Within the `cargo-llvm-cov` tool family, accept only that exact marker for observations of an async function or its branches. A dirty override still adds `+unverified` and disqualifies the hits. Test an upgrade against a retained older store at the same HEAD. An ordinary function must retain its observation while the previous async hits lose credit. After recollection, a polled body must regain credit and a dropped future must remain unobserved.

Pass normalized Rust collection records directly through the store importer. Keep the validation, revision and integrity requirements. Generated records can exceed the 5 MiB external JSONL input limit. Keep that limit for file imports and leave any existing scratch export untouched.

Resolve Go sites through the active project pack. Compare the complete encoded Go item identity, including any receiver. Map Lua module members using the graph's qualified names. When several declarations have one graph ID, retain the distinction in the coverage store and withhold observed rows for that ID. Include overloads and ordinals in collision checks even if only one declaration has a hit.

An observed row includes the exact revision and matching regions.

```json
{"test":"rust:phronesis-mcp#test:hook_integration::test_name",
 "kind":"observed",
 "revision":"<40-hex HEAD sha>",
 "regions":["fn:crates/phronesis-mcp/src/hook.rs::check"]}
```

Only current verified records appear here. A stale row must never be emitted with `kind: observed`.

## 4. Query interfaces

### 4.1 CLI

```text
phr-mcp graph evidence <fn> [--path <project-root>] [--json]
```

`<fn>` is the exact canonical function identity. The default path is `.`. The command checks graph freshness using the existing graph status rules. Report a stale or outdated graph explicitly. The graph establishes the function identity. If it cannot be trusted, return no rows, even when coverage exists.

Human-readable output has a function header and one row per `(test, kind)` pair. It displays the graph and coverage statuses, the revision of a loaded coverage store and the region IDs of observed rows. A corrupt store gets a short validation message. An empty result explicitly reports that the available sources supplied no evidence rows. The CLI exit codes below apply to both display formats.

### 4.2 JSON contract

With `--json`, the CLI emits one versioned object. The following example illustrates the four row shapes.

```json
{
  "schema_version": 1,
  "function": "rust:phronesis::network::ReteNetwork::fire_all_consequences",
  "function_status": "known",
  "graph": {"status": "current"},
  "coverage": {"status": "current", "revision": "<40-hex>"},
  "evidence": [
    {"test": "rust:phronesis#test:network::fires", "kind": "direct"},
    {"test": "rust:phronesis#test:network::fires", "kind": "static_reach"},
    {"test": "rust:phronesis#test:network::fires", "kind": "observed",
     "revision": "<40-hex>", "regions": ["fn:crates/phronesis/src/network.rs::ReteNetwork::fire_all_consequences"]},
    {"test": "rust:phronesis-mcp#test:cli::runs", "kind": "binary_reach"}
  ]
}
```

`graph.status` is `current`, `stale`, `outdated`, or `unavailable`. `coverage.status` is `current`, `stale`, `missing`, `busy`, `corrupt`, or `unavailable`. The field `revision` is present only for a verified loaded store. Include `function_status: "known"|"unknown"`. An untrusted graph yields `unknown` and takes precedence for exit status. An unknown function on a current graph has empty evidence and CLI exit 4. Stale/outdated/unavailable graph has no static rows and CLI exit 2. Coverage problems are partial results with exit 0. JSON/MCP return status objects in every case. Each evidence object has required `test` and `kind`. `revision` and `regions` are required for `observed` and forbidden for static kinds. The list is sorted by `test`, then kind order `direct`, `static_reach`, `binary_reach`, `observed`, then region list. Empty evidence is `[]`, never `null`.

### 4.3 MCP tool

Expose a read-only MCP tool named `get_test_evidence` in [server/mod.rs](../../crates/phronesis-mcp/src/server/mod.rs), with query/formatting logic factored into a host module shared with the CLI. Input is `{ "function": "<canonical function identity>" }`. Return the same schema-version-1 object as CLI JSON. It must report stale/unavailable source states instead of silently mixing them with current evidence. It does not mutate graph or coverage stores.

## 5. Rules and compatibility

Keep `no_direct_test(fn)` available with identical behavior over the same base edges. Derive the host fact `no_test_evidence(fn)` only when demanded by a rule, in both hooks and whole-tree audit. Reserve the name against provider injection. Never persist it. The predicate is unary. In a file-scoped rule, bind `?file` with `edited_file` and join `defines_fn(?file, ?func)` to `no_test_evidence(?func)`. Start with the same production definitions used by `no_direct_test`, then remove functions with direct, static, binary or current observed evidence. Do not start from the output of `no_direct_test`. The legacy relation accepts helper-origin edges. Emit at most one fact per remaining function. A missing, stale, outdated, busy or damaged graph cannot establish absence. A coverage problem cannot conceal missing static evidence. Explain that the warning concerns the evidence available.

For hook evaluation, limit the search to callers of the relevant APIs only if every consumer requires a positive `calls_api` condition with a literal API and the same function variable. Take the union of all such APIs across rule alternatives. Fall back to the full projection for an unrestricted consumer, an uncertain join or a script. Results must agree with the audit for the same inputs and conditions.

Use the new fact in the Rust and TypeScript structural risky-call starters. Preserve their rule IDs, scope, severity and API checks. The message should identify the function, suggest checking the risky case and point to the evidence query. Preserve customized rules and [document how to opt in or retain direct-only checks](../reference/TEST-EVIDENCE.md#updating-structural-warnings). Do not overwrite live project configuration.

## Implementation plan

| Step | Deliverable and dependency | Acceptance checkpoint |
|---|---|---|
| A. Rust graph | Correct parent-gated test classification and binary module resolution in the graph crate. Start from the attribution fixes. | Positive and counterexample fixtures, deletion, incremental parity and selection of runnable tests through helpers. Check the Java test helpers and CLI path on this repository. |
| B. Evidence resolver | Build a shared typed read model in the host over existing graph and coverage APIs. Can proceed alongside A. | A compact project demonstrates direct, transitive, binary, observed, unknown and empty states. Test integrity, revision changes, ambiguous regions and high fan-out. |
| C. CLI and MCP | Consume B's agreed public interface. Add one CLI subcommand and one read-only tool. | Compare parsed responses and exit codes from the same on-disk fixture. Integrate one real query before broadening the gates. |
| D. Rules | Consume B's production absence set from both evaluation paths. Update starter rules, vocabulary and migration guidance. | Test true warnings, indirect-only, binary-only and observed-only suppression, stale data, edited-file scoping, direct-only compatibility and provider rejection. |
| E. Acceptance | Combine A–D, document behavior, independently review the combined patch and repair confirmed findings. | Run formatting, lint, workspace tests, docs checks, a fresh self-graph and a real isolated observation. Compare warning targets by identity and evidence kind. |

Start each behavioral change with a failing regression and retain the passing result. Agree on the schema and resolver interface before splitting the clients. Check a representative integrated example as soon as B and C meet. Reviewers receive requirements, source and raw results before discussing proposed conclusions. Re-run affected checks after repairs.

## Acceptance boundaries

A successful run must explain *why* each dismissed warning disappeared. Counts are diagnostics, never a target. Verify that an untested risky control still warns and that stale or ambiguous observations cannot hide it. A graph without imported per-test coverage may still flag dynamically exercised code. A test launch alone cannot show which code actually ran. Keep test generation, new coverage formats, engine negation, annotations, dashboards and CI policy outside this change.

The [original design and review](../archive/designs/2026-12-26-test-evidence-draft.md) used earlier, unverified totals of 1,651 functions without direct links and 1,494 executed. The measurement above replaces those figures for this investigation. Neither snapshot is a release guarantee.
