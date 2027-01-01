//! Top-level clap surface: the `phr-mcp` parser and its subcommands.

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

use super::chronology::ChronologyCmd;
use super::context::ContextCmd;
use super::coverage_args::CoverageCmd;
use super::decision::DecisionCmd;
use super::drift::DriftArgs;
use super::graph::GraphCmd;
use super::ops::PackCmd;
use super::report::SignalAction;

/// `init --test-first[=...]`.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(super) enum TestFirstArg {
    /// Hold source edits
    Block,
    /// Only warn
    Warn,
    /// Remove the rule
    Off,
}

#[derive(Parser)]
#[command(
    name = "phr-mcp",
    version,
    about = "MCP server for the phronesis RETE rules engine"
)]
pub(super) struct Cli {
    #[command(subcommand)]
    pub(super) command: Option<Command>,
}

#[derive(Subcommand)]
pub(super) enum SealCmd {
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
#[derive(Subcommand)]
pub(super) enum LogCmd {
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
pub(super) enum Command {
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
        /// Turn on the optional test-first rule: hold a source edit until a
        /// new or changed test has been seen to fail. Works in new and
        /// existing projects and refreshes the hooks; other rules stay as
        /// they are. `--test-first=warn` only warns, `--test-first=off`
        /// removes the rule.
        #[arg(
            long,
            value_enum,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "block",
            conflicts_with = "hooks_only"
        )]
        test_first: Option<TestFirstArg>,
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
    /// Ask the work calendar of the opt-in `chronology` pack.
    Chronology {
        #[command(subcommand)]
        cmd: ChronologyCmd,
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
