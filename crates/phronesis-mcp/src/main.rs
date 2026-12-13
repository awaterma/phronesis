//! `phr-mcp` CLI entry point.
//!
//! Clap declares every subcommand on one `Command` enum so `--help`
//! lists them coherently and `main()` dispatches each. Keeping the
//! whole CLI surface in one file mirrors how typical Rust binaries
//! are structured; splitting per-subcommand would scatter the
//! `Command` enum and break the single dispatch site.
//!
//! phronesis-allow: audit-file-loc-high (coherent CLI surface — all
//! subcommand declarations + dispatch live together by design)

use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};

use phronesis_mcp::{hook, init, migrate_extracted, scrub_payload, server};

/// ISO-8601 date string for the local clock (YYYY-MM-DD). Uses chrono,
/// which is already a phronesis-mcp dep (clock_facts).
fn today_iso() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}
use rmcp::{ServiceExt, transport::stdio};

#[derive(Parser)]
#[command(
    name = "phr-mcp",
    version,
    about = "MCP server for the phronesis RETE rules engine"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum SealCmd {
    /// Report whether the sealed runtime state is intact (exit 1 when not).
    Status,
    /// Accept the runtime state and the governance files as they are now.
    ///
    /// Clears any recorded tamper, re-pins the governance files, and removes
    /// a seal or pin that scope.json no longer asks for. Needed after: a
    /// governance file was edited by hand; the project was copied, moved or
    /// restored from a backup (the seal is kept outside the project, filed
    /// under its path, so the copy has state and no seal); or sealing was
    /// switched on for a project that already has a log.
    Reset,
}

/// `phr-mcp log` subcommands (git-anchored append-only action log).
///
/// `status` and plain `verify` are the core lane's. `push` and
/// `verify --remote <name>` are the remote lane's addition.
#[derive(Subcommand)]
enum LogCmd {
    /// Report the chain ref, head commit, sequence number, and opt-in state.
    Status,
    /// Compare `log.jsonl` (and its rotated predecessor) against the chain.
    /// With `--remote <name>`, instead compare the local chain against
    /// that remote's copy of the same ref.
    Verify {
        /// Compare against this remote's copy of the chain ref instead of
        /// comparing the local file against the local chain.
        #[arg(long)]
        remote: Option<String>,
    },
    /// Push this work tree's chain ref to `<remote>`, under the same ref
    /// name. Never forces; a remote that refuses non-fast-forward updates
    /// rejects a rewritten chain.
    Push {
        /// The git remote to push to (e.g. `origin`).
        remote: String,
    },
}

#[derive(Subcommand)]
enum Command {
    /// Start the MCP stdio server (default)
    Serve,
    /// PreToolUse hook: validate proposed Edit/Write against rules
    PreCheck,
    /// PostToolUse hook: validate completed Edit/Write against rules
    PostCheck,
    /// SessionStart hook: emit `additionalContext` JSON summarizing the
    /// active phronesis rules. Exit 0 with empty stdout when no rules file
    /// is present. Wired by `init` into `.claude/settings.local.json` and
    /// `.gemini/settings.json`.
    SessionContext,
    /// UserPromptSubmit (Claude) / BeforeAgent (Gemini) hook: emit
    /// `additionalContext` JSON summarizing the last few hook decisions.
    /// Exit 0 with empty stdout when there's nothing recent to report.
    #[command(name = "interaction-context", alias = "turn-context")]
    InteractionContext {
        /// Number of recent log entries to consider. Default 5.
        #[arg(long, default_value_t = 5)]
        last: usize,
    },
    /// Render Prometheus metrics derived from `.phronesis/log.jsonl`.
    ///
    /// Built in by default (the `metrics` cargo feature). With no `--listen`, writes one
    /// scrape to stdout (or `--out FILE`, atomically) — the shape node_exporter's
    /// textfile collector expects. With `--listen`, runs as a standalone
    /// exporter serving `/metrics` until interrupted.
    Metrics {
        /// Serve `/metrics` on this address instead of printing once.
        #[arg(long, value_name = "ADDR")]
        listen: Option<String>,
        /// Only consider log entries newer than this window, e.g. `24h`, `7d`.
        #[arg(long)]
        since: Option<String>,
        /// Cap on distinct `rule_id` label values; the rest fold into
        /// `__other__`.
        #[arg(long, default_value_t = 100)]
        max_rule_series: usize,
        /// Write the scrape to this file (temp + rename) instead of stdout.
        #[arg(long, value_name = "FILE")]
        out: Option<String>,
    },
    /// Print a per-rule summary of recent hook activity from
    /// `.phronesis/log.jsonl`. Default output is a terminal table; pass
    /// `--json` for machine-readable output. Read-only, never errors loudly.
    Stats {
        /// Window to consider. Examples: `30m`, `24h`, `7d`, `2w`. Default
        /// is all time. Unparseable input falls back to all time with a
        /// stderr warning.
        #[arg(long)]
        since: Option<String>,
        /// Show only this rule.
        #[arg(long)]
        rule: Option<String>,
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Restrict the lifecycle section to one kalpa (see `phr-mcp kalpa`).
        #[arg(long, value_name = "NAME")]
        kalpa: Option<String>,
    },
    /// Report the confidence band (high/medium/low) and the grounded signals
    /// (compile / tests / known-bug) for the open work unit, or `--subject
    /// <id>`. Read-only; reflects `.phronesis/outcomes/`. See
    /// `docs/specs/SPEC-confidence-scoring.md`.
    Confidence {
        /// Report on a specific subject id instead of the open work unit.
        #[arg(long)]
        subject: Option<String>,
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Record a confidence signal explicitly for the open work unit — the
    /// escape hatch when a test runner has no toolchain definition (see
    /// `phr-mcp toolchains`) or ran outside the hook. Journals the same
    /// outcome the post-check hook would have, so `confidence` and the
    /// commit gate see it identically. Requires the `confidence` pack.
    Signal {
        #[command(subcommand)]
        action: Option<SignalAction>,
        /// Which signal: `compile` or `tests` (bare form).
        name: Option<String>,
        /// The outcome: `pass` or `fail` (bare form).
        #[arg(value_parser = ["pass", "fail"])]
        outcome: Option<String>,
    },
    /// List active toolchain definitions (built-in + project).
    /// Shows ID, source, match patterns, and active signal refinements.
    Toolchains {
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Render the `journey_*` facts a derivation pass would assert against
    /// the current `.phronesis/journey/events.jsonl` and `.phronesis/rules.json`
    /// — a "why did this fire" view. Default output is a terminal table; pass
    /// `--json` for machine-readable output. `--explain <rule-id>` filters to
    /// the facts that specific rule references.
    Journey {
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Filter facts to those a specific rule references.
        #[arg(long, value_name = "RULE-ID")]
        explain: Option<String>,
        /// Show only lifecycle records (sub-agent start/stop, prompts,
        /// interrupts, turn stops, commits) instead of derived facts.
        #[arg(long)]
        lifecycle: bool,
        /// List the prompts recorded as corrections (a prompt that followed an
        /// interrupt), oldest first, with their scrubbed text.
        #[arg(long)]
        corrections: bool,
    },
    /// Audit the project tree against opted-in rules. Reports per-rule
    /// violation counts with the affected files and line numbers. Default
    /// output is a terminal table; pass `--json` for machine-readable output.
    /// Exits 0 by default; use `--fail-on warn` or `--fail-on block` to set
    /// a non-zero exit when violations of that level (or higher) exist.
    Audit {
        /// Show only this rule (expands per-file detail with line numbers).
        #[arg(long)]
        rule: Option<String>,
        /// Restrict scan to a subdirectory (default: project root).
        #[arg(long)]
        path: Option<PathBuf>,
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Exit 1 if violations of this level (or higher) exist. `block`
        /// fails only on blocked violations; `warn` fails on either.
        #[arg(long)]
        fail_on: Option<String>,
    },
    /// Show debt-over-time by diffing the most recent `audit_codebase`
    /// snapshots in the action log. Read-only; always exits 0.
    Trend {
        /// Most-recent N snapshots. Default 5.
        #[arg(long)]
        last: Option<u32>,
        /// Window (e.g. `30d`); overrides `--last` when set. Same values as `values --since`.
        #[arg(long)]
        since: Option<String>,
        /// Restrict to a single rule.
        #[arg(long)]
        rule: Option<String>,
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Detect drift between CLAUDE.md imperatives and the current rule
    /// pack. Heuristic: extracts bullets like "Don't X" / "Always Y" /
    /// "Prefer Z" and matches them against rule contents by token
    /// overlap. Output flags candidates with no confident rule match.
    /// Read-only; always exits 0.
    // `drift` is no longer an alias here: it is now the canonical
    // multi-source command below. Leaving the alias would silently widen
    // `phr-mcp drift` from one corpus to four.
    #[command(name = "claude-md-drift")]
    ClaudeMdDrift {
        /// Project root (defaults to current directory).
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Detect drift between written guidance and enforced rules across
    /// every corpus. Read-only; always exits 0 unless `--source` is
    /// invalid.
    Drift(DriftArgs),
    /// Bring an existing `.phronesis/durable.md` up to the current shipped
    /// template. Rewrites only a file that matches a known prior template
    /// verbatim; a customized file is reported and left alone. The prior
    /// content is preserved at `durable.md.bak`.
    MigrateDurable {
        /// Path to durable.md (defaults to <project root>/.phronesis/durable.md).
        path: Option<PathBuf>,
        /// Report what would change; write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Convert a rules.json file from the v1 (predicate/args/action_type)
    /// shape to the v2 (when/then/predicate-as-key) shape. Preserves `or`
    /// clauses on disk (does not expand them). Idempotent.
    #[command(name = "migrate-rules")]
    MigrateRules {
        /// Path to the rules.json file to convert.
        path: PathBuf,
        /// Print the converted JSON to stdout; write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Exit 0 if already v2, 1 if v1 (no writes). For CI gating.
        #[arg(long)]
        check: bool,
    },
    /// Rewrite pre-0.14.0 `extract_rules` output in a rules.json: strip
    /// bracketed metadata prefixes ([pattern], [anti_pattern], ...), demote
    /// `block` to `warn`, and demote to `log` rules the Rust pack already
    /// enforces structurally. Idempotent. Backs up to rules.json.bak.
    #[command(name = "migrate-extracted-rules")]
    MigrateExtractedRules {
        /// Path to the rules.json file to rewrite.
        path: PathBuf,
        /// Print the migrated JSON to stdout; write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Regenerate the rule catalogue page from the shipped default packs.
    /// Rewrites the content between the GENERATED RULES markers in-place;
    /// run from the repo root (default --out docs/catalogue.html).
    Catalogue {
        /// Path to the catalogue HTML file to rewrite.
        #[arg(long, default_value = "docs/catalogue.html")]
        out: PathBuf,
    },
    /// Detect drift between Claude Code's auto-memory store and the
    /// phronesis rule pack / durable directives file. Classifies each
    /// memory by frontmatter `metadata.type` and scores it against
    /// existing rules and `durable.md` by token overlap. Surfaces
    /// actionable memories without rule coverage and ambient memories
    /// without durable.md coverage. Read-only; always exits 0.
    #[command(name = "memory-drift")]
    MemoryDrift {
        /// Project root (defaults to current directory).
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Memory directory override. Defaults to
        /// `~/.claude/projects/<encoded-cwd>/memory/`.
        #[arg(long)]
        memory_dir: Option<PathBuf>,
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Emit draft phronesis-rule JSON for each uncovered actionable
        /// memory, on stderr. Drafts include a `// TODO: pick a substring`
        /// placeholder for the condition predicate — the operator picks
        /// the right predicate after review.
        #[arg(long)]
        suggest: bool,
    },
    /// Detect drift between ADR-style decision documents (canonical
    /// `docs/decisions/`, legacy `.phronesis/wiki/decisions/`) and the
    /// current rule pack. Heuristic — explicit `enforces:` frontmatter
    /// lookups beat Jaccard fallback. Read-only; always exits 0 on success.
    #[command(name = "wiki-drift")]
    WikiDrift {
        /// Project root (defaults to current directory).
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Override the decisions directory (relative to the current directory).
        /// Otherwise use the local decision store if configured, then the
        /// canonical and legacy project locations. Only this explicit CLI
        /// command consults the private store; automatic drift does not.
        #[arg(long)]
        wiki_dir: Option<PathBuf>,
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Emit draft v2 rule JSON for each uncovered decision, on stderr.
        #[arg(long)]
        suggest: bool,
    },
    /// Wiki-related helpers (scaffold a new ADR-style decision page).
    Decision {
        #[command(subcommand)]
        cmd: DecisionCmd,
    },
    /// Inspect and measure token-aware durable context.
    Context {
        #[command(subcommand)]
        cmd: ContextCmd,
    },
    /// Structural code-graph helpers. The graph at `.phronesis/graph.jsonl`
    /// is derived, gitignored state; rebuild it after `git checkout`, `git
    /// mv`, or a rebase, which bypass the PostToolUse sensor.
    Graph {
        #[command(subcommand)]
        cmd: GraphCmd,
    },
    /// Install and inspect starter language packs
    /// (`.phronesis/packs/<id>/`): validated manifest, bounded assets,
    /// optional structural queries/Rhai adapter, rules, and toolchains.
    Pack {
        #[command(subcommand)]
        cmd: PackCmd,
    },
    /// Classify authored configuration, rebuildable caches, local history,
    /// backups, and sensitive captures under `.phronesis`.
    State {
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit JSON instead of a human-readable table.
        #[arg(long)]
        json: bool,
    },
    /// Conservatively remove rebuildable local state. Journals, captures,
    /// rules, decisions, and backups are never removed.
    Clean {
        /// Remove graph.jsonl, graph.index, and bindings.json.
        #[arg(long, required = true)]
        cache: bool,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Provision local `.phronesis/` state from the tracked presets in
    /// `config/phronesis/`. Missing files are written; customized local
    /// files are reported as conflicts and preserved; re-runs are no-ops.
    /// Also ensures the anchored `/.phronesis/` ignore policy.
    Provision {
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Print what would be done without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// One-command setup for a project. Writes hook config, MCP server
    /// registration, a starter rules file, and updates .gitignore.
    /// Also reachable as `setup` and `configure`.
    #[command(alias = "setup", alias = "configure")]
    Init {
        /// Project root (defaults to current directory).
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Comma-separated starter packs. Available: base, llm, rust, rhai,
        /// python, typescript, swift, lua, cue, json, yaml, helm3, confidence,
        /// journey, context, structural, none. Every selection except `none`
        /// automatically includes every language-agnostic base pack, so select
        /// only the additional language packs you need (e.g. "rust" or "lua").
        /// The `llm` pack carries deflection rules that catch LLM-bad-behavior
        /// disclaimers and unverified completion claims; it is independent of
        /// language. Language packs carry only language-specific enforcement and
        /// are deliberately NOT in `base`: several match raw substrings gated
        /// only by path, so composing every language at once produces cross-
        /// language false positives. The `confidence` pack adds the commit-
        /// gating rules plus a .phronesis/confidence.json configuration and a
        /// .phronesis/bugs.json registry. The `journey` pack scaffolds
        /// .phronesis/journey.json for project-defined cross-call taggers;
        /// projects add the journey_* rules they need. The `context` pack
        /// provides bounded durable context and static situational capsules,
        /// and replaces the generated durable.md with a compact kernel when no
        /// durable file exists yet.
        #[arg(long, default_value = "base")]
        packs: String,
        /// Deprecated alias for --packs. Single value; auto-composed with
        /// `llm` for backward compatibility with the pre-pack-split CLI.
        #[arg(long, hide = true)]
        language: Option<String>,
        /// Overwrite existing rules.json (backed up to rules.json.bak)
        #[arg(long)]
        force: bool,
        /// Print what would be done without writing anything
        #[arg(long)]
        dry_run: bool,
        /// Sync starter rules and their baseline, preserving local edits. Skip
        /// hook config, MCP registration, and .gitignore. --force replaces rules.
        #[arg(long)]
        rules_only: bool,
        /// Only touch hook config. Skip rules.json and .gitignore. Use to
        /// refresh hook wiring without disturbing the rules pack.
        #[arg(long)]
        hooks_only: bool,
    },
    /// Register the phronesis MCP server at user scope (~/.claude.json) so it's
    /// available in every project without per-project .mcp.json. One-time
    /// setup; idempotent. Use `init` per-project for hooks and starter rules.
    Install {
        /// Print what would be done without writing anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove the phronesis MCP server from user-scope registration.
    /// Project-level config is not touched.
    Uninstall {
        /// Print what would be done without writing anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Anonymize a captured payload file for committing as a fixture.
    ///
    /// Rewrites $HOME paths, the username, session ids, and transcript paths;
    /// leaves project-internal content verbatim. Prints scrubbed JSONL to
    /// stdout, or rewrites in place (with a .bak backup) under --write.
    /// After anonymizing, residual-risk detectors flag credential-bearing
    /// URLs, private-key headers, token/secret assignments, secret-suggesting
    /// environment keys, and absolute paths outside the placeholder roots
    /// (errors: nonzero exit, nothing written — not even the backup), plus
    /// email addresses and digit-less possible tokens (warnings on stderr,
    /// exit 0). Diagnostics truncate matched text; suspected secrets are
    /// never echoed in full. Raw JSON input is accepted by default; shape
    /// recognition is a parsing convenience, not a safety guarantee.
    ///
    /// scrub-payload performs deterministic anonymization and detects several
    /// common leak classes. It is not a proof that arbitrary source or
    /// command content contains no secrets. Review scrubbed fixtures before
    /// committing them.
    ScrubPayload {
        /// Capture file (JSONL from PHRONESIS_CAPTURE_DIR) or a single-JSON fixture.
        path: PathBuf,
        /// Rewrite the file in place, backing up the original to <path>.bak.
        #[arg(long)]
        write: bool,
        /// Home directory to scrub (defaults to $HOME).
        #[arg(long)]
        home: Option<String>,
        /// Project root whose paths map to /home/dev/project (defaults to CWD).
        #[arg(long)]
        project_root: Option<String>,
    },
    /// Codex hook adapter — reads a Codex hook JSON payload from stdin and
    /// writes a Codex-specific JSON response to stdout.
    ///
    /// The current event is decoded from stdin's `hook_event_name`. An
    /// optional event argument remains for manual smoke tests.
    ///
    /// Supported tools: `Bash` (command text) and `apply_patch` (patch
    /// parsing). MCP calls and other tools are allowed without comment.
    CodexHook {
        /// The Codex hook event name. The event from stdin takes precedence
        /// when available.
        #[arg(default_value = "PreToolUse")]
        event: String,
    },
    /// Claude Code lifecycle hook adapter — reads a Claude Code hook JSON
    /// payload from stdin and writes one JSON object to stdout.
    ///
    /// Handles `UserPromptSubmit`, `SessionStart`, `SessionEnd`,
    /// `SubagentStart`, `SubagentStop`, and `Stop`, plus Gemini CLI's
    /// `BeforeAgent` / `AfterAgent`. `PreToolUse` / `PostToolUse` delegate to
    /// `pre-check` / `post-check` unchanged.
    ClaudeHook {
        /// The hook event name. The event from stdin takes precedence when
        /// available.
        #[arg(default_value = "UserPromptSubmit")]
        event: String,
    },
    /// Inspect or reset the runtime-state seal (`"seal_state": true` in
    /// `.phronesis/scope.json`). `reset` is for a human who has reviewed the
    /// change; it accepts the state as it is now.
    ///
    /// The seal lives outside the project, filed under the project's path.
    /// State with no seal for its path blocks every tool call until
    /// `seal reset`, which also happens, honestly, when a sealed project is
    /// copied, moved or restored from a backup.
    Seal {
        #[command(subcommand)]
        cmd: SealCmd,
    },
    /// Inspect or verify the git-anchored append-only action log chain
    /// (`"git_log": true` in `.phronesis/scope.json`).
    Log {
        #[command(subcommand)]
        cmd: LogCmd,
    },
    /// Name the theme (kalpa) the current run of sessions belongs to.
    Kalpa {
        #[command(subcommand)]
        cmd: Option<phronesis_mcp::lifecycle::kalpa_cli::KalpaCmd>,
    },
    /// Name the work item (unit) an agent is building, and report on it.
    Unit {
        #[command(subcommand)]
        cmd: phronesis_mcp::lifecycle::unit_cli::UnitCmd,
    },
    /// Manage the coverage evidence store (SPEC-coverage-evidence).
    Coverage {
        #[command(subcommand)]
        cmd: CoverageCmd,
    },
    /// Read-only diagnosis of hook wiring and rules for a project. Never
    /// writes to disk and never shells out to configured commands.
    ///
    /// With `--probe`, additionally runs a real allow/block check: this
    /// executable (`std::env::current_exe`) against a temporary, isolated
    /// fixture carrying one known rule — never the real project's rules,
    /// log, or journal. Probe evidence is reported separately from the
    /// plain checks and is never promoted to a claim about the real
    /// project's hook wiring or host trust state.
    Doctor {
        /// Project root to diagnose (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Host whose hook config to inspect. Only `claude` is understood
        /// today; other values report `not_observed` rather than a guess.
        #[arg(long, default_value = "claude")]
        host: String,
        /// Also run the temporary-fixture allow/block probe.
        #[arg(long)]
        probe: bool,
        /// Emit JSON instead of a human-readable report.
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Subcommand, Debug)]
enum CoverageCmd {
    /// Collect real coverage (cargo-llvm-cov, not tarpaulin) and import it.
    ///
    /// Normalizes llvm-cov JSON exports into per-test hit records validated
    /// against the region map, then imports them into the evidence store at
    /// the current HEAD revision. With `--bins`, runs each listed test
    /// binary's tests in isolation under coverage first (per-test attribution
    /// by isolation, SPEC §2/§8).
    ///
    /// Refuses when tracked files differ from HEAD (staged or unstaged;
    /// untracked files and `.phronesis/` state are ignored), since the
    /// evidence would carry a revision that did not produce it. Applies to
    /// `--from-dir` too: it stamps HEAD and reads region maps from the tree.
    ///
    /// `--tool pytest-cov` emits Python per-test lcov collection, `--tool
    /// js-cov` emits JavaScript/TypeScript per-test lcov collection under
    /// vitest, jest, or `node --test` (runner detected from `package.json`,
    /// `--runner` overrides), and `--tool lua-cov` emits Lua per-test lcov
    /// collection under busted and luacov (entries from the graph's
    /// defines_test ids); none of them run cargo.
    Collect {
        /// Select a collector tool (`pytest-cov` enables Python collection,
        /// `swift-cov` SwiftPM collection, `java-cov` Maven/Gradle
        /// collection, `js-cov` JavaScript/TypeScript collection,
        /// `lua-cov` Lua collection under busted/luacov).
        #[arg(long)]
        tool: Option<String>,
        /// Build runner override: `mvn` or `gradle` for `--tool java-cov`
        /// (detected from the build files when absent); `vitest`, `jest`,
        /// or `node` for `--tool js-cov` (detected from `package.json`).
        #[arg(long, value_parser = ["mvn", "gradle", "vitest", "jest", "node"])]
        runner: Option<String>,
        /// Print the collection script (pytest-cov / swift-cov / java-cov /
        /// js-cov / lua-cov) for a devcontainer.
        #[arg(long)]
        emit_script: bool,
        /// Output directory for per-test lcov / JaCoCo files.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Import llvm-cov JSON exports already collected under this dir
        /// (files named cov-<bin>-<test>.json) instead of running cargo.
        #[arg(long)]
        from_dir: Option<PathBuf>,
        /// Test binaries to run in isolation (e.g. coverage_hydrate,
        /// properties_hydrate). Defaults to the machinery test set.
        #[arg(long, value_delimiter = ',')]
        bins: Vec<String>,
        /// Collect even though tracked files differ from HEAD. The evidence
        /// is still stamped HEAD; a warning names the modified files.
        #[arg(long)]
        allow_dirty: bool,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Import a normalized per-test coverage export into the evidence store.
    Import {
        /// Path to the export JSONL file or lcov directory.
        export: PathBuf,
        /// Input format.
        #[arg(long, default_value = "jsonl", value_parser = ["jsonl", "lcov-dir", "jacoco-dir"])]
        format: String,
        /// Evidence tool name (required for lcov-dir).
        #[arg(long)]
        tool: Option<String>,
        /// Identity for one isolated per-test LCOV report with empty TN (never a combined report).
        #[arg(long)]
        test_id: Option<String>,
        /// Explicit workspace prefix to strip from LCOV SF paths, e.g. my_workspace.
        #[arg(long)]
        workspace_prefix: Option<String>,
        /// Permit a dirty host tree (manifest hashes still must match).
        #[arg(long)]
        allow_dirty: bool,
        /// Import without a manifest, marking evidence unverified.
        #[arg(long)]
        no_manifest: bool,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Select tests relevant to the current change (SPEC §7 / A6).
    ///
    /// Union of tests hitting changed regions (dynamic coverage store) and
    /// tests statically reaching changed functions (graph tested_by /
    /// test_reaches edges, joined through bin_reaches for tests that run a
    /// Cargo binary, when the graph is fresh). Each entry is labeled
    /// by evidence kind and carries its justifying regions.
    Select {
        /// Select by a specific change id (defaults to head:<short-sha>).
        #[arg(long)]
        change: Option<String>,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit JSON instead of a human-readable table.
        #[arg(long)]
        json: bool,
    },
}

fn handle_coverage(cmd: CoverageCmd) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use phronesis_mcp::coverage::collect;
    match cmd {
        CoverageCmd::Collect {
            tool,
            runner,
            emit_script,
            out,
            from_dir,
            bins,
            allow_dirty,
            path,
        } => {
            let root = std::env::current_dir()?.join(&path);
            let root = root.canonicalize().unwrap_or(root);
            if runner.is_some() && !matches!(tool.as_deref(), Some("java-cov") | Some("js-cov")) {
                anyhow::bail!("--runner is only valid with --tool java-cov or --tool js-cov");
            }
            if tool.as_deref() == Some("js-cov") {
                use phronesis_mcp::coverage::collect_js::{self, JsRunner};
                use phronesis_mcp::coverage::language::typescript;
                let runner = match runner.as_deref() {
                    Some("vitest") => JsRunner::Vitest,
                    Some("jest") => JsRunner::Jest,
                    Some("node") => JsRunner::NodeTest,
                    _ => collect_js::detect_runner(&root)?,
                };
                let graph = phronesis_mcp::graph::store::load(
                    &phronesis_mcp::graph::store::graph_path(&root),
                )
                .unwrap_or_default();
                let mut entries = Vec::new();
                for edge in graph
                    .iter()
                    .filter(|e| e.p == "defines_test" && e.a.len() == 2)
                {
                    let (file, id) = (&edge.a[0], &edge.a[1]);
                    if phronesis_mcp::coverage::language::language_for_path(file)
                        .is_none_or(|l| l.id != "typescript")
                    {
                        continue;
                    }
                    let name = typescript::runner_name(id, file).ok_or_else(|| {
                        anyhow::anyhow!(
                            "graph test id {id} does not carry the module marker of {file}"
                        )
                    })?;
                    entries.push((id.clone(), file.clone(), name));
                }
                if entries.is_empty() {
                    anyhow::bail!(
                        "the graph indexes no vitest/jest tests; run `phr-mcp graph rebuild` first"
                    );
                }
                let out = out.unwrap_or_else(|| root.join(".phronesis/js-coverage"));
                let script = collect_js::collection_script(runner, &entries, &out);
                if emit_script {
                    print!("{script}");
                    return Ok(());
                }
                let status = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(script)
                    .current_dir(&root)
                    .status()
                    .context("running js coverage collection script")?;
                if !status.success() {
                    anyhow::bail!("js coverage collection script failed ({status})");
                }
                return Ok(());
            }
            if tool.as_deref() == Some("java-cov") {
                let selected = runner
                    .as_deref()
                    .map(phronesis_mcp::coverage::collect_java::read_runner_arg)
                    .transpose()?;
                let selected =
                    phronesis_mcp::coverage::collect_java::detect_runner(&root, selected)?;
                let graph = phronesis_mcp::graph::store::load(
                    &phronesis_mcp::graph::store::graph_path(&root),
                )
                .unwrap_or_default();
                let mut entries = Vec::new();
                for edge in graph.iter().filter(|edge| {
                    edge.p == "defines_test"
                        && edge.a.get(1).is_some_and(|id| id.starts_with("java:"))
                }) {
                    let id = edge.a.get(1).expect("filtered test id");
                    let Some((_unit, tail)) =
                        id.strip_prefix("java:").and_then(|id| id.split_once("::"))
                    else {
                        continue;
                    };
                    let mut parts: Vec<&str> = tail.split("::").collect();
                    if parts.len() < 2 {
                        continue;
                    }
                    let method = parts.pop().expect("method segment");
                    let class = parts.pop().expect("class segment");
                    let qualified = if parts.is_empty() {
                        class.to_string()
                    } else {
                        format!("{}.{}", parts.join("."), class)
                    };
                    let native =
                        if selected == phronesis_mcp::coverage::collect_java::JavaRunner::Mvn {
                            format!("{qualified}#{method}")
                        } else {
                            format!("{qualified}.{method}")
                        };
                    let file = edge
                        .a
                        .first()
                        .context("Java test edge missing source path")?;
                    let module = if let Some((module, _)) = file.split_once("/src/test/java/") {
                        module
                    } else if file.starts_with("src/test/java/") {
                        "."
                    } else {
                        anyhow::bail!("Java test {file} is outside a supported src/test/java root");
                    };
                    entries.push((module.to_string(), native, id.to_string()));
                }
                if entries.is_empty() {
                    anyhow::bail!("Java graph has no defines_test ids; rebuild the graph after J0");
                }
                let out = out.unwrap_or_else(|| {
                    phronesis_mcp::coverage::collect_java::default_output(&root)
                });
                let script = phronesis_mcp::coverage::collect_java::collection_script(
                    selected, &entries, &out,
                );
                if emit_script {
                    print!("{script}");
                    return Ok(());
                }
                let status = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(script)
                    .current_dir(&root)
                    .status()
                    .context("running Java coverage collection script")?;
                if !status.success() {
                    anyhow::bail!("Java coverage collection script failed ({status})");
                }
                return Ok(());
            }
            if tool.as_deref() == Some("swift-cov") {
                let graph = phronesis_mcp::graph::store::load(
                    &phronesis_mcp::graph::store::graph_path(&root),
                )
                .unwrap_or_default();
                let entries = phronesis_mcp::coverage::collect_swift::collection_entries(&graph);
                if entries.is_empty() {
                    anyhow::bail!(
                        "graph lists no swift defines_test ids; run `phr-mcp graph rebuild`"
                    );
                }
                let out = out.unwrap_or_else(|| root.join(".phronesis/swift-coverage"));
                let script =
                    phronesis_mcp::coverage::collect_swift::collection_script(&entries, &out);
                if emit_script {
                    print!("{script}");
                    return Ok(());
                }
                let status = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(script)
                    .current_dir(&root)
                    .status()
                    .context("running swift coverage collection script")?;
                if !status.success() {
                    anyhow::bail!("swift coverage collection script failed ({status})");
                }
                return Ok(());
            }
            if tool.as_deref() == Some("lua-cov") {
                use phronesis_mcp::coverage::collect_lua;
                use phronesis_mcp::coverage::language::{language_for_path, lua};
                let graph = phronesis_mcp::graph::store::load(
                    &phronesis_mcp::graph::store::graph_path(&root),
                )
                .unwrap_or_default();
                let mut entries = Vec::new();
                for edge in graph
                    .iter()
                    .filter(|e| e.p == "defines_test" && e.a.len() == 2)
                {
                    let (file, id) = (&edge.a[0], &edge.a[1]);
                    if language_for_path(file).is_none_or(|l| l.id != "lua") {
                        continue;
                    }
                    let name = lua::runner_name(id, file).ok_or_else(|| {
                        anyhow::anyhow!(
                            "graph test id {id} does not carry the module marker of {file}"
                        )
                    })?;
                    entries.push((id.clone(), file.clone(), name));
                }
                if entries.is_empty() {
                    anyhow::bail!(
                        "the graph indexes no busted tests; run `phr-mcp graph rebuild` first"
                    );
                }
                let out = out.unwrap_or_else(|| root.join(".phronesis/lua-coverage"));
                let script = collect_lua::collection_script(&entries, &out);
                if emit_script {
                    print!("{script}");
                    return Ok(());
                }
                let status = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(script)
                    .current_dir(&root)
                    .status()
                    .context("running lua coverage collection script")?;
                if !status.success() {
                    anyhow::bail!("lua coverage collection script failed ({status})");
                }
                return Ok(());
            }
            if tool.as_deref() == Some("pytest-cov") {
                let output = std::process::Command::new("python3")
                    .args(["-m", "pytest", "--collect-only", "-q"])
                    .current_dir(&root)
                    .output()
                    .context("running python3 -m pytest --collect-only -q")?;
                if !output.status.success() {
                    anyhow::bail!(
                        "pytest collection failed: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                let nodes = phronesis_mcp::coverage::pytest::parse_collect_only(
                    &String::from_utf8_lossy(&output.stdout),
                );
                let graph = phronesis_mcp::graph::store::load(
                    &phronesis_mcp::graph::store::graph_path(&root),
                )
                .unwrap_or_default();
                let mut entries = Vec::new();
                for node in nodes {
                    let file = node.split("::").next().unwrap_or("");
                    let module = file.strip_suffix(".py").unwrap_or(file).replace('/', "::");
                    let marker = format!("::{module}::");
                    let namespace = graph
                        .iter()
                        .find(|e| e.p == "defines_test" && e.a.first().is_some_and(|f| f == file))
                        .and_then(|e| e.a.get(1))
                        .and_then(|id| id.rsplit_once(&marker).map(|x| x.0))
                        .unwrap_or("python:project");
                    if let Some(id) =
                        phronesis_mcp::coverage::pytest::graph_test_id(namespace, &node)
                    {
                        entries.push((node, id));
                    }
                }
                if entries.is_empty() {
                    anyhow::bail!("pytest collected no graph-indexed test_* functions");
                }
                let out = out.unwrap_or_else(|| root.join(".phronesis/python-coverage"));
                let script = phronesis_mcp::coverage::pytest::collection_script(&entries, &out);
                if emit_script {
                    print!("{script}");
                    return Ok(());
                }
                let status = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(script)
                    .current_dir(&root)
                    .status()
                    .context("running pytest coverage collection script")?;
                if !status.success() {
                    anyhow::bail!("pytest coverage collection script failed ({status})");
                }
                return Ok(());
            }
            let revision = match phronesis_mcp::lifecycle::outcome::git_head(&root) {
                // Checked before any test runs or store write: a dirty tree
                // would put HEAD on evidence HEAD did not produce.
                Some(head) => {
                    if let Some(warning) = collect::check_clean_tree(&root, &head, allow_dirty)? {
                        eprintln!("{warning}");
                    }
                    head
                }
                // No HEAD to misattribute to: the evidence says so.
                None => "unknown".to_string(),
            };
            let tmp = std::env::temp_dir().join(format!(
                "phronesis-collect-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
            let docs: Vec<(String, collect::LlvmCovDocument)> = match &from_dir {
                Some(dir) => {
                    let mut out = Vec::new();
                    for entry in std::fs::read_dir(dir)
                        .with_context(|| format!("reading {}", dir.display()))?
                    {
                        let p = entry?.path();
                        if p.extension().and_then(|e| e.to_str()) == Some("json") {
                            let stem = p
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or("llvm-cov:unknown")
                                .to_string();
                            let label = stem.strip_prefix("cov-").unwrap_or(&stem).to_string();
                            out.push((label, collect::read_document(&p)?));
                        }
                    }
                    println!(
                        "normalizing {} collected export(s) from {}",
                        out.len(),
                        dir.display()
                    );
                    out
                }
                None => {
                    let bins: Vec<String> = if bins.is_empty() {
                        [
                            "coverage_store",
                            "coverage_import",
                            "coverage_region_map",
                            "coverage_hydrate",
                            "coverage_gap_rules",
                            "coverage_golden",
                            "coverage_select",
                            "properties_hydrate",
                        ]
                        .iter()
                        .map(|s| s.to_string())
                        .collect()
                    } else {
                        bins.clone()
                    };
                    let mut out = Vec::new();
                    for bin in &bins {
                        for test in collect::list_tests(bin)? {
                            println!("collecting {bin}::{test}");
                            let doc_path = tmp.join(format!("cov-{bin}-{test}.json"));
                            collect::run_isolated(bin, &test, &doc_path)?;
                            let label = test.clone();
                            out.push((label, collect::read_document(&doc_path)?));
                        }
                    }
                    out
                }
            };
            let records = collect::collect_from_documents(&root, &revision, &docs)?;
            let export = root.join(".phronesis/coverage-export.jsonl");
            collect::write_export(&records, &export)?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let summary = phronesis_mcp::coverage::import::import_export(&root, &export, now)?;
            let _ = std::fs::remove_file(&export);
            println!(
                "imported {} records across {} tests at revision {}",
                summary.records, summary.tests, summary.revision
            );
            Ok(())
        }
        CoverageCmd::Import {
            export,
            path,
            format,
            tool,
            allow_dirty,
            no_manifest,
            test_id,
            workspace_prefix,
        } => {
            let root = std::env::current_dir()?.join(&path);
            let root = root.canonicalize().unwrap_or(root);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if format != "lcov-dir" && (test_id.is_some() || workspace_prefix.is_some()) {
                anyhow::bail!("--test-id and --workspace-prefix require --format lcov-dir");
            }
            let lcov_options = phronesis_mcp::coverage::lcov::LcovOptions {
                test_id,
                workspace_prefix,
            };
            lcov_options.validate()?;
            let summary = if format == "jsonl" {
                if tool.is_some() || no_manifest {
                    anyhow::bail!("--tool and --no-manifest are only valid with --format lcov-dir");
                }
                phronesis_mcp::coverage::import::import_export(&root, &export, now)?
            } else if format == "jacoco-dir" {
                let mut tool = tool.context("--tool is required with --format jacoco-dir")?;
                let dir = root.join(&export);
                let revision = phronesis_mcp::lifecycle::outcome::git_head(&root)
                    .unwrap_or_else(|| "unknown".into());
                if let Some(warning) = phronesis_mcp::coverage::collect::check_clean_tree(
                    &root,
                    &revision,
                    allow_dirty,
                )? {
                    eprintln!("{warning}");
                }
                let manifest = if no_manifest {
                    tool.push_str("+unverified");
                    None
                } else {
                    let manifest = phronesis_mcp::coverage::lcov::Manifest::read(&dir)?;
                    if manifest.revision != revision {
                        anyhow::bail!(
                            "manifest revision {} differs from host HEAD {}",
                            manifest.revision,
                            revision
                        );
                    }
                    for (file, expected) in &manifest.files {
                        let bytes = std::fs::read(
                            phronesis_mcp::coverage::lcov::manifest_source_path(&root, file)?,
                        )
                        .with_context(|| format!("manifest file missing on host: {file}"))?;
                        let actual = phronesis_mcp::properties::execute::artifact_sha256(&bytes);
                        if &actual != expected {
                            anyhow::bail!("manifest digest mismatch for {file}");
                        }
                    }
                    Some(manifest)
                };
                let (sources, details) =
                    phronesis_mcp::coverage::jacoco::read_jacoco_dir(&root, &dir)?;
                if let Some(manifest) = manifest {
                    for (_, files) in &sources {
                        for source in files {
                            if let phronesis_mcp::coverage::lcov::Relativized::Path(file) =
                                lcov_options.relativize(&root, &source.path)
                                && !manifest.files.contains_key(&file)
                            {
                                anyhow::bail!("manifest has no digest for covered source {file}");
                            }
                        }
                    }
                }
                let (records, record_details) =
                    phronesis_mcp::coverage::lcov::records_from_sources(
                        &root, sources, &tool, &revision,
                    )?;
                eprintln!(
                    "JaCoCo: {} ambiguous paths, {} skipped Kotlin sources",
                    details.ambiguous.len(),
                    details.kotlin_skipped.len()
                );
                let summary = phronesis_mcp::coverage::import::import_records(&root, records, now)?;
                println!(
                    "jacoco: {} files, {} tests",
                    record_details.files, record_details.tests
                );
                summary
            } else {
                let tool = tool.context("--tool is required with --format lcov-dir")?;
                let dir = root.join(&export);
                let revision = phronesis_mcp::lifecycle::outcome::git_head(&root)
                    .unwrap_or_else(|| "unknown".into());
                if let Some(warning) = phronesis_mcp::coverage::collect::check_clean_tree(
                    &root,
                    &revision,
                    allow_dirty,
                )? {
                    eprintln!("{warning}");
                }
                let mut tool = tool;
                if no_manifest {
                    eprintln!("warning: importing lcov without manifest; evidence is unverified");
                    tool.push_str("+unverified");
                } else {
                    let manifest = phronesis_mcp::coverage::lcov::Manifest::read(&dir)?;
                    if manifest.revision != revision {
                        anyhow::bail!(
                            "manifest revision {} differs from host HEAD {}",
                            manifest.revision,
                            revision
                        );
                    }
                    for (file, expected) in &manifest.files {
                        let bytes = std::fs::read(
                            phronesis_mcp::coverage::lcov::manifest_source_path(&root, file)?,
                        )
                        .with_context(|| format!("manifest file missing on host: {file}"))?;
                        let actual = phronesis_mcp::properties::execute::artifact_sha256(&bytes);
                        if &actual != expected {
                            anyhow::bail!("manifest digest mismatch for {file}");
                        }
                    }
                    for entry in phronesis_mcp::coverage::lcov::report_paths(&dir)? {
                        let lcov = phronesis_mcp::coverage::lcov::parse_lcov(
                            &std::fs::read_to_string(entry)?,
                        )?;
                        for source in lcov.files {
                            if let phronesis_mcp::coverage::lcov::Relativized::Path(file) =
                                lcov_options.relativize(&root, &source.path)
                                && !manifest.files.contains_key(&file)
                            {
                                anyhow::bail!("manifest has no digest for covered source {file}");
                            }
                        }
                    }
                }
                let (records, details) =
                    phronesis_mcp::coverage::lcov::records_from_lcov_dir_with_options(
                        &root,
                        &dir,
                        &tool,
                        &revision,
                        &lcov_options,
                    )?;
                let summary = phronesis_mcp::coverage::import::import_records(&root, records, now)?;
                println!(
                    "lcov: {} files, {} tests, {} unresolved SF, {} ambiguous SF, {} filtered SF, {} without regions, {} unattributable",
                    details.files,
                    details.tests,
                    details.unresolved_sf.len(),
                    details.ambiguous_sf.len(),
                    details.filtered_sf.len(),
                    details.no_regions.len(),
                    details.unattributable.len()
                );
                for (label, items) in [
                    ("unresolved SF", &details.unresolved_sf),
                    ("ambiguous SF", &details.ambiguous_sf),
                    ("filtered SF", &details.filtered_sf),
                    ("files without regions", &details.no_regions),
                    ("unattributable functions", &details.unattributable),
                ] {
                    if !items.is_empty() {
                        eprintln!(
                            "{label}: {} ({})",
                            items.len(),
                            items
                                .iter()
                                .take(5)
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(" | ")
                        );
                    }
                }
                summary
            };
            println!(
                "imported {} hits across {} tests at revision {}",
                summary.records, summary.tests, summary.revision
            );
            Ok(())
        }
        CoverageCmd::Select { change, path, json } => {
            let root = std::env::current_dir()?.join(&path);
            let root = root.canonicalize().unwrap_or(root);
            let sel = phronesis_mcp::coverage::select::select(&root, change.as_deref())?;
            if json {
                println!("{}", phronesis_mcp::coverage::select::render_json(&sel));
            } else {
                print!("{}", phronesis_mcp::coverage::select::render_table(&sel));
            }
            Ok(())
        }
    }
}

#[derive(clap::Subcommand, Debug)]
enum GraphCmd {
    /// Rescan every tracked source file and rewrite the graph from scratch.
    Rebuild {
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit JSON instead of a human-readable summary.
        #[arg(long)]
        json: bool,
    },
    /// Query the graph by relation and positional arguments.
    ///
    /// `*` is a wildcard in any position; omitting the relation lists the
    /// vocabulary. A bare argument (no `*` or `?`) also matches a suffix of a
    /// fully qualified ID that starts right after a `:` (a `::` separator or
    /// a prefix such as `rust:`), so `fire_all_consequences` finds
    /// `rust:phronesis::network::ReteNetwork::fire_all_consequences`.
    ///
    /// Examples:
    ///   graph query                                     # what relations exist
    ///   graph query tested_by fire_all_consequences     # which tests cover it
    ///   graph query calls '*' fire_all_consequences     # who calls it
    ///   graph query imports '*' phronesis::wme          # what depends on wme
    ///   graph query no_direct_test                      # functions with no attributed direct test
    #[command(verbatim_doc_comment)]
    Query {
        /// Relation, then positional argument constraints. `*` matches any.
        #[arg(value_name = "RELATION [ARG...]")]
        pattern: Vec<String>,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Maximum rows to print. 0 means no limit.
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Report whether the graph still matches what is on disk.
    Status {
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit JSON instead of a human-readable summary.
        #[arg(long)]
        json: bool,
    },
    /// Explain the indexed Rust ownership evidence for a function, grouped by
    /// function and site: source location, observed operation, structural
    /// relationships, evidence level and provider, type/MIR availability, and
    /// the limits of each claim.
    ///
    /// Opt-in via `[ownership.rust]` in `.phronesis/graph.toml`. An empty
    /// result means no indexed evidence matched — never that the code is
    /// clean.
    ///
    /// Examples:
    ///   graph ownership 'rust:mycrate::llm::Scheduler::acquire'
    ///   graph ownership 'rust:mycrate::llm::*'
    Ownership {
        /// Canonical function ID, a bare trailing name (`acquire`,
        /// `Scheduler::acquire`), or a glob over one. `*` matches any run of
        /// characters and `?` any single one, exactly as `graph query` does.
        #[arg(value_name = "FUNCTION")]
        function: String,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Maximum functions to render. 0 means no limit.
        #[arg(long, default_value_t = phronesis_mcp::graph::ownership::query::DEFAULT_FUNCTION_LIMIT)]
        limit: usize,
        /// Emit JSON instead of the grouped explanation.
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Subcommand, Debug)]
enum PackCmd {
    /// List built-in and project-installed language packs. Never executes a
    /// query, script, or fixture.
    List {
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit JSON instead of a human-readable summary.
        #[arg(long)]
        json: bool,
    },
    /// Validate a pack source directory (manifest shape, asset safety,
    /// ownership, compilation, fixtures) without installing anything.
    Validate {
        /// Pack source directory containing `pack.json`.
        dir: PathBuf,
        /// Emit JSON instead of a human-readable summary.
        #[arg(long)]
        json: bool,
    },
    /// Validate and atomically publish a pack directory as
    /// `.phronesis/packs/<id>/`. Identical reinstall is a no-op; a
    /// different digest under the same id is refused.
    Install {
        /// Pack source directory containing `pack.json`.
        dir: PathBuf,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Preview without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Emit JSON instead of a human-readable summary.
        #[arg(long)]
        json: bool,
    },
    /// Remove the installed pack `<id>` from `.phronesis/packs/`. The repair
    /// for a broken install (an installed pack cannot be edited back into
    /// shape) and the first step of an upgrade. Built-in packs cannot be
    /// removed. Supported on Unix only; other platforms refuse until
    /// directory-anchored removal is available.
    Remove {
        /// Pack identifier (the directory name under `.phronesis/packs/`).
        id: String,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
}

#[derive(clap::Subcommand, Debug)]
enum ContextCmd {
    /// List rule-emitted capsules without leasing or changing delivery state.
    List {
        #[arg(long, default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Acknowledge a delivered next-interaction capsule.
    Acknowledge {
        id: String,
        #[arg(long)]
        lease_token: Option<String>,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Retract an emitted capsule (never a static capsule file).
    Retract {
        id: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Render and explain the configured context payload for one event.
    Inspect {
        #[arg(long, value_parser = ["interaction", "session"], default_value = "interaction")]
        event: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// List the compiled predicate allowlist for nudge capsules.
    Predicates {
        #[arg(long)]
        json: bool,
    },
    /// Summarize observed context payload cost and latency.
    Stats {
        #[arg(long)]
        since: Option<String>,
        #[arg(long, default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Subcommand, Debug)]
enum DecisionCmd {
    /// Configure a private external ADR directory in ignored local state.
    /// Saves locally only; never commits, pushes, or changes Git remotes.
    Configure {
        /// Existing absolute directory outside the project, usually a
        /// project-specific subdirectory in a private spec checkout.
        #[arg(long)]
        directory: PathBuf,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// List ADRs from the configured store or the project defaults.
    List {
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Explicit directory override, relative to the project root.
        #[arg(long)]
        decisions_dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Scaffold a decision in the configured store, or in `docs/decisions/`
    /// when present, otherwise the legacy `.phronesis/wiki/decisions/`.
    New {
        /// Kebab-case slug for the decision. Must match `[a-z0-9-]+`.
        slug: String,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Explicit directory override, relative to the project root.
        #[arg(long)]
        decisions_dir: Option<PathBuf>,
    },
}

#[derive(clap::Subcommand)]
enum SignalAction {
    /// Parse and journal output saved from a handled command.
    Ingest {
        #[arg(long)]
        command: String,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        exit: Option<i32>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Command::Serve);
    enter_seal(&command);

    match command {
        Command::Serve => handle_serve().await,
        Command::PreCheck => hook::run_pre_check().await,
        Command::PostCheck => hook::run_post_check().await,
        Command::SessionContext => handle_session_context().await,
        Command::InteractionContext { last } => handle_interaction_context(last).await,
        Command::Metrics {
            listen,
            since,
            max_rule_series,
            out,
        } => handle_metrics(listen, since, max_rule_series, out).await,
        Command::Stats {
            since,
            rule,
            json,
            kalpa,
        } => handle_stats(since, rule, json, kalpa),
        Command::Confidence { subject, json } => handle_confidence(subject, json),
        Command::Signal {
            action:
                Some(SignalAction::Ingest {
                    command,
                    output,
                    exit,
                }),
            ..
        } => handle_signal_ingest(&command, &output, exit),
        Command::Signal {
            action: None,
            name: Some(name),
            outcome: Some(outcome),
        } => handle_signal(&name, outcome == "pass"),
        Command::Signal { .. } => anyhow::bail!(
            "usage: phr-mcp signal <compile|tests> <pass|fail> or signal ingest --command <cmd> --output <file> [--exit N]"
        ),
        Command::Toolchains { json } => handle_toolchains(json),
        Command::Coverage { cmd } => handle_coverage(cmd),
        Command::Doctor {
            path,
            host,
            probe,
            json,
        } => handle_doctor(path, host, probe, json),
        Command::Journey {
            json,
            explain,
            lifecycle,
            corrections,
        } => handle_journey(json, explain, lifecycle, corrections).await,
        Command::Audit {
            rule,
            path,
            json,
            fail_on,
        } => handle_audit(rule, path, json, fail_on).await,
        Command::Trend {
            last,
            since,
            rule,
            json,
        } => handle_trend(last, since, rule, json),
        Command::ClaudeMdDrift { path, json } => handle_claude_md_drift(path, json),
        Command::Drift(args) => handle_drift(args),
        Command::MigrateDurable { path, dry_run } => handle_migrate_durable(path, dry_run),
        Command::MigrateRules {
            path,
            dry_run,
            check,
        } => handle_migrate_rules(path, dry_run, check),
        Command::MigrateExtractedRules { path, dry_run } => {
            handle_migrate_extracted_rules(path, dry_run)
        }
        Command::Catalogue { out } => handle_catalogue(out),
        Command::MemoryDrift {
            path,
            memory_dir,
            json,
            suggest,
        } => handle_memory_drift(path, memory_dir, json, suggest),
        Command::WikiDrift {
            path,
            wiki_dir,
            json,
            suggest,
        } => handle_wiki_drift(path, wiki_dir, json, suggest),
        Command::Decision { cmd } => handle_decision(cmd),
        Command::Context { cmd } => handle_context(cmd).await,
        Command::Graph { cmd } => handle_graph(cmd),
        Command::Pack { cmd } => handle_pack(cmd),
        Command::State { path, json } => handle_state(path, json),
        Command::Clean { cache, path } => handle_clean(cache, path),
        Command::Provision { path, dry_run } => handle_provision(path, dry_run),
        Command::Init {
            path,
            packs,
            language,
            force,
            dry_run,
            rules_only,
            hooks_only,
        } => handle_init(InitCtx {
            path,
            packs,
            language,
            force,
            dry_run,
            rules_only,
            hooks_only,
        }),
        Command::Install { dry_run } => handle_install(dry_run),
        Command::Uninstall { dry_run } => handle_uninstall(dry_run),
        Command::ScrubPayload {
            path,
            write,
            home,
            project_root,
        } => scrub_payload::run(&path, write, home, project_root),
        Command::CodexHook { event } => phronesis_mcp::codex_hook::run(&event).await,
        Command::ClaudeHook { event } => phronesis_mcp::claude_hook::run(&event).await,
        Command::Seal { cmd } => {
            let root = phronesis_mcp::security::project_root();
            let result = match cmd {
                SealCmd::Status => phronesis_mcp::seal::status(&root),
                SealCmd::Reset => phronesis_mcp::seal::reset(&root).map(|()| 0),
            };
            match result {
                Ok(0) => Ok(()),
                Ok(code) => std::process::exit(code),
                Err(e) => anyhow::bail!(e),
            }
        }
        Command::Log { cmd } => {
            let root = phronesis_mcp::security::project_root();
            let log_path = phronesis_mcp::action_log::default_path(&root);
            let result: Result<i32, String> = match cmd {
                LogCmd::Status => phronesis_mcp::git_log::status(&root).map_err(|e| e.to_string()),
                LogCmd::Verify { remote: None } => {
                    phronesis_mcp::git_log::run_verify(&root, &log_path).map_err(|e| e.to_string())
                }
                LogCmd::Verify {
                    remote: Some(remote),
                } => phronesis_mcp::git_log_remote::run_verify_remote(&root, &remote)
                    .map_err(|e| e.to_string()),
                LogCmd::Push { remote } => {
                    phronesis_mcp::git_log_remote::run_push(&root, &remote)
                        .map_err(|e| e.to_string())
                }
            };
            match result {
                Ok(0) => Ok(()),
                Ok(code) => std::process::exit(code),
                Err(e) => anyhow::bail!(e),
            }
        }
        Command::Kalpa { cmd } => {
            let root = phronesis_mcp::security::project_root();
            let cmd =
                cmd.unwrap_or(phronesis_mcp::lifecycle::kalpa_cli::KalpaCmd::Show { name: None });
            let out = phronesis_mcp::lifecycle::kalpa_cli::run(&root, cmd)?;
            println!("{out}");
            Ok(())
        }
        Command::Unit { cmd } => {
            let root = phronesis_mcp::security::project_root();
            let out = phronesis_mcp::lifecycle::unit_cli::run(&root, cmd)?;
            println!("{out}");
            Ok(())
        }
    }
}

/// Short-lived commands that write runtime state hold the runtime-state seal
/// for their whole run (a no-op unless the project opted in; `crate::seal`).
/// Others that write it — the MCP server, `audit` — seal each write instead.
fn enter_seal(command: &Command) {
    if !matches!(
        command,
        Command::PreCheck
            | Command::PostCheck
            | Command::ClaudeHook { .. }
            | Command::CodexHook { .. }
            | Command::SessionContext
            | Command::InteractionContext { .. }
            | Command::Kalpa { .. }
            | Command::Unit { .. }
            | Command::Signal { .. }
            | Command::Context { .. }
    ) {
        return;
    }
    let root = phronesis_mcp::security::project_root();
    if phronesis_mcp::security::is_governed(&root)
        && let Err(e) = phronesis_mcp::seal::enter(&root)
    {
        eprintln!("phronesis: WARNING — {e}");
    }
}

async fn handle_serve() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive(tracing::Level::INFO.into()),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    let server = server::EpistemeMcp::new();
    // Hydrate from .phronesis/rules.json (silent no-op when missing).
    // Combined with the autosave-on-mutation behavior, this means the
    // session's view stays in sync with what the hook enforces.
    server.autoload().await;
    let service = server.serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}

async fn handle_session_context() -> anyhow::Result<()> {
    let root = phronesis_mcp::security::project_root();
    // Ungoverned: nothing to inject, and stamping the session id would create
    // a stray `<cwd>/.phronesis/journey/` (see `security::is_governed`).
    if !phronesis_mcp::security::is_governed(&root) {
        return Ok(());
    }
    let out = phronesis_mcp::context::run_session_context_configured(
        &root,
        phronesis_mcp::context::DEFAULT_MAX_BYTES,
    )
    .await;
    if !out.is_empty() {
        println!("{}", out);
    }
    Ok(())
}

async fn handle_interaction_context(last: usize) -> anyhow::Result<()> {
    let root = phronesis_mcp::security::project_root();
    if !phronesis_mcp::security::is_governed(&root) {
        return Ok(());
    }
    let out = phronesis_mcp::context::run_interaction_context_configured(
        &root,
        last,
        phronesis_mcp::context::DEFAULT_MAX_BYTES,
    )
    .await;
    if !out.is_empty() {
        println!("{}", out);
    }
    Ok(())
}

/// Resolve a `--since` window to an absolute unix-seconds cutoff, sharing
/// `stats::parse_since` so `phr-mcp stats --since` and `phr-mcp metrics
/// --since` accept exactly the same vocabulary.
#[cfg(feature = "metrics")]
fn metrics_cutoff(since: Option<String>) -> Option<u64> {
    let raw = since.as_deref()?;
    let Some(window) = phronesis_mcp::stats::parse_since(raw) else {
        eprintln!(
            "phronesis: unrecognized --since `{}`, considering all time",
            raw
        );
        return None;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(now.saturating_sub(window))
}

#[cfg(feature = "metrics")]
async fn handle_metrics(
    listen: Option<String>,
    since: Option<String>,
    max_rule_series: usize,
    out: Option<String>,
) -> anyhow::Result<()> {
    use phronesis_metrics::families::Options;
    use phronesis_metrics::serve::ServeConfig;

    let root = phronesis_mcp::security::project_root();
    let options = Options {
        max_rule_series,
        since: metrics_cutoff(since),
        now: 0,
    };

    let Some(addr) = listen else {
        let text = phronesis_metrics::scrape(&root, &options, None)?;
        match out {
            // Temp + rename: the textfile collector polls this path on its own
            // schedule and must never observe a half-written scrape.
            Some(path) => {
                let path = std::path::PathBuf::from(path);
                let tmp = path.with_extension("prom.tmp");
                tokio::fs::write(&tmp, &text).await?;
                tokio::fs::rename(&tmp, &path).await?;
            }
            None => print!("{text}"),
        }
        return Ok(());
    };

    let addr: std::net::SocketAddr = addr
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid --listen address `{addr}`: {e}"))?;
    let mut cfg = ServeConfig::new(addr, root);
    cfg.options = options;
    let (listener, bound) = phronesis_metrics::serve::bind(&cfg).await?;
    eprintln!("phronesis: serving metrics on http://{bound}/metrics");
    phronesis_metrics::serve::serve_on(listener, cfg, None).await?;
    Ok(())
}

#[cfg(not(feature = "metrics"))]
async fn handle_metrics(
    _listen: Option<String>,
    _since: Option<String>,
    _max_rule_series: usize,
    _out: Option<String>,
) -> anyhow::Result<()> {
    anyhow::bail!(
        "this phr-mcp was built without Prometheus support (the `metrics` \
         feature, on by default); rebuild with `cargo install phronesis-mcp`"
    )
}

fn handle_stats(
    since: Option<String>,
    rule: Option<String>,
    json: bool,
    kalpa: Option<String>,
) -> anyhow::Result<()> {
    use phronesis_mcp::action_log::{self, ReadOpts};
    use phronesis_mcp::stats::{
        LifecycleOpts, StatsOpts, aggregate, aggregate_lifecycle, parse_since,
        render_json_with_lifecycle, render_lifecycle, render_table_with_lifecycle, retention_line,
    };

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let since_secs = match since.as_deref() {
        None => None,
        Some(raw) => match parse_since(raw) {
            Some(secs) => Some(secs),
            None => {
                eprintln!(
                    "phronesis: unrecognized --since `{}`, showing all time",
                    raw
                );
                None
            }
        },
    };

    let root = phronesis_mcp::security::project_root();
    let path = action_log::default_path(&root);
    let opts_log = ReadOpts {
        kind: Some("hook".to_string()),
        ..ReadOpts::default()
    };
    let entries = action_log::read_recent(&path, &opts_log).unwrap_or_default();

    let values_opts = StatsOpts {
        since_secs,
        rule_filter: rule,
        now_secs: now,
    };
    let values = aggregate(&entries, &values_opts);

    // Unfiltered: `aggregate_lifecycle` needs the `pre_check` / `post_check`
    // entries for the governed count and ignores everything else itself.
    let life_entries = action_log::read_recent(&path, &ReadOpts::default()).unwrap_or_default();
    let life = aggregate_lifecycle(
        &life_entries,
        &LifecycleOpts {
            since_secs,
            kalpa,
            now_secs: now,
        },
    );

    if json {
        println!("{}", render_json_with_lifecycle(&values, Some(&life)));
        return Ok(());
    }
    print!("{}", render_table_with_lifecycle(&values, &life));
    println!();
    if let Some(header) = phronesis_mcp::lifecycle::kalpa_cli::header_line(&root, now) {
        println!("{header}");
    }
    println!("lifecycle      {}", retention_line(life.oldest_entry_ts));
    print!("{}", render_lifecycle(&life));
    Ok(())
}

fn handle_confidence(subject: Option<String>, json: bool) -> anyhow::Result<()> {
    let root = phronesis_mcp::security::project_root();
    match phronesis_mcp::outcomes::report(&root, subject.as_deref()) {
        Some(r) => {
            if json {
                let out = serde_json::json!({
                    "subject": r.subject,
                    "band": r.band.as_str(),
                    "signals": r.signals,
                });
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                let signals = if r.signals.is_empty() {
                    "(none)".to_string()
                } else {
                    r.signals.join(", ")
                };
                println!("subject:    {}", r.subject);
                println!("confidence: {}", r.band.as_str());
                println!("signals:    {signals}");
            }
        }
        None => {
            if json {
                println!("{}", serde_json::json!({ "subject": null }));
            } else {
                println!(
                    "No open work unit. Run a build/test under the hook first, or record one with `phr-mcp signal tests pass`."
                );
            }
        }
    }
    Ok(())
}

fn handle_signal(name: &str, passed: bool) -> anyhow::Result<()> {
    let root = phronesis_mcp::security::project_root();
    let subject = phronesis_mcp::outcomes::record_signal(&root, name, passed)?;
    let outcome = if passed { "pass" } else { "fail" };
    println!("recorded {name}: {outcome} for subject {subject}");
    Ok(())
}

fn handle_signal_ingest(command: &str, output: &Path, exit: Option<i32>) -> anyhow::Result<()> {
    let root = phronesis_mcp::security::project_root();
    let text = phronesis_mcp::security::read_file_capped(output)?;
    let (subject, tags) = phronesis_mcp::outcomes::record_from_output(&root, command, &text, exit)?;
    println!("recorded for subject {subject}: {}", tags.join(" "));
    Ok(())
}

fn handle_toolchains(json: bool) -> anyhow::Result<()> {
    let root = phronesis_mcp::security::project_root();
    let defs = phronesis_mcp::outcomes::toolchain::registry(&root);
    if json {
        let items: Vec<serde_json::Value> = defs
            .iter()
            .map(|d| {
                let mut v = serde_json::to_value(&d.def).unwrap_or_default();
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("source".to_string(), d.source.as_str().into());
                }
                v
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }
    if defs.is_empty() {
        println!("no toolchain definitions active");
        return Ok(());
    }
    println!("{:<12} {:<10} {:<40} SIGNALS", "ID", "SOURCE", "MATCHES");
    for d in &defs {
        let mut signals = vec!["exit"];
        if !d.def.compile_fail.is_empty() {
            signals.push("compile-fail");
        }
        if d.def.test_summary.is_some() {
            signals.push("summary");
        }
        if d.def.per_test.is_some() {
            signals.push("per-test");
        }
        println!(
            "{:<12} {:<10} {:<40} {}",
            d.def.id,
            d.source.as_str(),
            d.def.matches,
            signals.join("+")
        );
    }
    Ok(())
}

async fn handle_journey(
    json: bool,
    explain: Option<String>,
    lifecycle: bool,
    corrections: bool,
) -> anyhow::Result<()> {
    use phronesis_mcp::journey_cli;
    let root = phronesis_mcp::security::project_root();
    if corrections {
        let found = journey_cli::corrections(&root);
        if json {
            println!("{}", serde_json::to_string_pretty(&found.rows)?);
        } else {
            print!("{}", journey_cli::render_corrections(&found));
        }
        return Ok(());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Single source of truth for the sid — read-or-create at
    // `.phronesis/journey/session` (see `journey::current_sid`).
    let sid = phronesis_mcp::journey::current_sid(&root);

    let header = phronesis_mcp::lifecycle::kalpa_cli::header_line(&root, now);
    let rows_life = journey_cli::lifecycle_rows(&root, 50).unwrap_or_default();

    if lifecycle {
        if json {
            match journey_cli::render_lifecycle_json(&rows_life) {
                Ok(s) => println!("{s}"),
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
        } else {
            if let Some(h) = &header {
                println!("{h}");
            }
            print!("{}", journey_cli::render_lifecycle_table(&rows_life));
        }
        return Ok(());
    }

    let rows = match journey_cli::compute(&root, explain.as_deref(), now, &sid).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    };
    if json {
        match journey_cli::render_json(&rows) {
            Ok(s) => println!("{}", s),
            Err(e) => {
                eprintln!("error: {}", e);
                std::process::exit(1);
            }
        }
    } else {
        if let Some(h) = &header {
            println!("{h}");
        }
        print!("{}", journey_cli::render_table(&rows));
        if !rows_life.is_empty() {
            println!();
            print!("{}", journey_cli::render_lifecycle_table(&rows_life));
        }
    }
    Ok(())
}

async fn handle_audit(
    rule: Option<String>,
    path: Option<PathBuf>,
    json: bool,
    fail_on: Option<String>,
) -> anyhow::Result<()> {
    use phronesis_mcp::audit::{AuditOpts, Level, render_json, render_table, run};
    use phronesis_mcp::rules_file::{self, RulesFile};

    let project_root = phronesis_mcp::security::project_root();

    let rules = {
        match phronesis_mcp::rule_layers::resolve(&project_root) {
            Ok(resolved) => RulesFile {
                rules: resolved.rules,
            },
            // Fail closed: a rules file the hooks refuse to load must not
            // produce a clean (exit 0) audit, or `--fail-on block` in CI
            // would pass on a file that governs nothing.
            Err(e) => anyhow::bail!("cannot read rules file: {}", e),
        }
    };
    if rules.rules.is_empty() {
        eprintln!("phronesis: no rules configured; run `phr-mcp init` first");
        return Ok(());
    }

    let (report, empty_diag, script_diags) = {
        // Convert Option<PathBuf> → Option<&str> at the call site so we can
        // use the shared `resolve_scan_root` (which takes `Option<&str>`).
        // CLI paths come from clap and are always valid UTF-8; `to_str()`
        // failing would mean a non-UTF8 path, which would fall back to
        // project_root — the same behavior as the old `unwrap_or_else`.
        let path_str = path.as_ref().and_then(|p| p.to_str());
        let scan_root = phronesis_mcp::audit::resolve_scan_root(path_str, &project_root);
        let opts = AuditOpts {
            project_root: project_root.clone(),
            scan_root,
            rule_filter: rule.clone(),
        };
        let mut report = run(&rules, &opts);
        if !report.incomplete.is_empty() {
            anyhow::bail!("audit incomplete: {}", report.incomplete.join("; "));
        }
        // Structural rules join relations across the whole repository, so the
        // file-scan loop above skips them. Evaluate them against the graph and
        // fold the findings in.
        {
            let engine_rules: Vec<phr::Rule> = rules
                .rules
                .iter()
                .filter(|r| r.audit == Some(true))
                .map(|r| rules_file::rule_from_disk(r).0)
                .collect();
            let hits =
                phronesis_mcp::graph::audit::audit_graph_rules(&project_root, &engine_rules).await;
            let scope = phronesis_mcp::audit::graph_scope_prefix(&project_root, &opts.scan_root);
            phronesis_mcp::audit::merge_graph_hits(
                &mut report,
                &hits,
                rule.as_deref(),
                scope.as_deref(),
            );
        }
        let report = report;
        let empty_diag = phronesis_mcp::audit::empty_result_diagnostic(
            &report,
            &rules,
            rule.as_deref(),
            &opts.scan_root,
        );
        let script_diags = phronesis_mcp::audit::script_diagnostics(&rules, rule.as_deref());
        (report, empty_diag, script_diags)
    };

    // Write a snapshot entry so `phr-mcp trend` can read it.
    // Shared helper keeps field names byte-identical to the MCP writer.
    {
        use phronesis_mcp::action_log::{self, LogEntry};
        let entry = phronesis_mcp::audit::audit_snapshot_entry(
            LogEntry::new("mcp", "audit_codebase"),
            &report,
        );
        let log_path = action_log::default_path(&project_root);
        let _ = action_log::append(&log_path, &entry);
    }
    if json {
        println!("{}", render_json(&report));
        if let Some(msg) = &empty_diag {
            eprintln!("{}", msg);
        }
    } else if let Some(msg) = &empty_diag {
        eprintln!("{}", msg);
    } else {
        print!("{}", render_table(&report, rule.is_some()));
    }
    for diagnostic in &script_diags {
        eprintln!("{diagnostic}");
    }

    // Exit code logic.
    let should_fail = match fail_on.as_deref() {
        Some("block") => report.per_rule.iter().any(|r| r.level == Level::Block),
        Some("warn") => {
            report.per_rule.iter().any(|r| r.level == Level::Block)
                || report.per_rule.iter().any(|r| r.level == Level::Warn)
        }
        Some(other) => {
            eprintln!(
                "phronesis: unrecognized --fail-on `{}` (expected `block` or `warn`)",
                other
            );
            false
        }
        None => false,
    };
    if should_fail {
        std::process::exit(1);
    }
    Ok(())
}

fn handle_trend(
    last: Option<u32>,
    since: Option<String>,
    rule: Option<String>,
    json: bool,
) -> anyhow::Result<()> {
    use phronesis_mcp::action_log::{self, ReadOpts};
    use phronesis_mcp::audit::{TrendOpts, compute_trend, render_trend_json, render_trend_table};
    use phronesis_mcp::stats::parse_since;

    let path = action_log::default_path(&phronesis_mcp::security::project_root());
    let opts_log = ReadOpts {
        event: Some("audit_codebase".to_string()),
        ..ReadOpts::default()
    };
    let entries = action_log::read_recent(&path, &opts_log).unwrap_or_default();

    let since_secs = since.as_deref().and_then(parse_since);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let opts = TrendOpts {
        last: last.map(|n| n as usize).or(Some(5)),
        since_secs,
        rule_filter: rule,
        now_secs,
    };
    let trend = compute_trend(&entries, &opts);

    if json {
        println!("{}", render_trend_json(&trend));
    } else {
        print!("{}", render_trend_table(&trend));
    }
    Ok(())
}

fn handle_claude_md_drift(path: PathBuf, json: bool) -> anyhow::Result<()> {
    use phronesis_mcp::claude_md_drift::{DriftError, render_json, render_table, run};
    let root = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|p| p.join(&path))
            .unwrap_or(path)
    };
    match run(&root) {
        Ok(report) => {
            if json {
                println!("{}", render_json(&report));
            } else {
                print!("{}", render_table(&report));
            }
            Ok(())
        }
        Err(DriftError::ClaudeMdMissing(p)) => {
            eprintln!("error: CLAUDE.md not found at {}", p);
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    }
}

/// Options for `phr-mcp drift`, grouped into one `clap::Args` struct.
///
/// Six loose parameters tripped the project's own
/// `warn-rust-function-param-count-high` rule (threshold 5). Flattening
/// them here keeps the CLI surface identical — every flag is still
/// `--source`, `--limit`, and so on — while the handler takes one argument.
#[derive(clap::Args)]
struct DriftArgs {
    /// claude_md | memory | wiki | code | all (default)
    #[arg(long, default_value = "all")]
    source: String,
    /// Max items per source (default 5, max 50).
    #[arg(long, default_value_t = 5)]
    limit: usize,
    /// Emit JSON instead of a table.
    #[arg(long)]
    json: bool,
    /// Override the auto-memory directory.
    #[arg(long)]
    memory_dir: Option<PathBuf>,
    /// Override the wiki decisions directory.
    #[arg(long)]
    wiki_dir: Option<PathBuf>,
    /// Include a draft rule per item (large; off by default).
    #[arg(long)]
    suggest: bool,
}

fn handle_migrate_durable(path: Option<PathBuf>, dry_run: bool) -> anyhow::Result<()> {
    use phronesis_mcp::durable_migrate::{self, Outcome};

    let path = match path {
        Some(p) => p,
        None => durable_migrate::durable_path(&phronesis_mcp::security::project_root()),
    };
    let shown = path.display();
    match durable_migrate::migrate(&path, dry_run)? {
        Outcome::Migrated => {
            println!("migrated {shown} to the current template (prior content at durable.md.bak)")
        }
        Outcome::WouldMigrate => println!(
            "{shown} matches a prior shipped template and would be migrated (dry run: nothing written)"
        ),
        Outcome::AlreadyCurrent => println!("{shown} already matches the current template"),
        Outcome::SkippedCustomized => println!(
            "{shown} has been edited — left unchanged. Compare it against the current \
             template and port anything you want by hand."
        ),
        Outcome::SkippedAbsent => println!("{shown} does not exist — nothing to migrate"),
    }
    Ok(())
}

fn handle_drift(args: DriftArgs) -> anyhow::Result<()> {
    use phronesis_mcp::drift::{self, Source, SourceInputs};

    let DriftArgs {
        source,
        limit,
        json,
        memory_dir,
        wiki_dir,
        suggest,
    } = args;

    let root = phronesis_mcp::security::project_root();
    let sources: Vec<Source> = match source.as_str() {
        "all" => Source::ALL.to_vec(),
        "claude_md" => vec![Source::ClaudeMd],
        "memory" => vec![Source::Memory],
        "wiki" => vec![Source::Wiki],
        "code" => vec![Source::Code],
        other => anyhow::bail!(
            "unknown source {other:?} — expected one of: claude_md, memory, wiki, code, all"
        ),
    };

    let inputs = SourceInputs {
        project_root: &root,
        claude_md: None,
        memory_dir: memory_dir.as_deref(),
        wiki_dir: wiki_dir.as_deref(),
        suggest,
    };
    let agg = drift::run_all(&sources, &inputs, limit);
    if json {
        println!("{}", drift::render_json(&agg));
    } else {
        print!("{}", drift::render_table(&agg));
    }
    Ok(())
}

fn handle_migrate_rules(path: PathBuf, dry_run: bool, check: bool) -> anyhow::Result<()> {
    use phronesis_mcp::rules_file::{self, SourceRule};

    // Read raw to detect shape: a rule with "conditions" is v1.
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| anyhow::anyhow!("cannot read {}: {}", path.display(), e))?;
    let parsed: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| anyhow::anyhow!("malformed rules file: {}", e))?;
    let is_v1 = parsed
        .get("rules")
        .and_then(|r| r.as_array())
        .map(|arr| arr.iter().any(|r| r.get("conditions").is_some()))
        .unwrap_or(false);

    if check {
        if is_v1 {
            eprintln!(
                "{}: pre-v2 schema — run `phr-mcp migrate-rules` to convert",
                path.display()
            );
            std::process::exit(1);
        } else {
            eprintln!("{}: already v2", path.display());
            std::process::exit(0);
        }
    }

    // Parse to SourceRules (preserves OR), re-emit as v2.
    let sources: Vec<SourceRule> =
        rules_file::read_source(&path).map_err(|e| anyhow::anyhow!("{}", e))?;

    if dry_run {
        #[derive(serde::Serialize)]
        struct Wrapper<'a> {
            rules: &'a [SourceRule],
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&Wrapper { rules: &sources })?
        );
        return Ok(());
    }

    rules_file::write_source(&path, &sources).map_err(|e| anyhow::anyhow!("{}", e))?;
    println!(
        "migrated {} ({} rule(s)) to v2",
        path.display(),
        sources.len()
    );
    Ok(())
}

fn handle_catalogue(out: PathBuf) -> anyhow::Result<()> {
    use phronesis_mcp::catalogue;

    let page = match std::fs::read_to_string(&out) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", out.display());
            std::process::exit(1);
        }
    };
    let generated = catalogue::render_rules_html();
    let spliced = match catalogue::splice(&page, &generated) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {} in {}", e, out.display());
            std::process::exit(1);
        }
    };
    std::fs::write(&out, &spliced)?;
    let rules = generated.matches("<article class=\"rule\"").count();
    println!(
        "regenerated {} ({} rules) at v{}",
        out.display(),
        rules,
        env!("CARGO_PKG_VERSION")
    );
    Ok(())
}

fn handle_migrate_extracted_rules(path: PathBuf, dry_run: bool) -> anyhow::Result<()> {
    use phronesis_mcp::rules_file::{self, SourceRule};

    let mut sources: Vec<SourceRule> =
        rules_file::read_source(&path).map_err(|e| anyhow::anyhow!("{}", e))?;
    let summary = migrate_extracted::migrate_extracted(&mut sources);

    if summary.examined == 0 {
        println!("no extracted rules found in {}", path.display());
        return Ok(());
    }
    if summary.changed == 0 {
        println!(
            "{} extracted rule(s) already migrated in {}; nothing to do",
            summary.examined,
            path.display()
        );
        return Ok(());
    }

    if dry_run {
        #[derive(serde::Serialize)]
        struct Wrapper<'a> {
            rules: &'a [SourceRule],
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&Wrapper { rules: &sources })?
        );
        return Ok(());
    }

    rules_file::write_source(&path, &sources).map_err(|e| anyhow::anyhow!("{}", e))?;
    println!(
        "migrated {} extracted rule(s) in {} ({} prefix(es) stripped, {} demoted to warn, {} demoted to log)",
        summary.changed,
        path.display(),
        summary.prefixes_stripped,
        summary.demoted_to_warn,
        summary.demoted_to_log
    );
    Ok(())
}

fn handle_memory_drift(
    path: PathBuf,
    memory_dir: Option<PathBuf>,
    json: bool,
    suggest: bool,
) -> anyhow::Result<()> {
    use phronesis_mcp::memory_drift::{
        DriftError, default_memory_dir, render_json, render_table, run_with_dir, suggest_rule,
    };
    let root = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|p| p.join(&path))
            .unwrap_or(path)
    };
    let dir = memory_dir.unwrap_or_else(|| default_memory_dir(&root));
    match run_with_dir(&root, &dir) {
        Ok(report) => {
            if json {
                println!("{}", render_json(&report));
            } else {
                print!("{}", render_table(&report));
            }
            if suggest {
                let drafts: Vec<String> = report.items.iter().filter_map(suggest_rule).collect();
                if !drafts.is_empty() {
                    eprintln!("\n--- draft rules for uncovered actionable memories ---\n");
                    for draft in drafts {
                        eprintln!("{}\n", draft);
                    }
                }
            }
            Ok(())
        }
        Err(DriftError::MemoryDirMissing(p)) => {
            eprintln!("error: memory directory not found at {}", p);
            eprintln!(
                "hint: Claude Code creates this directory on first save; \
                 try `--memory-dir <path>` to point elsewhere."
            );
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    }
}

fn handle_wiki_drift(
    path: PathBuf,
    wiki_dir: Option<PathBuf>,
    json: bool,
    suggest: bool,
) -> anyhow::Result<()> {
    use phronesis_mcp::wiki_drift::{
        DriftError, render_json, render_table, run, run_with_dir, suggest_rule,
    };
    let root = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|p| p.join(&path))
            .unwrap_or(path)
    };
    // Private routing belongs to explicit CLI use, never automatic drift,
    // graph extraction, or hook-time provenance.
    let wiki_dir = match wiki_dir {
        Some(directory) => Some(directory),
        None => phronesis_mcp::decision_store::configured_directory(&root)?,
    };
    let result = match wiki_dir {
        Some(dir) => run_with_dir(&root, &dir),
        None => run(&root),
    };
    match result {
        Ok(report) => {
            if json {
                println!("{}", render_json(&report));
            } else {
                print!("{}", render_table(&report));
            }
            if suggest {
                let drafts: Vec<String> = report.items.iter().filter_map(suggest_rule).collect();
                if !drafts.is_empty() {
                    eprintln!("\n--- draft rules for uncovered decisions ---\n");
                    for draft in drafts {
                        eprintln!("{}\n", draft);
                    }
                }
            }
            Ok(())
        }
        Err(DriftError::Decisions(phronesis_mcp::wiki::DecisionsError::DirMissing(p))) => {
            eprintln!("error: wiki decisions directory not found at {}", p);
            eprintln!("hint: run `phr-mcp init` to create it, or pass `--wiki-dir <path>`.");
            std::process::exit(1);
        }
        Err(DriftError::Decisions(phronesis_mcp::wiki::DecisionsError::NoDecisionsDir(
            canonical,
            legacy,
        ))) => {
            eprintln!(
                "error: no decisions directory found (checked {} and {})",
                canonical, legacy
            );
            eprintln!(
                "hint: create docs/decisions/ for canonical decisions; `phr-mcp init` \
                 scaffolds the legacy location when canonical is absent. Use `--wiki-dir <path>` to override."
            );
            std::process::exit(1);
        }
        Err(DriftError::Decisions(phronesis_mcp::wiki::DecisionsError::DuplicateId {
            id,
            location,
            first,
            second,
        })) => {
            eprintln!(
                "error: duplicate decision id `{}` in {}: {} and {} both claim it; \
                 merge or remove one copy",
                id, location, first, second
            );
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    }
}

/// Sort the per-file resolution map by unresolved (desc) then ambiguous (desc)
/// then file path (asc), returning the top `n` entries.
fn top_offenders(
    per_file: &std::collections::BTreeMap<String, (usize, usize)>,
    n: usize,
) -> Vec<(String, (usize, usize))> {
    let mut entries: Vec<_> = per_file.iter().map(|(k, v)| (k.clone(), *v)).collect();
    entries.sort_by(|a, b| {
        b.1.0
            .cmp(&a.1.0)
            .then_with(|| b.1.1.cmp(&a.1.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    entries.truncate(n);
    entries
}

fn handle_graph(cmd: GraphCmd) -> anyhow::Result<()> {
    use phronesis_mcp::graph::sync;

    match cmd {
        GraphCmd::Rebuild { path, json } => {
            let out = sync::rebuild(&path)?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "base_edges": out.base,
                        "derived_edges": out.derived,
                        "skipped_items": out.skipped,
                        "migrated_rules": out.migrated_rules,
                        "unresolved_calls": out.unresolved_calls,
                        "ambiguous_calls": out.ambiguous_calls,
                        "per_file_resolution": out.per_file_resolution,
                        "diagnostics": out.diagnostics,
                    })
                );
            } else {
                println!(
                    "Rebuilt graph: {} base edges, {} derived, {} items skipped, {} rules migrated.",
                    out.base, out.derived, out.skipped, out.migrated_rules
                );
                println!(
                    "Resolution: {} calls unresolved, {} ambiguous (dropped, not guessed).",
                    out.unresolved_calls, out.ambiguous_calls
                );
                // Compact top-3 offenders by unresolved then ambiguous.
                let top = top_offenders(&out.per_file_resolution, 3);
                if !top.is_empty() {
                    println!("Top files by unresolved/ambiguous:");
                    for (file, (u, a)) in &top {
                        println!("  {file}: {u} unresolved, {a} ambiguous");
                    }
                }
                // Analysis the run did not perform (spec §8.2). Printed only
                // when a provider actually ran, so the ordinary rebuild line
                // is unchanged for every project that has not opted in.
                for diagnostic in &out.diagnostics {
                    println!("  limitation: {diagnostic}");
                }
            }
            Ok(())
        }
        GraphCmd::Query {
            pattern,
            path,
            limit,
            json,
        } => {
            use phronesis_mcp::graph::{query as q, store};
            let edges = store::load(&store::graph_path(&path))?;
            if edges.is_empty() {
                eprintln!(
                    "phronesis: no graph at {}. Run `phr-mcp graph rebuild` first.",
                    store::graph_path(&path).display()
                );
                return Ok(());
            }
            // No pattern is a discovery request, not an empty result set.
            if pattern.is_empty() {
                let summary = q::relation_summary(&edges);
                if json {
                    println!(
                        "{}",
                        serde_json::json!({ "relations": summary
                        .iter()
                        .map(|(r, n)| serde_json::json!({"relation": r, "edges": n}))
                        .collect::<Vec<_>>() })
                    );
                } else {
                    println!("{:<18} {:>7}", "Relation", "Edges");
                    for (r, n) in &summary {
                        println!("{r:<18} {n:>7}");
                    }
                    println!("\nQuery with: phr-mcp graph query <relation> [arg...]  ('*' = any)");
                }
                return Ok(());
            }

            let pat = q::Pattern::parse(&pattern);
            let total = q::count(&edges, &pat);
            let rows = q::query(&edges, &pat, limit);
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "total": total,
                        "returned": rows.len(),
                        "results": rows
                            .iter()
                            .map(|e| serde_json::json!({
                                "relation": e.p, "args": e.a, "derived": e.d,
                            }))
                            .collect::<Vec<_>>(),
                    })
                );
            } else {
                for e in &rows {
                    println!("{:<18} {}", e.p, e.a.join("  "));
                }
                // Always state the total: a capped list that reported only its
                // own length would read as a complete answer.
                if rows.len() < total {
                    println!(
                        "\n{} of {total} match(es); raise --limit for more.",
                        rows.len()
                    );
                } else {
                    println!("\n{total} match(es).");
                }
                // Same hints the MCP tool returns as `diagnostics`; stderr so
                // the result rows on stdout stay pipeable.
                if total == 0
                    && let Some(diag) = q::query_diagnostics(&edges, &pat)
                {
                    for hint in &diag.suggestions {
                        eprintln!("hint: {hint}");
                    }
                    // A suggestion may point at `sample_argument_patterns`,
                    // which only the JSON envelope would otherwise carry.
                    for sample in &diag.sample_argument_patterns {
                        eprintln!("hint: sample arguments: {}", sample.join("  "));
                    }
                }
            }
            Ok(())
        }
        GraphCmd::Status { path, json } => {
            let index = sync::load_index(&sync::index_path(&path))?;
            let freshness = sync::check_freshness(&path, &index);
            let outdated = matches!(freshness, sync::Freshness::Outdated { .. });
            let drifted = match freshness {
                sync::Freshness::Fresh | sync::Freshness::Outdated { .. } => Vec::new(),
                sync::Freshness::Stale(files) => files,
            };
            let per_file = sync::load_resolution_stats(&path).unwrap_or_default();
            let top = top_offenders(&per_file, 10);
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "fresh": !outdated && drifted.is_empty(),
                        "outdated_format": outdated,
                        "graph_format": index.format,
                        "expected_format": sync::GRAPH_FORMAT,
                        "drifted_files": drifted,
                        "per_file_resolution": per_file,
                        "top_offenders": top,
                    })
                );
            } else if outdated {
                println!(
                    "Graph was built under identity format {} (current is {}). Structural rules will warn, not block.",
                    index.format,
                    sync::GRAPH_FORMAT
                );
                println!("Run `phr-mcp graph rebuild` to resync.");
            } else if drifted.is_empty() {
                println!("Graph is fresh.");
            } else if sync::graph_file_unverified(&drifted) {
                println!(
                    "Graph is unverified: {} does not match the index (missing, truncated, altered, or indexed by an older phronesis). Structural rules will warn, not block.",
                    phronesis_mcp::graph::store::GRAPH_REL_PATH
                );
                for f in drifted.iter().take(10) {
                    println!("  {f}");
                }
                println!("Run `phr-mcp graph rebuild` to resync.");
            } else {
                println!(
                    "Graph is stale: {} file(s) drifted. Structural rules will warn, not block.",
                    drifted.len()
                );
                for f in drifted.iter().take(10) {
                    println!("  {f}");
                }
                println!("Run `phr-mcp graph rebuild` to resync.");
            }
            if !json && !top.is_empty() {
                println!("Resolution hotspots (unresolved then ambiguous):");
                for (file, (u, a)) in &top {
                    println!("  {file}: {u} unresolved, {a} ambiguous");
                }
            }
            Ok(())
        }
        // Deliberately thin: every scrap of result shaping lives in the
        // library so the MCP tool renders the same bytes (§13.2). `graph
        // query` grew two divergent JSON envelopes precisely because each
        // surface built its own.
        GraphCmd::Ownership {
            function,
            path,
            limit,
            json,
        } => {
            use phronesis_mcp::graph::ownership::query as ownership;
            let report = ownership::load(&path, &function, limit)?;
            if json {
                println!("{}", ownership::render_json(&report));
            } else {
                print!("{}", ownership::render_table(&report));
            }
            Ok(())
        }
    }
}

fn handle_pack(cmd: PackCmd) -> anyhow::Result<()> {
    use phronesis_mcp::language_packs::cli;

    match cmd {
        PackCmd::List { path, json } => {
            cli::run_list(&path, json);
            Ok(())
        }
        PackCmd::Validate { dir, json } => {
            if !cli::run_validate(&dir, json) {
                std::process::exit(1);
            }
            Ok(())
        }
        PackCmd::Install {
            dir,
            path,
            dry_run,
            json,
        } => {
            if !cli::run_install(&path, &dir, dry_run, json) {
                std::process::exit(1);
            }
            Ok(())
        }
        PackCmd::Remove { id, path } => {
            if !cli::run_remove(&path, &id) {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

fn handle_doctor(path: PathBuf, host: String, probe: bool, json: bool) -> anyhow::Result<()> {
    use phronesis_mcp::doctor;
    let opts = doctor::DoctorOptions { path, host, probe };
    let report = doctor::run(&opts);
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        doctor::render_table(&report);
    }
    std::process::exit(report.exit_code());
}

fn handle_state(path: PathBuf, json: bool) -> anyhow::Result<()> {
    let entries = phronesis_mcp::state::inspect(&path);
    if json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
        return Ok(());
    }
    if entries.is_empty() {
        println!("No .phronesis state found.");
        return Ok(());
    }
    println!("{:<36} {:<10} {:>10}  FLAGS", "PATH", "CLASS", "SIZE");
    for entry in &entries {
        let mut flags = Vec::new();
        flags.push(if entry.tracked { "tracked" } else { "local" });
        if entry.sensitive {
            flags.push("sensitive");
        }
        println!(
            "{:<36} {:<10} {:>10}  {}",
            entry.path,
            entry.class,
            phronesis_mcp::state::format_bytes(entry.bytes),
            flags.join(", ")
        );
    }
    if entries.iter().any(|entry| entry.sensitive) {
        println!("\nSensitive captures are diagnostic input; scrub or remove them after use.");
    }
    println!("Rebuildable caches only: `phr-mcp clean --cache`.");
    Ok(())
}

fn handle_clean(cache: bool, path: PathBuf) -> anyhow::Result<()> {
    if !cache {
        anyhow::bail!("no cleanup class selected; use --cache");
    }
    let removed = phronesis_mcp::state::clean_cache(&path)?;
    if removed.is_empty() {
        println!("No rebuildable graph cache found.");
    } else {
        println!("Removed rebuildable graph cache:");
        for path in removed {
            println!("  {path}");
        }
        println!(
            "Run `phr-mcp graph rebuild --path {}` to recreate it.",
            path.display()
        );
    }
    Ok(())
}

fn handle_provision(path: PathBuf, dry_run: bool) -> anyhow::Result<()> {
    use phronesis_mcp::local_state;

    let root = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|p| p.join(&path))
            .unwrap_or(path)
    };
    let report = local_state::setup(&root, dry_run)?;
    print!("{}", local_state::render_report(&report));
    Ok(())
}

async fn handle_context(cmd: ContextCmd) -> anyhow::Result<()> {
    use phronesis_mcp::context;

    match cmd {
        ContextCmd::List { path, json } => {
            let root = tokio::fs::canonicalize(path).await?;
            let mut capsules = phronesis_mcp::capsule::read_snapshot(&root)?;
            capsules.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&serde_json::json!({"capsules": capsules}))?
                );
            } else {
                println!("ID\tLIFECYCLE\tPRIORITY\tEMITTED BY");
                for capsule in capsules {
                    println!(
                        "{}\t{}\t{}\t{}",
                        capsule.id, capsule.lifecycle, capsule.priority, capsule.emitted_by
                    );
                }
            }
        }
        ContextCmd::Acknowledge {
            id,
            lease_token,
            path,
        } => {
            let root = tokio::fs::canonicalize(path).await?;
            let removed = phronesis_mcp::capsule::transaction(&root, |storage| {
                let eligible = storage.get_capsule(&id).is_some_and(|capsule| {
                    capsule.lifecycle == phronesis_mcp::capsule::CapsuleLifecycle::NextInteraction
                        && lease_token
                            .as_deref()
                            .is_none_or(|token| capsule.lease_token.as_deref() == Some(token))
                });
                Ok(eligible.then(|| storage.retract(&id)).flatten().is_some())
            })?;
            let _ = phronesis_mcp::action_log::append(
                &phronesis_mcp::action_log::default_path(&root),
                &phronesis_mcp::action_log::LogEntry::new("cli", "acknowledge_emitted_capsule")
                    .with("id", id.clone())
                    .with("removed", removed),
            );
            println!(
                "{}",
                serde_json::json!({"success": true, "removed": removed, "id": id})
            );
        }
        ContextCmd::Retract { id, path } => {
            let root = tokio::fs::canonicalize(path).await?;
            let removed = phronesis_mcp::capsule::transaction(&root, |storage| {
                Ok(storage.retract(&id).is_some())
            })?;
            let _ = phronesis_mcp::action_log::append(
                &phronesis_mcp::action_log::default_path(&root),
                &phronesis_mcp::action_log::LogEntry::new("cli", "retract_emitted_capsule")
                    .with("id", id.clone())
                    .with("removed", removed),
            );
            println!(
                "{}",
                serde_json::json!({"success": true, "removed": removed, "id": id})
            );
        }
        ContextCmd::Predicates { json } => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({"predicates": context::capsule::ALLOWED_PREDICATES})
                );
            } else {
                for predicate in context::capsule::ALLOWED_PREDICATES {
                    println!("{predicate}");
                }
            }
        }
        // A dry run: `render` writes nothing, and `inspect` deliberately does
        // not call `context::emit`, so inspecting cannot contaminate the
        // observations it exists to explain.
        ContextCmd::Inspect { event, path, json } => {
            let root = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()?.join(path)
            };
            let kind = if event == "session" {
                context::ContextEvent::Session
            } else {
                context::ContextEvent::Interaction
            };
            match context::render::render(&root, kind, 5).await {
                None => {
                    // Not configured. Report that plainly rather than showing a
                    // packed body the project would never actually receive.
                    let reason = format!(
                        "no {} — this project has not been initialized with context support; the legacy renderer is in use",
                        context::config::CONTEXT_CONFIG_FILENAME
                    );
                    if json {
                        println!(
                            "{}",
                            serde_json::json!({
                                "event": event,
                                "config_status": {"state": "missing"},
                                "reason": reason,
                            })
                        );
                    } else {
                        println!("event:  {event}");
                        println!("config: {reason}");
                    }
                }
                Some(result) => {
                    let report = result.report();
                    if json {
                        println!("{}", serde_json::to_string(&report)?);
                    } else {
                        print!("{}", report.to_text());
                    }
                }
            }
        }
        ContextCmd::Stats { since, path, json } => {
            let root = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()?.join(path)
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            // An unparseable window must not silently widen to all-time —
            // that would report more data than the operator asked for and
            // look like a real answer.
            let cutoff = match since.as_deref() {
                None => None,
                Some(raw) => match phronesis_mcp::stats::parse_since(raw) {
                    Some(window) => Some(now.saturating_sub(window)),
                    None => anyhow::bail!(
                        "invalid --since `{raw}`; expected a duration like 30m, 7d, or 2w"
                    ),
                },
            };
            let stats = context::metrics::stats(&root, cutoff);
            if json {
                println!("{}", serde_json::to_string(&stats)?);
            } else {
                println!("Payloads:                 {}", stats.payloads);
                println!("Median bytes:             {}", stats.median_bytes);
                println!("Average bytes:            {}", stats.average_bytes);
                println!("p95 bytes:                {}", stats.p95_bytes);
                println!(
                    "Median estimated tokens:  {}",
                    stats.median_estimated_tokens
                );
                println!(
                    "Average estimated tokens: {}",
                    stats.average_estimated_tokens
                );
                println!("p95 estimated tokens:     {}", stats.p95_estimated_tokens);
                println!("Omissions:                {}", stats.omissions);
                for (kind, count) in &stats.omissions_by_kind {
                    println!("  {kind:<22}  {count}");
                }
                println!("Raw truncations:          {}", stats.raw_truncations);
                println!("Average latency (µs):     {}", stats.average_latency_micros);
                println!("p95 latency (µs):         {}", stats.p95_latency_micros);
                if !stats.capsule_selections.is_empty() {
                    println!("Capsule selections:");
                    for (id, count) in &stats.capsule_selections {
                        println!("  {id:<22}  {count}");
                    }
                }
            }
        }
    }
    Ok(())
}

fn handle_decision(cmd: DecisionCmd) -> anyhow::Result<()> {
    use phronesis_mcp::{decision_store, wiki};
    match cmd {
        DecisionCmd::Configure { directory, path } => {
            let root = std::path::absolute(path)?;
            let directory = decision_store::configure(&root, &directory)?;
            println!(
                "configured local decision directory: {}",
                directory.display()
            );
            Ok(())
        }
        DecisionCmd::List {
            path,
            decisions_dir,
            json,
        } => {
            let root = std::path::absolute(path)?;
            let directory = decision_store::override_directory(&root, decisions_dir.as_deref())?;
            let set = wiki::resolve_decisions(
                &root,
                directory.as_deref(),
                wiki::DuplicatePolicy::Reject,
            )?;
            if json {
                let decisions: Vec<_> = set
                    .decisions
                    .iter()
                    .map(|decision| {
                        serde_json::json!({
                            "id": decision.frontmatter.id,
                            "date": decision.frontmatter.date,
                            "status": decision.frontmatter.status.as_str(),
                            "path": decision.path,
                        })
                    })
                    .collect();
                let conflicts: Vec<_> = set
                    .conflicts
                    .iter()
                    .map(|conflict| {
                        serde_json::json!({
                            "id": conflict.id,
                            "canonical": conflict.canonical,
                            "legacy": conflict.legacy,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "decisions": decisions,
                        "conflicts": conflicts,
                    }))?
                );
            } else {
                for decision in set.decisions {
                    println!(
                        "{}\t{}\t{}",
                        decision.frontmatter.id,
                        decision.frontmatter.status.as_str(),
                        decision.path.display()
                    );
                }
                for conflict in set.conflicts {
                    eprintln!("conflicting legacy copy of decision {}", conflict.id);
                }
            }
            Ok(())
        }
        DecisionCmd::New {
            slug,
            path,
            decisions_dir,
        } => {
            let root = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()
                    .map(|p| p.join(&path))
                    .unwrap_or(path)
            };
            // Validate slug: kebab-case, alphanumeric + hyphen, non-empty.
            let valid = !slug.is_empty()
                && slug
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            if !valid {
                eprintln!(
                    "error: invalid slug `{}`. Slugs must match `[a-z0-9-]+` (kebab-case).",
                    slug
                );
                std::process::exit(1);
            }

            let date = today_iso();
            let dir = decision_store::creation_directory(&root, decisions_dir.as_deref())?;
            let filename = format!("{}-{}.md", date, slug);
            let dest = dir.join(&filename);
            if dest.exists() {
                eprintln!(
                    "error: {} already exists; refusing to overwrite.",
                    dest.display()
                );
                std::process::exit(1);
            }
            std::fs::create_dir_all(&dir)
                .map_err(|e| anyhow::anyhow!("create {}: {}", dir.display(), e))?;

            let template = format!(
                "---\n\
                 id: {slug}\n\
                 date: {date}\n\
                 status: proposed\n\
                 enforces: []\n\
                 superseded_by: null\n\
                 tags: []\n\
                 ---\n\
                 \n\
                 # {slug}\n\
                 \n\
                 ## Context\n\
                 \n\
                 What problem are we solving / what observations led here?\n\
                 \n\
                 ## Decision\n\
                 \n\
                 What we decided.\n\
                 \n\
                 ## Enforcement\n\
                 \n\
                 - (none yet — add `enforces:` rule ids in frontmatter when a rule lands)\n\
                 \n\
                 ## Consequences\n\
                 \n\
                 What follows from this.\n",
                slug = slug,
                date = date,
            );
            // create_new also rejects dangling symlinks and concurrent creation.
            use std::io::Write;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dest)?
                .write_all(template.as_bytes())
                .map_err(|e| anyhow::anyhow!("write {}: {}", dest.display(), e))?;
            println!("created {}", dest.display());
            Ok(())
        }
    }
}

/// Context for the `init` subcommand. Bundled so the handler stays at one
/// parameter instead of seven.
struct InitCtx {
    path: PathBuf,
    packs: String,
    language: Option<String>,
    force: bool,
    dry_run: bool,
    rules_only: bool,
    hooks_only: bool,
}

fn handle_init(ctx: InitCtx) -> anyhow::Result<()> {
    let packs_str = match &ctx.language {
        Some(lang) if ctx.packs == "base" => match lang.to_lowercase().as_str() {
            "none" => "none".to_string(),
            "minimal" => "base".to_string(),
            other => format!("base,{}", other),
        },
        _ => ctx.packs,
    };
    let pack_list = init::parse_packs(&packs_str).map_err(|e| anyhow::anyhow!("{}", e))?;
    let opts = init::InitOpts {
        project_root: ctx.path,
        packs: pack_list,
        force: ctx.force,
        dry_run: ctx.dry_run,
        rules_only: ctx.rules_only,
        hooks_only: ctx.hooks_only,
    };
    let report = init::run(opts).map_err(|e| anyhow::anyhow!("{}", e))?;
    for step in &report.steps {
        println!("{}", step);
    }
    for warning in &report.warnings {
        eprintln!("⚠ {}", warning);
    }
    if ctx.dry_run {
        println!("\n(dry-run: nothing was written)");
    } else {
        println!(
            "\nNext: restart Claude Code / Gemini CLI, or review project hooks with Codex `/hooks`."
        );
    }
    Ok(())
}

fn handle_install(dry_run: bool) -> anyhow::Result<()> {
    let report = init::install_globally(dry_run).map_err(|e| anyhow::anyhow!("{}", e))?;
    for step in &report.steps {
        println!("{}", step);
    }
    for warning in &report.warnings {
        eprintln!("⚠ {}", warning);
    }
    if dry_run {
        println!("\n(dry-run: nothing was written)");
    } else {
        println!(
            "\nNext: restart Claude Code / Gemini CLI to pick up the user-level MCP server. \
             Codex setup is project-local; run `phr-mcp init --hooks-only` in each Codex project, \
             then review the generated hooks with `/hooks`."
        );
    }
    Ok(())
}

fn handle_uninstall(dry_run: bool) -> anyhow::Result<()> {
    let report = init::uninstall_globally(dry_run).map_err(|e| anyhow::anyhow!("{}", e))?;
    for step in &report.steps {
        println!("{}", step);
    }
    if dry_run {
        println!("\n(dry-run: nothing was written)");
    }
    Ok(())
}
