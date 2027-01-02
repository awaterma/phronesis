# phronesis-mcp

MCP server and CLI (`phr-mcp`) wrapping the
[phronesis](https://crates.io/crates/phronesis) RETE rules engine for
durable enforcement of project conventions in LLM-assisted work.

Rules live on disk in `.phronesis/rules.json`, fire from outside the
context window at every tool call, and cannot be compressed away.

**AI coding agents:** if you are deciding whether Phronesis helps with your
task — code graph queries, test selection, or governing your own edits —
read [Phronesis for Coding Agents](https://github.com/awaterma/phronesis/blob/main/docs/guides/FOR_AGENTS.md).
It includes a read-only way to evaluate it on your own repository.

## Quick start

```sh
# Install the binary (includes the local-only Prometheus/OpenMetrics exporter)
cargo install phronesis-mcp

# Optional: a dependency-minimal build without the exporter
cargo install phronesis-mcp --no-default-features --features rhai

# Register globally for Claude Code + Gemini CLI.
# Codex receives project-scoped MCP registration during init.
phr-mcp install

# Initialize in your project
cd /your/project
phr-mcp init --packs rust

# Python correctness plus opt-in design-pattern advisories
phr-mcp init --packs python,python-patterns
```

## Go and external language packs

`phr-mcp init --packs go` selects Go starter policy and toolchain definitions.
`phr-mcp pack validate <dir>`, `pack install <dir>`, and `pack list --json`
manage bounded external packs. The MCP `list_language_packs` tool reads the
same live inventory. See the [contributor guide](../../docs/reference/LANGUAGE-PACKS.md)
and [Python starter](../../examples/language-packs/python-starter/).
These source facts and graph edges are advisory; use real Go build/test output
for outcome signals.

## What it does

- **Pre/post hooks** fire rules against every file edit, blocking violations
  and warning on anti-patterns.
- **MCP tools** let the model query rules, fire the engine, audit the tree,
  detect drift between prose guidance and enforced rules, and test/manage
  sandboxed project predicate providers.
- **Graph recovery over MCP** lets shell-less agents inspect freshness with
  `get_code_graph_status` and safely rebuild derived graph and binding state
  with `rebuild_code_graph`; neither tool accepts an arbitrary path.
- **Stable MCP envelopes** keep collection results compatible across SDKs:
  `list_rules` returns `{"rules": [...]}`, `list_facts` returns
  `{"facts": [...]}`, `get_agenda` returns `{"agenda": [...]}`,
  `get_consequences` returns `{"consequences": [...]}`, and
  `get_action_log` returns `{"entries": [...]}` in both structured and text
  output.
- **Extensible predicates** — Rhai providers derive project vocabulary from
  normalized events. Codex `apply_patch` supplies a batch `files` change set
  before the existing per-file `file_path` evaluation.
- **Starter packs** ship rules for Rust (including async/unsafe hazards),
  Python (including import-time I/O, identity comparisons, mutable globals,
  and star imports), TypeScript, Swift, Rhai, and LLM behavior. The separate
  opt-in `python-patterns` pack adds 13 parser-backed design advisories; its
  Composite check only recognizes positive same-subject `if`/`elif`
  dispatch across non-builtin domain types.
- **Journey facts** — durable per-call journal + project-defined taggers
  in `.phronesis/journey.json` let rules match cross-call temporal
  patterns (`auth-churn-without-tests`, `build-staleness`, recent SQL)
  without any in-memory accumulation.
- **Confidence scoring** — declarative toolchain definitions (built-in Cargo,
  `xcodebuild`, and SwiftPM plus project definitions in
  `.phronesis/toolchains.json`) feed one
  generic parser that turns build / test / known-bug outcomes into grounded
  signals; advisory gate rules warn on Git mutations when evidence is
  incomplete or failing.
  Enabled by default through `.phronesis/confidence.json`.
- **Structural graph and graph rules, compact durable context, journey facts,
  confidence, and LLM rules are defaults.** Every language-neutral capability
  belongs to `base`; language packs are additive. `--packs none` is the
  only way to initialize without the default platform.
- **Rule staleness** records conservative bindings from unqualified
  function-call patterns such as `legacy_call(` to graph definitions. If every
  bound definition later disappears, a blocking rule warns instead until it
  is reviewed. Prose, attributes, method/namespace calls, and rules with
  `"binds": false` never bind.
- **A commit schedule** — the opt-in `chronology` pack allows an agent's
  commits and pushes only during the hours you set, or only outside them, with
  a time zone and days off. See the [guide](https://github.com/awaterma/phronesis/blob/main/docs/guides/chronology.md).
- **Test-first enforcement** — `phr-mcp init --test-first` turns on an optional
  rule that blocks a source edit until a new or changed test has been seen to fail. See the
  [guide](https://github.com/awaterma/phronesis/blob/main/docs/guides/test-first.md)
  for what counts and what it cannot tell.
- **Wiki decisions** — ADR-style pages in `docs/decisions/` (canonical;
  `.phronesis/wiki/decisions/` is the legacy location) travel with the repo
  and are scored against rules for coverage.
- **Diff-anchored governance** — opt-in via `.phronesis/scope.json`: judges
  what changed on disk (a shell redirect, a path assembled at run time), not
  only what a tool call said, and can pin and seal its own governance files
  and runtime state (`phr-mcp seal status|reset`). The `guard` pack scaffolds
  it for Phronesis's own files. See the
  [diff-anchored governance guide](https://github.com/awaterma/phronesis/blob/main/docs/guides/diff-anchored-governance.md)
  and [reference](https://github.com/awaterma/phronesis/blob/main/docs/reference/DIFF-ANCHORED-GOVERNANCE.md).

## Commands

```
phr-mcp serve             # MCP stdio server
phr-mcp pre-check         # PreToolUse hook
phr-mcp post-check        # PostToolUse hook
phr-mcp codex-hook        # Codex lifecycle adapter (JSON stdin/stdout)
phr-mcp init              # One-command project setup
phr-mcp audit             # Whole-tree rule sweep
phr-mcp stats             # Per-rule activity summary
phr-mcp metrics           # Prometheus export (requires the `metrics` feature)
phr-mcp journey           # journey_* facts asserted right now
phr-mcp confidence        # Confidence band + grounded signals
phr-mcp drift             # Guidance/rule gaps (`--source wiki`, memory, claude_md, code)
phr-mcp decision new <s>  # Scaffold an ADR page
phr-mcp seal status|reset # Inspect or reset the sealed runtime state (opt-in, diff-anchored governance)
```

## MCP wire protocol (rmcp 2.1)

`phr-mcp serve` negotiates `initialize` by echoing the client's requested
`protocolVersion` verbatim for any version rmcp 2.1 knows about, including
`2024-11-05` and the current `2025-11-25`; an unrecognized request falls
back to the server default instead. `tools/list` reports 42 tools. Schemas
generated from Rust parameter types declare JSON Schema draft 2020-12;
parameterless tools use an empty object schema without a `$schema` key.
Relative to the pre-2.1 SDK, the
generator no longer emits a root-level `title` (33 tools) or `description`
(1 tool) on `inputSchema` — `required`, `properties`, and every type are
unchanged. `crates/phronesis-mcp/tests/fixtures/mcp-protocol/wire-baseline-tools.json`
is a committed pre-migration capture; `mcp_protocol_characterization.rs`
diffs the live `tools/list` against it after stripping only those two keys.

`tools/call` error shapes are exact, not "either is fine":

- Malformed arguments for a known tool (e.g. a required field omitted) come
  back as a **tool-level error**: ordinary JSON-RPC success envelope,
  `result.isError: true`, message in `result.content[0].text`.
- An unknown tool name comes back as a **JSON-RPC protocol error**,
  `error.code: -32602`, no `result` key at all.

This is rmcp 2.1's `IntoCallToolResult` / `CallToolResult` behavior and is
the approved contract going forward; test helpers and callers should branch
on `result.isError` vs. `error`, never treat an empty message from either
shape as success.

## Codex setup

`phr-mcp init` merges project hooks into `.codex/hooks.json` and registers the
stdio MCP server in `.codex/config.toml`, preserving unrelated settings. It
wires `Bash` and `apply_patch` pre/post events plus session, prompt, compaction,
and subagent context events. Re-running is idempotent; `--dry-run` writes
nothing, and `--hooks-only` refreshes integration files without touching rules.

Codex deliberately does not trust new or changed project hooks automatically.
Open `/hooks`, inspect the exact commands, and trust them explicitly. Phronesis
hooks are deterministic guardrails, not a complete security boundary: some
specialized or hosted tool paths may not traverse local lifecycle hooks.

Codex observes unified shell execution as `Bash`, file edits as `apply_patch`,
and can expose other local or MCP tools. Phronesis v0.30 governs only `Bash` and
`apply_patch`; unsupported tools are safe no-ops. A patch may name a file by its
absolute path: rules see it relative to the project. A patch path that contains
`..` or leaves the project, also through a symlink, is refused.

Rules see the same facts for a patch as for a Claude Code edit: syntax facts
such as `rust_governed_invocation`, added and removed functions and imports,
and coverage evidence. Before the edit, syntax facts are limited to what the
patch adds: code that was already in the file does not get a patch refused, and
neither does replacing one `.unwrap()` with another in the same function. A
patch that does not match the file is judged on its added lines alone. After
the edit, each patched file is checked as it is on disk. The `change_type` of a
patch is `apply_patch`.

The Codex adapter always exits 0 after producing valid JSON. A pre-tool block
is represented by `hookSpecificOutput.permissionDecision = "deny"`; an
advisory is represented by `additionalContext` or `systemMessage`. This keeps
Codex's structured response authoritative. The Claude-compatible `pre-check`
and `post-check` commands retain their process contract: clean is 0, advisory
is 1, and a pre-tool block is 2. Action-log entries record those logical
0/1/2 verdicts for both hosts even though the Codex adapter process exits 0.

## Rule-emitted context capsules

Rules may use an object-valued `emit_capsule` action with a static `id`, a
binding-substituted `body`, and a `next_interaction`, `session`, or `persistent`
lifecycle. Emitted records are stored in `.phronesis/emitted-capsules.json` and
are merged with static `.phronesis/nudges/*.md` only for interaction context.
`next_interaction` delivery is at least once: selection creates a five-minute
lease, and the host acknowledges successful delivery with
`phr-mcp context acknowledge <id> [--lease-token <token>]` (or the matching MCP
tool). Failed delivery retries after lease expiry. `context inspect` is
read-only.

Storage permits at most 128 records, 8 KiB per final body/record, and 256 KiB
aggregate. Only 96 records may have priority below 50; the remaining 32 slots
are reserved for governance capsules at priority 50 or above. Persistence is
advisory: an invalid, conflicting, or unwritable capsule is diagnosed but does
not change a hook's allow/block result. IDs use an `emitted:` packing namespace,
distinct from static `nudge:` IDs.

Manage emitted records with `phr-mcp context list [--json]`, `context
acknowledge`, and `context retract`; equivalent MCP tools are
`list_emitted_capsules`, `acknowledge_emitted_capsule`, and
`retract_emitted_capsule`.

## Documentation

- [The Explainer](https://awaterma.github.io/phronesis/explainer.html) — how the engine works
- [The Catalogue](https://awaterma.github.io/phronesis/catalogue.html) — starter rules reference
- [Command Reference](https://github.com/awaterma/phronesis/blob/main/crates/phronesis-mcp/CLAUDE.md) — full CLI surface

## License

MIT
