# Test evidence for a function

If a warning names a function you already test, look up its exact identity.
For example, run these commands from the Phronesis checkout.

```sh
phr-mcp graph status
phr-mcp graph query defines_fn '*' fire_all_consequences
phr-mcp graph evidence 'rust:phronesis::network::ReteNetwork::fire_all_consequences' --json
```

Rebuild with `phr-mcp graph rebuild` if the graph is missing, stale or built
with an older extractor. Graph format 28 updates how Rust modules inherit
test-only status when an editor saves a new file. Rebuild even if the old
binary reported a fresh graph.

The query accepts `--path <project-root>` and defaults
to the current directory. Omit `--json` for a human-readable report. The
read-only MCP tool `get_test_evidence` uses the server's project root and
accepts the same exact ID in its `function` parameter. Suffixes and globs
work for `graph query`. Use the full ID for `graph evidence`.

## Interpreting a row

| Kind | Meaning | Limit |
|---|---|---|
| `direct` | A test calls the function directly in the graph. | The call may depend on a condition. |
| `static_reach` | A path from a test reaches the function. Direct calls also count. | Unresolved calls, callbacks and dynamic dispatch can leave gaps. |
| `binary_reach` | A test can launch an executable whose call graph reaches the function. | A launch does not identify the chosen subcommand. |
| `observed` | A current per-test coverage record matches a region of the function. | Executing a region cannot show whether a particular outcome was asserted. |

Multiple kinds for the same test are intentional. An observed row includes
its revision and the sorted IDs of the matching regions. Raw coverage labels
can differ from static test IDs. Keep those labels intact when investigating.
Rust helpers can appear in raw `tested_by` links. Only actual test entry
points count as origins in this report. If a test calls a helper that calls
the function, look for `static_reach` from the test. An uncalled helper
alone supplies no test evidence. The static part of `coverage select`
also omits marked helpers from its list of tests to run.

An empty list means the available sources supplied no matching evidence.
If the graph is stale or unavailable, the report still describes the
coverage store. A current store by itself cannot establish which function
a region belongs to. Rebuild the graph before drawing conclusions.
Check both statuses before adding another test.

When you add or remove a Rust `#[cfg(test)]` module declaration, the
save hook accounts for the new declaration while it reclassifies child
files. If the editor has yet to write the saved buffer, wait for the write
to finish and check `phr-mcp graph status` again.

The available static paths depend on each language extractor. For example,
a TypeScript test may link to an exported function while a call from that
function to another in the same file is missing from the graph. Importing a
current per-test hit for the second function can still supply observed evidence.
An unresolved call on its own cannot dismiss a warning.

## JSON and exit codes

The CLI and MCP return the same schema. A known function with no evidence and
no imported coverage might return this object.

```json
{
  "schema_version": 1,
  "function": "rust:example::validate",
  "function_status": "known",
  "graph": { "status": "current" },
  "coverage": { "status": "missing" },
  "evidence": []
}
```

Each row has `test` and `kind`. Only `observed` rows have `revision` and
`regions`. Rows sort by test ID and then by the order in the table above.
The CLI evaluates these cases in order.

| Exit | Result |
|---|---|
| 2 | Graph is `stale`, `outdated` or `unavailable`. No rows are returned. Rebuild before drawing conclusions. |
| 4 | Graph is `current` but the ID is `unknown`. Check spelling and the full namespace. |
| 0 | The function is `known`. Static evidence remains useful even when coverage cannot be loaded. |

Coverage can be `current`, `stale`, `missing`, `busy`, `corrupt` or
`unavailable`. Only verified records from the current HEAD and a matching
source file can contribute observed rows. Records labeled `+unverified`
are excluded even when the store itself is intact. A new revision or a changed
covered file invalidates that evidence. A busy store can be retried. If the
store is damaged, collect or import a clean per-test export. Whole-suite
totals cannot identify which individual test ran a function. A Rust trait
method can have a more specific coverage ID than its graph ID. If several
parsed sites share the graph ID, the resolver withholds their observations.

For a Rust `async fn`, a call can create a future that the caller immediately
drops. The collector requires evidence that the function body ran. It
checks the compiler-generated body against the named function, receiver
and source location. A same-named method on the same line is insufficient.

**After upgrading, recollect Rust coverage on a clean checkout.** The
graph rebuild leaves the coverage store unchanged. Older `cargo-llvm-cov`
records can still identify ordinary function hits. The evidence query
and structural warnings disregard those records for async functions and
their branches, even at the same revision. An older collector could have
counted a dropped future.

A collection with a verified async body hit records
`cargo-llvm-cov+body-v1` as the tool for the entire batch. This label
describes how the collector matched the hits. It does not mean every hit
was async. Do not add it manually to an older export.

Rust collection skips files named `build.rs`. Earlier versions also skipped
modules whose names ended in `build.rs`, such as `sync/rebuild.rs`.
Recollect or reprocess the original LLVM exports from the same revision
to restore those observations.

Rust `coverage collect` sends the normalized records directly to the
importer, including sets larger than 5 MiB. The 5 MiB limit still applies
to an external JSONL file passed to `coverage import`. A successful
collection replaces the store. Include every test whose observations you
want to keep in the same collection.

When `--allow-dirty` permits a tracked change, Rust collection and LCOV
or JaCoCo directory imports mark the resulting hits `+unverified`. Restoring
the files leaves that label in place. Recollect on a clean checkout to
supply verified evidence. If you used an older version to collect while
the tree was dirty, refresh those records too. Older exports can lack the
label. Always supply per-test exports from the recorded revision when
using `--from-dir`. The collector cannot reconstruct their origin.

A `coverage select` suggestion can still include a rerun command for an
unverified hit from a known runner. Run it against the current code before
drawing conclusions. The suggestion alone cannot satisfy the evidence
check.

For Go, use the same language pack when mapping coverage and rebuilding
the graph. An observation for one receiver never credits a same-named
method on another receiver. Lua function names use dots in the graph and
double colons in coverage regions. Supply the graph name to the query.
When multiple source declarations share a graph ID, such as overloaded
Java methods, inspect the individual coverage regions before concluding
which declaration ran.

## Finding a test that reached a function indirectly

For example, the Phronesis doctor starts a child process to probe the hook.
A graph can miss that path. In a clean checkout of this repository, use
the following commands to check the probe. The collection step runs the
Rust integration tests in the named binary one at a time with
`cargo +nightly llvm-cov --branch`. It needs cargo-llvm-cov and the LLVM
tools for nightly. It updates the local coverage store. Use a separate
clean checkout to preserve any existing collection.

```sh
phr-mcp graph rebuild
phr-mcp coverage collect --bins doctor_integration
phr-mcp graph evidence 'rust:phronesis-mcp::doctor::probe::invoke_pre_check' --json
```

Look for an `observed` row with the test name
`healthy_project_has_no_fail_finding_and_probe_matches_a_real_binary`.
The same query on a checkout without those records can return no rows.
A whole-suite report cannot supply the test name.

## Updating structural warnings

The Rust `warn-untested-risky-call` and TypeScript
`warn-ts-untested-risky-call` starters use `no_test_evidence(?func)`.
Hooks and audits compute that fact for production functions only when a
rule requests it and the graph is fresh. Static reach or a current observed
hit can explain a missing direct test. Missing or unusable coverage leaves
a warning possible for code reached only by dynamic dispatch.

After upgrading the binary, refresh the project’s existing selection of
starter packs. For example, a Rust project using the default base and Rust
pack can run the following commands.

```sh
phr-mcp init --rules-only --packs rust
phr-mcp graph rebuild
phr-mcp audit --rule warn-untested-risky-call
```

Review any local-rule conflicts printed by the sync. It preserves customized
rules. For a customized rule, replace the condition
`{"no_direct_test":["?func"]}` with `{"no_test_evidence":["?func"]}` and
update its message if you want this behavior. Keep `no_direct_test` to require
a direct edge. This graph query retains direct attribution
to test helpers for compatibility. The host computes `no_test_evidence` at
evaluation time, so it has no persisted graph rows.

For a custom file-scoped rule, keep the explicit join on `defines_fn`.
The `no_test_evidence` predicate takes just the function ID. Pairing it
only with `edited_file` leaves the two variables unrelated. This example
checks every production function in the edited file.

```json
{
  "id": "local-review-test-evidence",
  "phase": "pre",
  "audit": true,
  "when": [
    {"edited_file": "?file"},
    {"file_type": ["?file", "production"]},
    {"defines_fn": ["?file", "?func"]},
    {"no_test_evidence": ["?func"]}
  ],
  "then": {"warn": "Check the tests for `?func`. No test evidence was found."}
}
```

A Rust module can be gated at the declaration with `#[cfg(test)]` or inside
the module with `#![cfg(test)]`. In either form, helpers in the test-only
scope and its child modules are excluded from production warnings. A gate
such as `cfg(any(test, feature = "utils"))` can also enable production code.

The separate `test_exists_for` and `no_test_for` hook predicates look for
a newly added name in a small set of source and test files. They can match
a declaration or miss a test in another file. Use the canonical graph ID
when you need an explanation for a particular function.

See the [design and acceptance criteria](../specs/SPEC-test-evidence.md)
and [agent workflow](../guides/FOR_AGENTS.md).
