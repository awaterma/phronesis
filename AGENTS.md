# Agents.md - Phronesis Codebase Guide

> This file is for agents working **on** Phronesis. If you are an agent
> deciding whether to **use** Phronesis on another codebase, read
> [`docs/guides/FOR_AGENTS.md`](docs/guides/FOR_AGENTS.md).

## Quick Overview

This is a Rust workspace with nine crates (listed in dependency order):

- **`phronesis`** - Core RETE rules engine library
- **`phronesis-governance`** - Embeddable policy compilation, ordered composition, isolated fact-snapshot evaluation, and structured decisions; facts and evaluators are caller-supplied.
- **`phronesis-rhai`** - Sandboxed Rhai evaluator for `__script__` guard conditions and extensible predicate providers; enabled by default in the MCP binary
- **`phronesis-metrics`** - Prometheus `/metrics` endpoint and `phr-mcp metrics` exporter, pulled in by the default `metrics` feature
- **`phronesis-syntax`** - Tree-sitter parsing and AST fact extraction, plus `diff_extract`, `fact_id`, and `java_grammar`
- **`phronesis-drift`** - ADR `wiki`, `decision_store`, the `claude_md`/`memory`/`wiki` drift detectors, and the consolidated `drift` report; the code source is supplied through `CodeDriftProbe`
- **`phronesis-graph`** - Structural code graph (Rust, Python, TypeScript/JavaScript, Swift, Java, Lua and more): extraction, indexing, query, bindings, Rust ownership evidence; language packs are supplied through `PackGraphProvider`
- **`phronesis-coverage`** - Coverage evidence store, region map, importers, collectors, and test selection; language packs are supplied through `PackSelectionProvider`; `go-grammar` is an optional default feature
- **`phronesis-mcp`** - MCP server (`src/server/`) and CLI (`src/cli/`) for LLM-agent governance, hooks, language packs, and runtime outcomes/journey/lifecycle/context/seal/audit

**Project type:** Rust workspace with MCP (Model Context Protocol) integration for AI agent governance.

---

## Go and external language packs

`phr-mcp init --packs go` selects the Go starter. `phr-mcp pack validate
<dir>`, `pack install <dir>`, `pack remove <id>`, and `pack list --json` operate on declared,
validated assets; MCP `list_language_packs` reports the same live inventory.
Contributors should use [docs/reference/LANGUAGE-PACKS.md](docs/reference/LANGUAGE-PACKS.md) and
[the Python starter](examples/language-packs/python-starter/). Pack facts and
static graph edges are advisory; compile and test outcomes require real runs.

## Essential Commands

### Build & Test
```bash
# Build entire workspace
cargo build --workspace

# Run all tests
cargo test --workspace

# Run clippy with warnings as errors
cargo clippy --workspace -- -D warnings

# Format code
cargo fmt --all
```

### Development Server
```bash
# Start MCP server (stdio)
cargo run -p phronesis-mcp -- serve

# Pre-tool-use hook (blocks violations)
cargo run -p phronesis-mcp -- pre-check

# Post-tool-use hook (warns on violations)
cargo run -p phronesis-mcp -- post-check
```

### CLI Commands (after cargo install)
```bash
# Project setup
phr-mcp init                    # Complete language-agnostic platform
phr-mcp init --packs rust       # Default platform + Rust rules
phr-mcp init --packs none       # No starter rules

# Configuration refresh
phr-mcp init --rules-only --packs llm,rust   # Sync starters; preserve local edits
phr-mcp init --hooks-only                                            # Update hooks only

# Activity inspection
phr-mcp stats                     # Per-rule summary from log
phr-mcp stats --since 7d
phr-mcp stats --rule no-unwrap-in-src
phr-mcp stats --json

phr-mcp audit                    # Whole-tree rule audit
phr-mcp audit --fail-on block    # Exit 1 on blocked violations

phr-mcp trend                    # Debt-over-time view
phr-mcp trend --rule no-unwrap-in-src

# Global MCP server registration
phr-mcp install                  # Register globally (user scope)
phr-mcp uninstall
```

### Development Examples
```bash
# Profile assert_fact performance
cargo run --example profile_assert_fact -p phronesis

# Profile audit performance
cargo run --example profile_audit -p phronesis-mcp

# Run specific test
cargo test -p phronesis -- rete_smoke
cargo test -p phronesis-mcp -- action_log
```

---

## Architecture Overview

### RETE Engine (`phronesis` crate)

The core is a **domain-neutral RETE rules engine** based on the Forgy algorithm (1982). Key concepts:

- **Facts** → asserted into working memory
- **Rules** → fire when facts match conditions
- **Consequences** → emitted by firing rules (Event, Snapshot, Constraint, Affordance)
- **Provenance** → tracks rule firing or lookup source

#### Two Transport Modes

| Mode | Description | Use Case |
|------|-------------|----------|
| **Push** | Rules fire, consequences emitted to Actor | Long-running sessions where LLM acts as narrator |
| **Pull** | Actor asks, deterministic Lookup returns consequence | Ad-hoc queries, hook-time validation |

See `crates/phronesis/src/pull.rs` and `crates/phronesis/src/push.rs`.

#### Core Types
```rust
// Consequence - what consumers actually see
pub struct Consequence {
    pub kind: ConsequenceKind,      // Event/Snapshot/Constraint/Affordance
    pub predicate: String,
    pub payload: serde_json::Value,
    pub provenance: Provenance,     // RuleFiring/Lookup/Asserted
}

// Actor - consumes consequences
#[async_trait]
pub trait Actor: Send + Sync {
    async fn act(&self, consequences: &[Consequence]) -> anyhow::Result<ActorOutput>;
}

// Lookup - deterministic queries
pub trait Lookup {
    type Request;
    type Response: Serialize;
    fn name(&self) -> &'static str;
    fn schema_version(&self) -> u8;
    fn invoke(&self, req: Self::Request) -> anyhow::Result<Self::Response>;
}
```

#### RETE Network Structure

- **Alpha Network** - indexed by predicate key, stores WMEs (Working Memory Elements)
- **Beta Network** - stores tokens (partial matches), join states for multi-condition rules
- **Production Network** - stores rules, fires when complete matches occur
- **Agenda** - activated rules waiting to fire

See `crates/phronesis/src/{alpha,beta,production,network}.rs`.

---

### MCP Server (`phronesis-mcp` crate)

#### CLI Commands

| Command | Purpose |
|---------|---------|
| `serve` | Start MCP stdio server (default) |
| `pre-check` | Block edits that violate rules |
| `post-check` | Warn about edits that violate rules |
| `session-context` | Inject active rules summary on SessionStart |
| `interaction-context` | Inject recent hook activity on UserPromptSubmit (`turn-context` is a legacy alias) |
| `codex-hook <Event>` | Codex CLI hook adapter (structured-JSON decision contract) |
| `claude-hook <Event>` | Claude Code / Gemini CLI lifecycle adapter — prompts, interrupts, turn stops, sub-agent start/stop; tool phases delegate to `pre-check`/`post-check` |
| `kalpa start\|end\|show` | Name the theme (kalpa) a run of sessions belongs to, and report its counts |
| `unit start\|end\|show` | Name the work item being built (`--spec`, `--bug`) and report on it |
| `stats` | Read `.phronesis/log.jsonl`, show per-rule summary plus a lifecycle section (`--kalpa <name>`) |
| `metrics` | Render Prometheus metrics from `.phronesis/log.jsonl` (one scrape to stdout or `--out FILE`, or a standalone `--listen` exporter serving `/metrics`) |
| `audit` | Scan whole tree for rule violations |
| `trend` | Debt-over-time from audit snapshots |
| `graph rebuild\|query\|status\|ownership\|evidence` | Structural code-graph helpers: rebuild the derived `.phronesis/graph.jsonl` (rebuild after `git checkout`, `git mv`, or rebase), query by relation, check whether it matches disk, explain Rust ownership, and inspect [test evidence](docs/reference/TEST-EVIDENCE.md) for an exact function ID |
| `confidence` | Confidence band + grounded signals for the open work unit |
| `toolchains` | List active toolchain definitions (built-in + project) with ID, source, match patterns, and active signal refinements |
| `signal <name> <outcome>` / `signal ingest --command <cmd> --output <file> [--exit N]` | Record a bare verdict or parse saved output through the active toolchain definitions; ingest refuses when nothing parses |
| `journey` | `journey_*` facts asserted right now (`--json`/`--explain`/`--lifecycle`/`--corrections`) |
| `drift` | Consolidated guidance/rule drift across `claude_md`, `memory`, `wiki`, and `code` sources |
| `claude-md-drift`, `memory-drift`, `wiki-drift` | Frozen compatibility commands for the original single-source reports |
| `context list\|acknowledge\|retract\|inspect\|predicates\|stats` | Inspect and measure token-aware durable context: list, acknowledge, and retract rule-emitted capsules, render the configured payload for one event, list the nudge predicate allowlist, and summarize payload cost and latency |
| `decision new <slug>` | Scaffold an ADR page under `docs/decisions/` (legacy `.phronesis/wiki/decisions/` when canonical is absent) |
| `migrate-rules <path>` | Convert v1 rules.json to v2 in place |
| `migrate-durable [path]` | Bring `.phronesis/durable.md` up to the current shipped template — rewrites only a file matching a known prior template verbatim, leaves customized files alone, backs up to `durable.md.bak` |
| `migrate-extracted-rules <path>` | Rewrite pre-0.14.0 `extract_rules` output in a rules.json — strip bracketed metadata prefixes, demote `block` to `warn`, demote rules the Rust pack already enforces structurally to `log`; idempotent, backs up to `rules.json.bak` |
| `clean` | Conservatively remove rebuildable local state (`--cache` removes `graph.jsonl`, `graph.index`, and `bindings.json`); journals, captures, rules, decisions, and backups are never removed |
| `state` | Classify authored configuration, rebuildable caches, local history, backups, and sensitive captures under `.phronesis` |
| `provision` | Write `.phronesis/` state from the tracked presets in `config/phronesis/`; missing files are written, customized local files are reported as conflicts and preserved, re-runs are no-ops |
| `pack validate\|install\|remove\|list` | Manage starter language packs under `.phronesis/packs/<id>/`: validated manifest, bounded assets, optional structural queries/Rhai adapter, rules, and toolchains |
| `scrub-payload <path>` | Anonymize a captured payload for committing as a fixture; detects several common leak classes — review the result before committing |
| `init` | One-command project setup (hooks + rules); also reachable as `setup`, `configure` |
| `install` | Register MCP server at user scope |
| `uninstall` | Remove the MCP server from user-scope registration |
| `doctor` | Read-only diagnosis of hook wiring and rules; `--probe` additionally runs a real allow/block check against a temporary, isolated fixture — never the project's own rules, log, or journal |
| `coverage collect\|import\|select` | Manage the per-test coverage evidence store: collect or import per-test coverage, then select tests relevant to the current change |
| `seal status\|reset` | Inspect or reset the sealed runtime state (`"seal_state": true` in `.phronesis/scope.json`, opt-in diff-anchored governance); `reset` accepts the state and the governance files as they are now |
| `log status\|verify\|push` | Inspect, verify (locally or against a remote), or push the git-anchored governance action-log chain (`"git_log": true` in `.phronesis/scope.json`, independent of and complementary to `seal_state`) |

#### Hook Behavior

**`pre-check`**: Blocks edits with violations → exit 2
**`post-check`**: Warns about violations → exit 1
**`session-context`**: Emits JSON with active rules + durable directives
**`interaction-context`**: Emits JSON with last N hook decisions
**`claude-hook <Event>`**: One adapter for the Claude Code and Gemini CLI
lifecycle surface. Always prints one JSON object and, on a non-tool event,
fails open (exit 0 even on a stdin read/parse failure) — a `UserPromptSubmit`
hook exiting non-zero would discard the human's prompt.

#### Rules File (`.phronesis/rules.json`)

```json
{
  "rules": [
    {
      "id": "no-unwrap-in-src",
      "phase": "pre",
      "priority": 10,
      "audit": true,
      "conditions": [
        {
          "predicate": "new_content_contains",
          "args": ["\\.unwrap\\(\\)"]
        },
        {
          "predicate": "file_path_matches",
          "args": ["src/"]
        }
      ],
      "actions": [
        {
          "action_type": "constraint_violation",
          "params": ["Found .unwrap() in src/"]
        }
      ]
    }
  ]
}
```

**Rule Fields:**
- `id`: Unique identifier
- `phase`: `"pre"` (block), `"post"` (warn), `"audit"` (audit-only), `"none"` (parked)
- `priority`: Higher fires first
- `audit`: Whether this rule participates in `phr-mcp audit`
- `silent`: Suppress console output (default false)
- `conditions`: Array of predicate+args
- `actions`: Array of action_type+params

A rule shape the engine cannot honor — an unknown `then` verb or `phase`
(both case-sensitive), an empty `when`, an unknown rule key, a duplicate id in
one file, a non-string v1 arg — **fails closed at load** like malformed JSON:
`pre-check` blocks, `post-check` warns, Codex denies, `audit` and the MCP
`load_rules_file`/`add_rule` tools error, each naming the rule, field, bad
value, and allowed values. Valid verbs and phases live in `ACTION_VERBS` /
`RULE_PHASES` in `crates/phronesis-mcp/src/rules_file.rs`.

#### Available Predicates

| Predicate | Description |
|-----------|-------------|
| `file_path_matches(?path)` | Path substring match |
| `file_extension_is(?ext)` | Extension check |
| `bash_command_matches(?regex)` | Regex over the raw shell command |
| `bash_command_code_matches(?regex)` | Regex over the command's code: heredoc bodies removed (unless fed to a shell), `sh -c`/`eval` scripts unwrapped |
| `project_path_is(?rel)` | Exact path relative to the project root (normalized; symlinked dirs resolved) |
| `project_path_under(?dir)` | File lies under this root-relative directory, e.g. `verification/templates` |
| `new_content_contains(?pattern)` | Literal substring in new content (not a regex; `bash_command_*` are the regex predicates) |
| `function_added(?file, ?name)` | Function introduced in diff |
| `function_removed(?file, ?name)` | Function removed in diff |
| `import_added(?file, ?target)` | Import introduced |
| `import_removed(?file, ?target)` | Import removed |
| `test_exists_for(?name)` | The hook found the new function name in the source or a conventional sibling test file |
| `no_test_for(?name)` | New function name missing from the source and conventional sibling test files checked by the hook |
| `no_direct_test(?fn)` | No direct `tested_by` edge in the graph |
| `no_test_evidence(?fn)` | Fresh graph, no test path or current observed hit for a production function. Computed on demand for hooks and audit. |
| `function_returns_result_string(?file, ?fn)` | Rust AST: return type is `Result<_, String>` |
| `commits_closed_now(?action, ?reason)` | Present when `allow_commits` in `.phronesis/work-calendar.json` does not allow a commit now; `?action` is `block` or `warn` |
| `release_freeze_now(?action, ?window)` | Present in a `release_freeze` window of that file |
| `work_calendar_day_off(?date, ?kind, ?label)` | Today is a listed day off; `?kind` is `holiday` or `day_off` |
| `work_calendar_status(?status)` | `current`, or `unconfigured_year` when `holiday_years` lacks this year. Absent without a calendar |
| `source_edit_without_red(?file, ?why)` | The edit changes source code (not tests, comments or layout) and no new or changed test has been seen to fail since the last commit that changed source |
| `source_commit_without_red(?file, ?why)` | The same, for a `git commit` of changed source |

Project-defined predicates can be emitted by sandboxed Rhai providers under
`.phronesis/predicates/*.rhai`. Multi-file operations expose batch
`event.files`; per-file evaluation exposes `event.file_path`. Built-in AST
predicates live in `crates/phronesis-syntax/src/` and are asserted by the hook.
Providers may not emit host-owned predicates (`signal_*`, `journey_*`, `observed_effect`,
`rule_overridden`, outcome/clock/coverage/graph/AST facts, …; see
`reserved_predicates()` in `predicate_provider.rs`) — doing so fails the
provider and drops all its facts. `eval` is disabled in provider and guard
scripts.

This repository's `change_set.rhai` provider emits
`change_set_production_rust`, `change_set_test`,
`change_set_has_production_rust`, `change_set_has_test`, and
`change_set_production_without_test`.

Opt-in diff-anchored governance (`.phronesis/scope.json`) adds facts about
what changed on disk rather than what a tool call said: `changed_path`,
`change_outside_scope`, `change_protected`, `change_untested`,
`change_commit_form_unsupported(reason)`, and, for a changed Python file, `change_imports(rel, module)` /
`change_dynamic_load(rel, what)` from the syntax tree. See the
[diff-anchored governance guide](docs/guides/diff-anchored-governance.md) and
[reference](docs/reference/DIFF-ANCHORED-GOVERNANCE.md).

#### Packaged Rules

| Pack | Contents |
|------|----------|
| `llm` | Deflection rules (blocks blame-shifting, unverified completion claims), governed `git commit` warning (bypass-tolerant: global options, absolute paths, `command`/`env` wrappers), trust-anchor write refusal (verification allowlist and opt-in, `verification/templates/`, effect-observer config `.phronesis/observers.json`) |
| `rust` | Existing panic/error/API/design rules plus synchronous lock guards across `.await`, unsafe blocks without `SAFETY:` rationale, and known blocking calls inside `async fn` |
| `rhai` | `engine.eval(<string literal>)` (use `compile_file`), `print(` in `.rhai` scripts |
| `python` | Bare `except:`, `print()`, mutable/call defaults, swallowed exceptions, import-time I/O, `is` with value literals, mutated module globals, and star imports |
| `python-patterns` | Opt-in parser-backed design advisories. Includes same-subject domain-type `isinstance` dispatch, class-level mutable state, inheritance, iterator, decorator, Singleton/Flyweight, and sentinel patterns. |
| `typescript` | `: any` warning, `console.log` warning |
| `swift` | Force-unwrap warning, `try!` warning |
| `lua` | Warns on dynamic Lua code loading |
| `cue` | Warns on CUE import diagnostics |
| `json` | Audit-only: unrecognized JSON Schema `$schema` dialect |
| `yaml` | Blocks duplicate keys and invalid anchors/aliases; warns on legacy `<<` merge keys |
| `helm3` | Audit-only `tpl`/`lookup` diagnostics for Helm charts |
| `java` | No lexical starter rules; selecting it installs runner/toolchain metadata and enables the structural graph's Java support |
| `go` | Bundled from `packs/go/rules.json`: a structural dot-import rule |
| `guard` | Opt-in, not part of `base`. Five rules protecting Phronesis's own governance files: block writing or committing a protected path, block a shell command that writes `.phronesis`/`.claude`/`phr-mcp` state, warn on a path outside the project, warn on an untested commit. Scaffolds `.phronesis/scope.json` (`protected`, `pin_governance`, `seal_state`) — see diff-anchored governance below. |
| `chronology` | Opt-in, not part of `base`. Allows `git commit` and `git push` only during the work hours in `.phronesis/work-calendar.json`, or only outside them, and blocks or warns at other times. A day off has no work hours. An optional `release_freeze` holds release commands in the windows it lists, such as Friday afternoons. See the [guide](docs/guides/chronology.md). |
| `confidence` | Confidence-band gate over grounded build/test/known-bug signals; ships advisory gate rules over a governed `git commit` |
| `journey` | Ships no starter rules; scaffolds `.phronesis/journey.json` for project-defined cross-call taggers |
| `structural` (alias `graph`) | Warns about import cycles and risky calls in production functions with no available test evidence |
| `context` | Token-aware durable context; ships no rules |
| `none` | Empty rules array (hooks still wired) |

`base` (included automatically for every selection except `none`) expands to
`llm,confidence,journey,structural,context`.

One optional rule belongs to no pack: `phr-mcp init --test-first` blocks a
source edit until a new or changed test has been seen to fail (`=warn` only
warns, `=off` removes it). See the [test-first guide](docs/guides/test-first.md).

---

## Test-driven development

Use TDD for features and bug fixes: write a focused behavioral or regression
test first, run it and observe the intended failure, make the smallest change
to pass, then refactor with tests green. Preserve the failing and passing test
evidence. If implementation preceded the test, disclose that sequence;
retrospective regression checks are not test-first development.
The local `warn-tdd-before-source-change` hook rule warns on a Rust source edit
until a new or changed test has been seen to fail, and the
`test-driven-features-and-bugs` capsule repeats the requirement. Neither can
tell whether the failing test is about the edited code. The opt-in
[test-first rule](docs/guides/test-first.md) blocks instead of warning.

## Code Patterns & Conventions

### Rust Coding Standards

See `crates/phronesis-mcp/docs/RUST-PATTERNS-GUIDE.md`:

- Use `?` for error propagation (not manual match)
- Prefer `&str` over `&String`, `&[T]` over `&Vec<T>`
- Use `thiserror`/`anyhow` for errors
- Avoid unnecessary `.clone()` - work with references
- No `.unwrap()` in production paths
- Use `if let` for single pattern matching
- Prefer `Default` trait + builder pattern
- Use newtype pattern for type safety (`UserId(u64)`)
- Block pattern: `{ let x = ...; x }` to close scope/mutability

### Key File Roles

| File | Purpose |
|------|---------|
| `crates/phronesis/src/lib.rs` | Library root, re-exports |
| `crates/phronesis/src/network.rs` | `ReteNetwork` struct + methods (RETE engine core) |
| `crates/phronesis/src/alpha_network.rs` | Alpha network, predicate-indexed WME storage |
| `crates/phronesis/src/beta_network.rs` | Beta network, tokens, join states |
| `crates/phronesis/src/production.rs` | Production network, rule storage, agenda |
| `crates/phronesis/src/actor.rs` | `Actor` trait, `ActorOutput` |
| `crates/phronesis/src/consequence.rs` | `Consequence`, `ConsequenceKind`, `Provenance` |
| `crates/phronesis/src/pull.rs` | `Lookup`, `DynLookup` for deterministic queries |
| `crates/phronesis/src/push.rs` | Push transport (rule firing → Actor) |
| `crates/phronesis/src/wme.rs` | `WorkingMemoryElement`, `WmeManager` |
| `crates/phronesis/src/variable_binding.rs` | Variable substitution in actions |
| `crates/phronesis-mcp/src/lib.rs` | Library root, module exports |
| `crates/phronesis-mcp/src/main.rs` | Thin binary entry point for `phr-mcp` |
| `crates/phronesis-mcp/src/cli/` | CLI: clap arguments (`args.rs`, `coverage_args.rs`), dispatch (`mod.rs`), and per-area subcommand handlers |
| `crates/phronesis-mcp/src/server/` | `EpistemeMcp` struct and MCP tools (rmcp macros): `mod.rs` plus per-area modules (rules, facts, execution, graph, history, work, packs, and others) |
| `crates/phronesis-mcp/src/hook/` | `pre-check`/`post-check` hooks, rule evaluation (`mod.rs`, `pre.rs`, `post.rs`) |
| `crates/phronesis-mcp/src/hook/lifecycle_wiring.rs` | Shared pre/post lifecycle wiring — in-flight push/pop, Gemini `invoke_agent` sub-agent derivation, commit recording |
| `crates/phronesis-mcp/src/hook/edit_images.rs` | Whole pre-/post-edit file images for changed-region mapping (capped lossy disk read; applies the edit at pre-check, reverses it at post-check; whole-file / coarse `file:` region fallback) |
| `crates/phronesis-mcp/src/claude_hook.rs` | `phr-mcp claude-hook <Event>` — Claude Code / Gemini lifecycle adapter |
| `crates/phronesis-mcp/src/lifecycle/` | Lifecycle events — `event` (the one place both on-disk shapes are decided), `state` (locked correlation files, `classify_prompt`), `record` (the only writer), `outcome` (`detect_commit`), `scrub` (`scrub_prompt`), `inflight`, `kalpa_cli`, `unit_cli`, `unit_report` |
| `crates/phronesis-mcp/src/init/` | `phr-mcp init` project setup (types, global install, hook/scaffold writers, rule packs, rule sync) |
| `crates/phronesis-mcp/src/context.rs` | SessionStart/BeforeAgent payload formatters; `ensure_session_id` |
| `crates/phronesis-mcp/src/stats.rs` | Aggregate log entries per rule |
| `crates/phronesis-mcp/src/audit/` | Whole-tree audit + debt-over-time (types, engine, run, diagnostics, trend, render, graph) |
| `crates/phronesis-mcp/src/action_log.rs` | Append-only JSONL log |
| `crates/phronesis-mcp/src/clock_facts.rs` | Wall-clock-derived facts asserted at every hook fire |
| `crates/phronesis-mcp/src/rules_file.rs` | Disk format for `.phronesis/rules.json` |
| `crates/phronesis-mcp/src/security.rs` | Path canonicalization, size caps, validators |
| `crates/phronesis-syntax/src/diff_extract.rs` | Regex-based diff facts (function_added, import_added, etc.) |
| `crates/phronesis-mcp/src/change_set.rs` | Opt-in diff-anchored governance (`.phronesis/scope.json`): judges what changed on disk, not just what a tool call said |
| `crates/phronesis-mcp/src/seal.rs` | Sealed runtime state outside the project, so the action log, journey journal, and change-set state can detect tampering |
| `crates/phronesis-mcp/src/git_log.rs`, `git_log_remote.rs` | Opt-in git-anchored governance action log (`"git_log": true`): hash-chained commits on a branch per clone, work tree and project (`refs/heads/phronesis/log-<id>`), local/remote verification, and non-force push |
| `crates/phronesis-syntax/src/` | Tree-sitter AST predicates (rust, swift, python, typescript), `parsed`, `fact_id`, `java_grammar` |
| `crates/phronesis-syntax/src/python_imports.rs` | What a Python change imports and its uses of the import machinery, read from the syntax tree |
| `crates/phronesis-coverage/src/` | Coverage evidence store, importers, region mapping, demand-gated hydration, test selection, collectors (`collect.rs`: llvm-cov JSON → per-test hits, validated against the region map) (SPEC-coverage-evidence.md) |
| `crates/phronesis-mcp/src/coverage.rs` | Public paths for `phronesis-coverage`, bound to the installed language packs |
| `crates/phronesis-graph/src/` | Structural code graph: extraction, `sync/`, `query`, `hydrate`, `bindings`, `ownership/` |
| `crates/phronesis-mcp/src/graph.rs` | Public paths for `phronesis-graph`, bound to the installed language packs (`graph_audit.rs` holds the whole-tree structural audit) |
| `crates/phronesis-mcp/src/outcomes/` | Confidence scoring — per-toolchain adapter (`cargo` first), per-subject signal derivation, gate-rule input |
| `crates/phronesis-mcp/src/journey/` | Journey facts — append-only journal, project-defined taggers, rule-driven aggregator derivation |
| `crates/phronesis-mcp/src/journey_cli.rs` | `phr-mcp journey` rendering glue (table + JSON + `--explain`) |
| `crates/phronesis-drift/src/{claude_md,memory,wiki}_drift.rs` | Three heuristic drift detectors (Jaccard overlap, no LLM call) |
| `crates/phronesis-drift/src/drift/` | Consolidated drift report across sources, including `CodeDriftProbe` |
| `crates/phronesis-mcp/src/drift.rs` | Wires the code drift source to the structural graph |
| `crates/phronesis-drift/src/wiki.rs` | ADR page primitives shared by wiki_drift + decision scaffolding (`decision_store.rs` beside it) |
| `crates/phronesis-mcp/verification/` | Verus-verified harness for coverage-store invariants (standalone, outside main workspace) |

### Action Log (`.phronesis/log.jsonl`)

**Entry format:**
```json
{
  "ts": 1715717111,
  "kind": "hook",
  "event": "pre_check",
  "phase": "pre",
  "tool": "Edit",
  "file": "src/foo.rs",
  "exit": 2,
  "consequences": [{"rule_id": "no-unwrap-in-src", "action_type": "constraint_violation", "message": "Avoid .unwrap() in src/"}],
  "blocked_by": [{"kind": "rule", "rule": "no-unwrap-in-src", "message": "Avoid .unwrap() in src/"}]
}
```

Every exit-2 (or Codex deny) entry carries `blocked_by`: one element per
reason, `kind: "rule"` with the rule id, or `kind: "fail_closed"` (with the
failing `stage` for `pre-check`) when the hook could not evaluate — a load
error, a fact-assertion failure, a provider error — and blocked rather than
allow.

**Entry kinds:**
- `kind: "hook"` - Hook invocation (pre_check, post_check)
- `kind: "mcp"` - MCP tool call (add_rule, remove_rule, fire_rules, audit_codebase)

**Read-only tools:**
- `get_action_log` - Filter entries by kind/event/since
- `phr-mcp stats` - Per-rule summary
- `phr-mcp trend` - Debt-over-time

**Rotation:** At 50 MB, renamed to `log.jsonl.1`. Maximum 100 MB per project.

### Durable Directives (`.phronesis/durable.md`)

Optional file. Contents are re-injected at every `SessionStart` AND `BeforeAgent`. Use for project guidance that **must not fade** from context window (typically a few hundred words).

---

## Important Gotchas & Non-Obvious Patterns

### 1. Rule Phase Behavior

| Phase | Hook Behavior | Audit Behavior |
|-------|---------------|----------------|
| `"pre"` | Blocks edits (exit 2) | Included by default |
| `"post"` | Warns (exit 1) | Included by default |
| `"audit"` | Silently skipped at hook time | Only shown by `phr-mcp audit` |
| `"none"` | Never fires | Not in audit |

### 2. Hook vs Server Interaction

- **Hook** (`phr-mcp pre-check`) reads `.phronesis/rules.json` from disk and fires rules in a fresh network
- **Server** (`phr-mcp serve`) maintains in-memory network, hydrates from disk on startup
- **Autosave** on every `add_rule`/`extract_rules`/`remove_rule` keeps disk and memory in sync
- **Autoload** on server startup keeps session in sync with disk

### 3. Context Injection Hooks

**SessionStart** (Claude) / **ConfigUpdate** (Gemini):
- Injects active rules summary + durable directives
- No context about recent activity (fresh session)

**UserPromptSubmit** (Claude) / **BeforeAgent** (Gemini):
- Injects last N hook decisions + durable directives
- Helps LLM understand what's been blocked/warned recently

**Lifecycle events** (`phr-mcp init` registers them all):
- Claude Code: `SessionStart`, `SessionEnd`, `UserPromptSubmit`,
  `SubagentStart`, `SubagentStop`, `Stop` → `phr-mcp claude-hook <Event>`,
  all empty-matcher. Replacement is keyed on the **command**, not the
  matcher, so a hook of your own on the same event survives `init`.
- Gemini CLI: `SessionStart`, `SessionEnd`, `BeforeAgent`, `AfterAgent` →
  the same adapter; the `BeforeTool`/`AfterTool` matcher is now anchored
  (`^(replace|write_file|run_shell_command|invoke_agent)$`) and includes
  `invoke_agent`, from which the sub-agent start/stop pair is derived.
  Gemini skips project hooks until the folder is trusted.
- Codex CLI: `Interrupt` and `SessionEnd` join the existing events, and the
  `SessionStart` matcher is empty so compact and fork sessions get context.
  Codex **silently** skips new or changed project hooks until they are
  trusted via `/hooks` — a Codex session that records nothing is the trust
  gate, not a bug.
- Records land in the journey journal (v2: optional `kind`, `mode`, `host`,
  `turn`, `agent`, `agent_type`, `kalpa`) and in `.phronesis/log.jsonl` with
  `kind: "lifecycle"`. Prompt text goes **only** to the log, scrubbed;
  the journal never receives it. Agent types are lowercased, so Claude
  Code's `Explore` is tagged `lifecycle:agent:explore`. Commits are
  detected by `HEAD` movement with the exit code as a veto only, so a host
  that sends no exit code still records them (`detection: "no_exit_code"`).
  A commit in a linked worktree is recorded with `repo_dir`: the hook probes
  the absolute directory the head-moving invocation names when it shares
  this repository's common git dir.

### 4. Pattern-Guide Rules (`extract_rules`)

Rules extracted from markdown (e.g., `docs/RUST-PATTERNS-GUIDE.md`) use:

```json
{
  "predicate": "markdown_rule",
  "args": ["docs/RUST-PATTERNS-GUIDE.md", "Error Handling"]
}
```

Must be paired with `set_section_context` before `fire_rules` to activate section-specific reminders.

### 5. Performance Gotchas

Current known hot paths (from May 2026 audit):

| Issue | Status | Impact |
|-------|--------|--------|
| `aho-corasick` for audit match loop | Proposed | 3-10× on audit for large repos |
| `Vec<Arc<WME>>` in beta tokens | Proposed | Reduces clone cost at high preload |
| Inner mutexes in `ReteNetwork` | Verified overhead | Microsecond range per call |
| `.ok()` error swallowing in bindings | Tech debt | Rare binding conflicts |

**Performance guidance:** Profile with `profile_assert_fact.rs` and `profile_audit.rs` before optimizing. `criterion` + `tokio::block_on` gives misleading numbers for routines <10µs.

### 6. God-File Exemptions

`init.rs` and `audit.rs` were decomposed on 2026-09-27 into `src/init/` and
`src/audit/`, and the CLI (`main.rs`) and MCP server (`server.rs`) were later
split into `src/cli/` and `src/server/`. One file still has an intentional
exemption:

| File | Why Exempt | Decomposition Plan |
|------|-----------|-------------------|
| `crates/phronesis/src/network.rs` (~1340 LOC) | `ReteNetwork` is single coherent engine surface | Split `impl` blocks across `network/rules.rs`, `network/facts.rs`, `network/firing.rs`, `network/script.rs` |

**Note:** `phr-mcp audit --rule audit-file-loc-high` lists the files over the
threshold; only the one above carries an exemption.

### 7. Rule Persistence Model

**Autopersist** (default): Every `add_rule`/`extract_rules`/`remove_rule` writes to disk atomically. Hooks see changes within milliseconds.

**Disable:** Set `PHRONESIS_NO_AUTOPERSIST=1` in server environment (hooks still read from disk).

**Manual control:**
- `save_rules { "dry_run": true }` - Preview without writing
- `save_rules { "merge": false }` - Replace (autosave does same)
- `load_rules_file` - Hot-reload after external edit

### 8. Security Constraints

- Path canonicalization prevents directory traversal
- Size caps on files read (configurable via `PHRONESIS_LOG_MAX_BYTES`)
- Input validation in `security.rs`
- `.phronesisignore` exempts files from lexical rules only; excluded files are reported in audit output

### 9. Diff-anchored governance (opt-in)

A hook normally judges a tool call by what the call said. Diff-anchored
governance additionally judges what a change did to the working tree — a
shell redirect, a path assembled at run time, a helper script run inside
scope. It is opt-in through `.phronesis/scope.json` (`write_scope`,
`protected`, `test_suite`, `pin_governance`), scaffolded by the `guard` pack.
`"seal_state": true` adds a runtime-state seal kept outside the project
(`phr-mcp seal status|reset`) so the action log, journey journal, and
change-set state can't be rewritten undetected. Where a rule blocks on
`change_untested`, stage the files, run the tests, then commit with a literal
message (`git commit -m '...'`) as its own command. See the
[diff-anchored governance guide](docs/guides/diff-anchored-governance.md) and
[reference](docs/reference/DIFF-ANCHORED-GOVERNANCE.md).

---

## Workflow Patterns

### Common Agent Workflows

#### 1. Coverage collection (cargo-llvm-cov, NOT tarpaulin)

Function regions exist for the languages registered in
`crates/phronesis-coverage/src/language.rs` (Rust, Python, Java, Swift,
TypeScript/JavaScript, and Lua today): each row owns function-site
extraction, the production-source filter, the test-id namespace, the
one-liner attribution rule, and the command `coverage select` renders; a
language without a row has no coverage
semantics and `coverage select` says so. Evaluated languages (`.cue`,
`.json`, `.yaml`/`.yml`, `.tpl`, `.rhai`) have no regions at all:
`coverage select` names their edits under `no_coverage_semantics` —
"`<file>`: evaluated, not executed; the compile signal comes from `cue vet`
/ `helm lint` / the hook's Rhai evaluation" — and the `cue` / `helm3` packs
ship matching toolchain defs (merge-if-absent) through `phr-mcp init`.
Changed files it cannot read as text, such as images, are listed under
`unmapped_files`; the selection is then incomplete, so run the full suite.

```bash
# Per-test isolated collection over the machinery test set, then import at HEAD.
# tarpaulin cannot instrument on macOS — it produces reports with zero covered
# traces. The collector validates every record against the region map, so
# emitted identities always match what hydration will join.
phr-mcp coverage collect                     # run machinery tests in isolation
phr-mcp coverage collect --from-dir /tmp/x   # normalize already-collected JSONs
phr-mcp coverage collect --allow-dirty       # allow tracked changes, label their hits +unverified
phr-mcp coverage import <export.jsonl>       # import a normalized export
phr-mcp coverage collect --tool pytest-cov --emit-script --out /tmp/cov  # emit Python per-test lcov collection for a devcontainer
phr-mcp coverage import --format lcov-dir --tool coverage.py /tmp/cov  # verify manifest revision/digests and import
phr-mcp coverage collect --tool java-cov --runner mvn --emit-script # per-test JaCoCo via Maven (or --runner gradle)
phr-mcp coverage import --format jacoco-dir --tool jacoco+mvn /tmp/java-cov # verify manifest and import JaCoCo XML
phr-mcp coverage collect --tool swift-cov --emit-script --out /tmp/cov  # emit SwiftPM per-test lcov collection (swift test --filter per graph test + llvm-cov export) for a container
phr-mcp coverage import --format lcov-dir --tool swift-cov /tmp/cov  # verify manifest revision/digests and import Swift evidence
phr-mcp coverage collect --tool js-cov --emit-script  # emit JS/TS per-test lcov collection (runner from package.json; --runner vitest|jest|node overrides)
phr-mcp coverage import --format lcov-dir --tool c8+vitest /tmp/cov  # import JS/TS lcov (also istanbul+jest, c8+node)
phr-mcp coverage collect --tool lua-cov --emit-script --out /tmp/cov   # emit Lua per-test lcov collection under busted/luacov for a devcontainer
phr-mcp coverage import --format lcov-dir --tool luacov+busted /tmp/cov  # verify the Lua manifest and import; the `lua` pack ships the busted toolchain def
phr-mcp coverage select                      # relevant tests for changed regions
```

`collect` (with or without `--from-dir`) stamps HEAD on every record, so it
refuses — exit 1, naming the files, nothing written — when tracked files
differ from HEAD, staged or unstaged. Untracked files and `.phronesis/` tool
state are ignored. Commit or stash first. When `--allow-dirty` overrides
tracked changes, the collector warns and labels hits `+unverified`. The same
applies to LCOV and JaCoCo directory imports. Such hits cannot suppress
a missing evidence warning even after the original files are restored.
`select` lists a test under `coverage_observation` only for regions
the store saw it hit; statically reached regions appear under `static_reach`,
so one test can have an entry of each kind. Hits imported at a revision
other than HEAD are listed under `coverage_observation_stale` (and never
suppress `region_without_dynamic_evidence`); a store whose records do not
match its index is reported as corrupt (`coverage_note` in `--json`, and a
`store_corrupt(coverage, <reason>)` fact at hook time) rather than as empty.

Requires cargo-llvm-cov 0.8.x and a nightly toolchain (rust-version >= 1.90).

#### 2. Adding a New Rule

```bash
# 1. Add rule to .phronesis/rules.json (or use MCP tool)
# 2. Test with hook
cargo run -- -p phronesis-mcp pre-check  # or post-check

# 3. If rule fires, check log
cat .phronesis/log.jsonl | jq 'select(.consequences[]?.rule_id == "my-new-rule")'

# 4. Add test case if needed (see crates/phronesis-mcp/tests/)
```

#### 3. Auditing Existing Code

```bash
# Scan project
phr-mcp audit

# Expand specific rule
phr-mcp audit --rule no-unwrap-in-src

# Fail CI on violations
phr-mcp audit --fail-on block

# Track debt over time
phr-mcp trend
phr-mcp trend --rule no-unwrap-in-src
```

#### 4. Setting Up a New Project

```bash
# 1. Install binary (one-time)
cargo install --path crates/phronesis-mcp

# 2. Register globally (one-time per machine)
phr-mcp install

# 3. Initialize project (per-project)
cd /my/project
phr-mcp init --packs llm,rust

# 4. Restart Claude Code / Gemini CLI in this project
```

#### 5. Extracting Rules from Documentation

```bash
# 1. Extract rules from markdown (one-time per session)
extract_rules { "file_path": "docs/RUST-PATTERNS-GUIDE.md" }

# 2. Before editing in a section, declare context
set_section_context { "file": "docs/RUST-PATTERNS-GUIDE.md", "section": "Error Handling" }

# 3. Fire rules to see reminders
fire_rules

# 4. Move to next section
set_section_context { "file": "docs/RUST-PATTERNS-GUIDE.md", "section": "API Design" }
```

### CI/CD Integration

```bash
# Provision agent state from tracked presets (config/phronesis/)
phr-mcp provision

# Provision starter rules from shipped packs (clean clones have no
# local rules.json — /.phronesis/ is wholly ignored)
phr-mcp init --rules-only --packs llm,rust,rhai,typescript,confidence

# Fail build on blocking violations
phr-mcp audit --fail-on block

# Check for CLAUDE.md drift (heuristic, never fails)
phr-mcp drift --source claude_md
```

---

## Testing Approach

### Test Structure

```
crates/phronesis/tests/          # Core engine tests
├── rete_smoke.rs               # Basic RETE functionality
├── push_smoke.rs               # Push transport (actor consumption)
├── pull_smoke.rs               # Pull transport (lookup queries)
├── compose_smoke.rs            # Composed lookups
└── types_smoke.rs              # Type serialization round-trips

crates/phronesis-mcp/tests/     # MCP server tests
├── features/                   # BDD-style feature tests (runner: bdd.rs)
│   ├── coverage-evidence.feature   # steps in bdd/coverage_steps.rs
│   ├── facts_management.feature
│   ├── hooks.feature
│   ├── markdown_extraction.feature
│   ├── rule_firing.feature
│   └── rules_management.feature
├── action_log_integration.rs   # Log file operations
├── hook_integration.rs         # Hook behavior
├── init_integration.rs         # Project initialization
├── kalpa_integration.rs        # `phr-mcp kalpa` start/end/show and its counts
├── lifecycle_state.rs          # Correlation state files, locking, session rotation
├── lifecycle_classify.rs       # Prompt mode classification (fresh/mid_turn/correction), interrupt inference
├── lifecycle_concurrency.rs    # Concurrent hook processes against the shared state files
├── lifecycle_outcome.rs        # Commit detection from HEAD movement in a temp git repo
├── unit_cli_integration.rs     # `phr-mcp unit` start/end/show, --spec and --bug
├── save_rules_integration.rs   # Rule persistence
├── section_context_integration.rs # Section context flow
├── syntax_integration.rs       # AST predicates
├── extraction.rs               # Markdown extraction
└── security_tests.rs           # Security edge cases
```

### Writing Tests

**Unit tests:** Use `cargo test -p phronesis` or `cargo test -p phronesis-mcp`

**BDD tests:** Add to `crates/phronesis-mcp/tests/features/*.feature`. The runner is strict: a failed, skipped, or undefined step fails `cargo test`, so every new step needs a definition in `tests/bdd.rs` (or a module under `tests/bdd/`).

**Integration tests:** Add to `crates/phronesis-mcp/tests/*_integration.rs`

### Benchmarking

```bash
# Run criterion benches
cargo bench -p phronesis

# Profile specific scenarios
cargo run --example profile_assert_fact -p phronesis
cargo run --example profile_audit -p phronesis-mcp
```

---

## Documentation

Documentation lives in one canonical hierarchy under `docs/` — tutorials, guides, reference, architecture, decisions, specs, contributing, archive — indexed from [`docs/README.md`](docs/README.md). When changing documentation or documented public behavior, use the `maintain-phronesis-docs` skill (`.agents/skills/maintain-phronesis-docs/SKILL.md`) and follow the policy in [`docs/contributing/documentation.md`](docs/contributing/documentation.md) (categories, spec lifecycle statuses, historical notices, `docs/migration-map.json` for every move). Decisions (ADRs) are canonical in `docs/decisions/`; see [docs/decisions/README.md](docs/decisions/README.md).

### Primary Sources

| Document | Purpose |
|----------|---------|
| `README.md` | Project overview, quick start |
| `docs/guides/FOR_AGENTS.md` | Discovery guide for agents evaluating Phronesis as a tool |
| `crates/phronesis-mcp/CLAUDE.md` | CLI reference, hook details, pack descriptions |
| `crates/phronesis-mcp/docs/PATTERNS-WORKFLOW.md` | Working with patterns-guide rules |
| `crates/phronesis-mcp/docs/RUST-PATTERNS-GUIDE.md` | Rust coding standards (source for `extract_rules`) |
| `docs/specs/SPEC-god-file-decomposition.md` | File size exemptions and decomposition plan |
| `docs/specs/SPEC-next-round-perf.md` | Performance items, verified vs. false leads |
| `crates/phronesis/README.md` | Core engine overview |

### Generated Documentation

GitHub Pages: https://awaterma.github.io/phronesis/

- **Explainer** - Technical essay on RETE algorithm and design intent
- **Catalogue** - Visual reference of starter rules with rationale
- **Command Reference** - CLI surface and hook wiring details

---

## Versioning & Releases

Current version: see `[workspace.package]` version in `Cargo.toml`

Releases are automated by **release-plz** (see `docs/contributing/RELEASING.md`):
conventional commits on `main` drive a Release PR; merging it publishes
all nine crates via crates.io trusted publishing and tags each one
`<package>-v<version>` (one shared version, per-package tags).
Still manual: hand-written CHANGELOG.md entry, `phr-mcp catalogue`
regeneration if pack rules changed, and conventional-commit-shaped PR
titles (squash merges).

**Semver (pre-1.0):**
- **MINOR** (`0.X.0`) - New features (subcommand, pack, hook surface, user-visible)
- **PATCH** (`0.X.Y`) - Bug fixes, internal refactors, doc-only, rule pack tweaks
- **MAJOR** (`1.0.0`) - First "production ready" release

**After each release:**
```bash
# Rebuild and reinstall the local binary hooks invoke
cargo install --path crates/phronesis-mcp

# Verify installed version
phr-mcp --version
```

---

## MCP Tools Reference

The `phr-mcp serve` command exposes these tools:

| Tool | Purpose | Return Type |
|------|---------|-------------|
| `add_rule` | Add a rule to RETE network | `CallToolResult` |
| `list_rules` | List all rules | `{ "rules": [...] }` |
| `get_rule` | Get single rule by ID | `{ "rule": {...} }` |
| `remove_rule` | Remove rule by ID | `CallToolResult` |
| `add_predicate_provider` | Validate and create a Rhai LHS fact provider | `CallToolResult` |
| `list_predicate_providers` | List project predicate providers | `{ "providers": [...] }` |
| `get_predicate_provider` | Read one predicate provider | `{ "name", "script" }` |
| `test_predicate_provider` | Dry-run a provider against a normalized event | `{ "facts": [...] }` |
| `remove_predicate_provider` | Remove a predicate provider | `CallToolResult` |
| `extract_rules` | Extract rules from markdown | `CallToolResult` |
| `save_rules` | Persist in-memory rules to disk | `CallToolResult` |
| `load_rules_file` | Load rules from disk | `CallToolResult` |
| `assert_fact` | Assert fact into working memory; refuses the host-owned `observed_effect` predicate | `CallToolResult` |
| `retract_fact` | Retract fact by ID | `CallToolResult` |
| `observe_effect` | Run a configured observer (`.phronesis/observers.json`) and record the host-owned `observed_effect(operation, binding, state)` fact | `{ "observer", "operation", "binding", "state", "receipt", "reason" }` |
| `list_facts` | List all facts | `{ "facts": [...] }` |
| `get_fact` | Get single fact by ID | `{ "fact": {...} }` |
| `fire_rules` | Fire all pending rules | `{ "actions_fired": N, "consequences": [...], "guard_errors": [...] }` |
| `check_constraints` | Check active constraint consequences | `{ "constraint_violations": [...] }` |
| `get_consequences` | Get accumulated consequences | `{ "consequences": [...] }` |
| `get_agenda` | Get pending agenda items | `{ "agenda": [...] }` |
| `clear_consequences` | Clear accumulated consequences | `{ "success": true }` |
| `set_section_context` | Set markdown section context | `{ "success": true }` |
| `clear_section_context` | Clear section context | `{ "success": true }` |
| `get_action_log` | Read action log entries | `{ "entries": [...] }` |
| `get_stats` | Get per-rule statistics | `{ "rules": [...] }` |
| `audit_codebase` | Scan project for violations | `{ "per_rule": [...] }` |
| `get_debt_trend` | Get debt-over-time from audit snapshots | `{ "trend": [...] }` |
| `query_code_graph` | Query structural graph relations | `{ "results": [...] }` |
| `get_test_evidence` | Look up an exact function ID | `{ "schema_version": 1, "function": "...", "function_status": "...", "graph": {...}, "coverage": {...}, "evidence": [...] }` |
| `get_code_graph_status` | Inspect graph freshness, generation, and binding state | `{ "status": "fresh|stale|outdated|missing", ... }` |
| `rebuild_code_graph` | Rebuild the server-rooted derived graph and reconcile bindings | `{ "status": "fresh", "generation": N, ... }` |
| `list_language_packs` | List built-in and installed starter language packs (same inventory as `phr-mcp pack list --json`) | `CallToolResult` |
| `get_journey` | Journey facts; optional `include_lifecycle` (default `false`) adds lifecycle records, never prompt text | `[...]`, or `{ "facts": [...], "lifecycle": [...] }` |
| `submit_suggestion` | Set the explicit work item; optional `spec` / `bug_id` record a `unit_start` through the same path as `phr-mcp unit start` | `CallToolResult` |
| `list_emitted_capsules` | List rule-emitted durable context capsules | `CallToolResult` |
| `acknowledge_emitted_capsule` | Acknowledge delivery of a next_interaction emitted capsule; idempotent | `CallToolResult` |
| `retract_emitted_capsule` | Retract a rule-emitted durable context capsule; idempotent | `CallToolResult` |
| `get_drift` | Detect drift between written guidance and enforced rules across every corpus | `CallToolResult` |
| `query_ownership_evidence` | Explain the indexed Rust ownership evidence for a function | `CallToolResult` |
| `get_confidence` | Report the confidence band and grounded signals for the open work unit | `{ "subject", "band", "signals" }` |
| `select_tests` | Tests relevant to the uncommitted change (same selection as `coverage select --json`); optional `change`, `limit` (default 100) | `{ "changed_functions", "tests", "total_tests", ... }` |
| `set_property_status` | Transition a property's status (the promotion act); requires `because` | `CallToolResult` |

---

## Known Limitations

1. **No TMS (Truth Maintenance System)** - Derived facts don't automatically retract when premises change. Design choice: current use case (hook-time validation) doesn't need it.

2. **String allocation** - Predicates and IDs use `String` instead of `SmolStr`/interning. Premature optimization until malloc-profile shows it's dominant.

3. **Single-threaded** - No `tokio::spawn`/`thread::spawn` against engine. The `Arc<Mutex<ReteNetwork>>` is a single mutex protecting everything.

4. **Beta token copying** - `Token.wmes: Vec<WME>` uses deep copy. Could switch to `Vec<Arc<WME>>` for large preloads.

5. **Binding `.ok()` swallowing** - Four sites silently drop binding conflicts. Benign in current workloads, but could cause subtle bugs with complex rules.

---

## Contributing

### Before Committing

```bash
# 1. Run tests
cargo test --workspace

# 2. Run clippy
cargo clippy --workspace -- -D warnings

# 3. Format code
cargo fmt --all
```

### Before Opening a Pull Request

Run the `maintain-phronesis-docs` skill
(`.agents/skills/maintain-phronesis-docs/SKILL.md`) for every pull request and
include the documentation changes it calls for. The local
`warn-docs-skill-before-pr` and `warn-docs-skill-for-next-pr` hook rules remind
agents when no `scripts/check-docs.sh` run is recorded; they do not prove the
skill was followed. See the
[decision](docs/decisions/2026-12-31-docs-skill-before-pull-requests.md).

### Code Review Checklist

- [ ] Tests pass (`cargo test --workspace`)
- [ ] Clippy passes (`cargo clippy --workspace -- -D warnings`)
- [ ] Code formatted (`cargo fmt --all`)
- [ ] Performance profiled if changing hot paths (`profile_assert_fact.rs`, `profile_audit.rs`)
- [ ] Documentation updated (README, CLAUDE.md, AGENTS.md)
- [ ] Version bumped if user-visible change (see Versioning section)

### Breaking Changes

If a change breaks the wire format (JSON schema for MCP tools, disk format for rules.json), increment MINOR version and document in release notes.

---

## Quick Reference

### Common Agent Tasks

| Task | Command |
|------|---------|
| Build | `cargo build --workspace` |
| Test | `cargo test --workspace` |
| Lint | `cargo clippy --workspace -- -D warnings` |
| Format | `cargo fmt --all` |
| Profile assert | `cargo run --example profile_assert_fact -p phronesis` |
| Profile audit | `cargo run --example profile_audit -p phronesis-mcp` |
| Run bench | `cargo bench -p phronesis` |
| CLI help | `phr-mcp --help` |
| Project init | `phr-mcp init --packs llm,rust` |
| Audit | `phr-mcp audit --fail-on block` |
| Stats | `phr-mcp stats --rule no-unwrap-in-src` |
| Trend | `phr-mcp trend --rule no-unwrap-in-src` |

### MCP Tools (when server is running)

| Tool | Use |
|------|-----|
| `add_rule` | Add new enforcement rule |
| `extract_rules` | Extract rules from markdown guide |
| `assert_fact` | Inject fact for rule evaluation |
| `fire_rules` | Trigger rule evaluation |
| `get_action_log` | Review hook decisions |
| `audit_codebase` | Scan project for violations |
| `get_stats` | Per-rule activity summary |
| `get_code_graph_status` | Inspect graph freshness and binding state |
| `get_test_evidence` | Explain direct calls, static paths, binary reach and recorded execution |
| `rebuild_code_graph` | Rebuild graph state without shell access |

---

*Last updated: 2026-12-16*
*Based on phronesis v0.43.0*
