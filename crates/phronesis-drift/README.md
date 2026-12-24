# phronesis-drift

Drift detection for [phronesis](https://github.com/awaterma/phronesis): compares
written guidance with the rules in `.phronesis/rules.json`.

- `claude_md_drift` — imperatives in `CLAUDE.md` / `AGENTS.md`
- `memory_drift` — Claude Code auto-memory entries
- `wiki_drift` — architecture decision records (`wiki`, `decision_store`)
- `drift` — one aggregate report across those sources and code bindings

Matching is heuristic (token overlap, no LLM call): treat results as a triage
list, not ground truth.

This crate has no code graph. The code source is supplied through the
`drift::CodeDriftProbe` trait; the default `drift::NoGraphProbe` reports it as
missing. `phr-mcp` supplies a probe backed by its structural graph.
