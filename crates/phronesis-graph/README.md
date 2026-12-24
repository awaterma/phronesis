# phronesis-graph

The structural code graph behind `phr-mcp`: per-language extraction, the
incremental sync pipeline and staleness index, derived relations, queries,
and hydration of graph edges into phronesis facts. The graph is stored at
`.phronesis/graph.jsonl`.

Edges are static source evidence, not compiler or runtime results.

## Language packs

This crate does not know how language packs are installed or run. A host
supplies them through `PackGraphProvider` and the `*_with_provider` entry
points (`sync::rebuild_with_provider`, `sync::check_freshness_with_provider`,
`hydrate::hydrate_with_provider`, ...). The plain functions use
`NoopPackGraphProvider`, which tracks only the built-in languages.
