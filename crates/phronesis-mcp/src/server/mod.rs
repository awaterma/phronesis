//! MCP server: the full tool surface phronesis exposes to MCP clients
//! (Claude Code, Gemini CLI, and any other MCP-capable host).
//!
//! The `#[tool_router]` macro from `rmcp` requires the `#[tool]` methods to
//! live in a single `impl` block, so that block is here as thin wrappers. The
//! handler bodies (`*_impl`) live in the domain submodules. Parameter types
//! live in `server_params.rs` and persistence helpers in
//! `server_persistence.rs`.

mod capsules;
mod execution;
mod facts;
mod graph;
mod history;
mod markdown;
mod packs;
mod properties;
mod providers;
mod rules;
mod work;

use crate::action_log;
use crate::action_log::LogEntry;
use crate::rules_file;
use crate::security;
use phr::{Consequence, LookupRegistry, ReteNetwork};
use rmcp::ErrorData as McpError;
use rmcp::handler::server::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::*;
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::Mutex;

pub use markdown::{extract_rules_from_markdown, parse_callout, strip_directive_prefix};
// Parameter types are re-exported so callers referencing
// `crate::server::AddRuleParams` etc. still resolve.
pub use crate::server_params::*;

#[derive(Clone)]
pub struct EpistemeMcp {
    pub(crate) network: Arc<Mutex<ReteNetwork>>,
    /// The lookup-tool registry is plumbed through the server but not yet
    /// exposed via an MCP tool — the current MCP surface only addresses rules
    /// and facts. Kept here so a future `invoke_tool` MCP method can dispatch
    /// against it without restructuring the server's state.
    #[allow(dead_code)]
    pub(crate) registry: Arc<Mutex<LookupRegistry>>,
    pub(crate) consequences: Arc<Mutex<Vec<Consequence>>>,
    /// Side-channel map from rule_id → phase ("pre"/"post"). Populated when
    /// rules are added or loaded; consulted on save so the round-trip is
    /// lossless. The phronesis `Rule` struct itself has no phase concept.
    pub(crate) phase_map: Arc<Mutex<HashMap<String, String>>>,
    /// IDs whose winning definition belongs to the project rules file. Rules
    /// from team/personal layers are deliberately excluded from autosave.
    pub(crate) persistent_rule_ids: Arc<Mutex<HashSet<String>>>,
    pub(crate) managed_rule_ids: Arc<Mutex<HashSet<String>>>,
    pub(crate) managed_signature: Arc<Mutex<String>>,
    /// Project definitions currently shadowed by a later layer. They remain
    /// on disk unchanged even though their winner is the external definition.
    pub(crate) shadowed_project_rules: Arc<Mutex<HashMap<String, rules_file::DiskRule>>>,
    /// Why the rules on disk did not load at startup (or at the last
    /// rule-writing call). While set, the in-memory network does not hold the
    /// user's rules, so every rule-writing tool refuses rather than replace
    /// the file with a partial set. Cleared once the file loads again.
    pub(crate) disk_load_error: Arc<Mutex<Option<String>>>,
    tool_router: ToolRouter<Self>,
}

impl Default for EpistemeMcp {
    fn default() -> Self {
        Self::new()
    }
}

impl EpistemeMcp {
    pub fn new() -> Self {
        Self {
            network: Arc::new(Mutex::new(crate::net::build_network())),
            registry: Arc::new(Mutex::new(LookupRegistry::new())),
            consequences: Arc::new(Mutex::new(Vec::new())),
            phase_map: Arc::new(Mutex::new(HashMap::new())),
            persistent_rule_ids: Arc::new(Mutex::new(HashSet::new())),
            managed_rule_ids: Arc::new(Mutex::new(HashSet::new())),
            managed_signature: Arc::new(Mutex::new(String::new())),
            shadowed_project_rules: Arc::new(Mutex::new(HashMap::new())),
            disk_load_error: Arc::new(Mutex::new(None)),
            tool_router: Self::tool_router(),
        }
    }

    fn ok_text(text: String) -> Result<CallToolResult, McpError> {
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
    }

    /// Return a machine-readable MCP result while retaining JSON text for
    /// clients that do not yet consume `structuredContent`.
    ///
    /// MCP structured results must be objects. Keeping that invariant here
    /// prevents collection tools from accidentally exposing top-level arrays,
    /// which several SDKs reject even when the same array is valid JSON text.
    fn ok_json(value: serde_json::Value) -> Result<CallToolResult, McpError> {
        if !value.is_object() {
            return Err(Self::err("structured MCP results must be JSON objects"));
        }
        Ok(CallToolResult::structured(value))
    }

    fn ok_collection(
        key: &'static str,
        values: impl serde::Serialize,
    ) -> Result<CallToolResult, McpError> {
        let values = serde_json::to_value(values).map_err(|e| Self::err(e.to_string()))?;
        let mut envelope = serde_json::Map::new();
        envelope.insert(key.to_string(), values);
        Self::ok_json(serde_json::Value::Object(envelope))
    }

    pub(crate) fn err(msg: impl ToString) -> McpError {
        McpError::new(ErrorCode(-1), msg.to_string(), None::<serde_json::Value>)
    }

    /// Returns true when `PHRONESIS_NO_AUTOPERSIST=1` is set. Tests of the
    /// explicit `save_rules` / `load_rules_file` tools set this to keep
    /// autoload/autosave from interfering with their isolation assertions.
    pub(crate) fn autopersist_disabled() -> bool {
        std::env::var("PHRONESIS_NO_AUTOPERSIST").is_ok()
    }

    /// Append an MCP-side event to `.phronesis/log.jsonl`. Best-effort: log
    /// failures are intentionally swallowed because we never want logging
    /// to alter the MCP tool's return value.
    fn log_event(event: &str, build: impl FnOnce(LogEntry) -> LogEntry) {
        let entry = build(LogEntry::new("mcp", event));
        let path = action_log::default_path(&security::project_root());
        let _ = action_log::append(&path, &entry);
    }
}

// --- Tool surface ---

#[tool_router]
impl EpistemeMcp {
    // ── Rules Management ──

    #[tool(
        description = "Add a rule to the RETE network. A rule whose id is already loaded is replaced (an update), never duplicated; its phase is kept unless `phase` is given."
    )]
    async fn add_rule(
        &self,
        Parameters(params): Parameters<AddRuleParams>,
    ) -> Result<CallToolResult, McpError> {
        self.add_rule_impl(params).await
    }

    #[tool(
        description = "List all rules currently loaded in the RETE network. Returns {rules: [...]} as structured JSON."
    )]
    async fn list_rules(&self) -> Result<CallToolResult, McpError> {
        self.list_rules_impl().await
    }

    #[tool(description = "Get a specific rule by its ID")]
    async fn get_rule(
        &self,
        Parameters(params): Parameters<RuleIdParam>,
    ) -> Result<CallToolResult, McpError> {
        self.get_rule_impl(params).await
    }

    #[tool(description = "Remove a rule from the RETE network by its ID")]
    async fn remove_rule(
        &self,
        Parameters(params): Parameters<RuleIdParam>,
    ) -> Result<CallToolResult, McpError> {
        self.remove_rule_impl(params).await
    }

    // ── Extensible Predicate Providers ──

    #[tool(
        description = "Create a sandboxed Rhai fact provider under `.phronesis/predicates/`. Providers receive a normalized read-only `event` and call `emit_fact(predicate, args)` to add project-defined LHS predicates before RETE matching. The script is validated before writing. Existing providers are never replaced unless `replace=true`."
    )]
    async fn add_predicate_provider(
        &self,
        Parameters(params): Parameters<AddPredicateProviderParams>,
    ) -> Result<CallToolResult, McpError> {
        self.add_predicate_provider_impl(params).await
    }

    #[tool(description = "List project Rhai predicate providers in deterministic load order")]
    async fn list_predicate_providers(
        &self,
        Parameters(_params): Parameters<ListPredicateProvidersParams>,
    ) -> Result<CallToolResult, McpError> {
        self.list_predicate_providers_impl().await
    }

    #[tool(description = "Read one project Rhai predicate provider by name")]
    async fn get_predicate_provider(
        &self,
        Parameters(params): Parameters<PredicateProviderNameParam>,
    ) -> Result<CallToolResult, McpError> {
        self.get_predicate_provider_impl(params).await
    }

    #[tool(
        description = "Evaluate a Rhai predicate-provider script against a supplied normalized event without writing it. Returns the facts it would emit; use this before add_predicate_provider."
    )]
    async fn test_predicate_provider(
        &self,
        Parameters(params): Parameters<TestPredicateProviderParams>,
    ) -> Result<CallToolResult, McpError> {
        self.test_predicate_provider_impl(params).await
    }

    #[tool(description = "Remove one project Rhai predicate provider by name")]
    async fn remove_predicate_provider(
        &self,
        Parameters(params): Parameters<PredicateProviderNameParam>,
    ) -> Result<CallToolResult, McpError> {
        self.remove_predicate_provider_impl(params).await
    }

    // ── Facts Management ──

    #[tool(description = "Assert a fact into working memory")]
    async fn assert_fact(
        &self,
        Parameters(params): Parameters<AssertFactParams>,
    ) -> Result<CallToolResult, McpError> {
        self.assert_fact_impl(params).await
    }

    #[tool(
        description = "Read what a target durably did for one operation and record it as the host-owned fact observed_effect(operation, binding, state). Runs the observer configured under that id in .phronesis/observers.json; the caller cannot supply the command. `binding` is your digest of the exact operation, so rules can join it against the approved operation. State is committed (with receipt), rejected, no_effect, or unavailable when the target could not be read. A new observation of the same operation replaces the earlier one. Returns {observer, operation, binding, state, receipt, reason}."
    )]
    async fn observe_effect(
        &self,
        Parameters(params): Parameters<ObserveEffectParams>,
    ) -> Result<CallToolResult, McpError> {
        self.observe_effect_impl(params).await
    }

    #[tool(description = "Retract a fact from working memory")]
    async fn retract_fact(
        &self,
        Parameters(params): Parameters<FactIdParam>,
    ) -> Result<CallToolResult, McpError> {
        self.retract_fact_impl(params).await
    }

    #[tool(
        description = "List or query facts in working memory. No params → all facts. `predicate` → facts with that predicate, optionally narrowed by `arg_filters` (positional arg = value constraints). `predicates` → facts whose predicate is in the set. Results are sorted by fact id and returned as {facts: [...]} structured JSON."
    )]
    async fn list_facts(
        &self,
        Parameters(params): Parameters<PredicateFilter>,
    ) -> Result<CallToolResult, McpError> {
        self.list_facts_impl(params).await
    }

    #[tool(description = "Get a specific fact by its ID")]
    async fn get_fact(
        &self,
        Parameters(params): Parameters<FactIdParam>,
    ) -> Result<CallToolResult, McpError> {
        self.get_fact_impl(params).await
    }

    #[tool(description = "List rule-emitted durable context capsules")]
    async fn list_emitted_capsules(&self) -> Result<CallToolResult, McpError> {
        self.list_emitted_capsules_impl().await
    }

    #[tool(description = "Acknowledge delivery of a next_interaction emitted capsule; idempotent")]
    async fn acknowledge_emitted_capsule(
        &self,
        Parameters(params): Parameters<EmittedCapsuleIdParam>,
    ) -> Result<CallToolResult, McpError> {
        self.acknowledge_emitted_capsule_impl(params).await
    }

    #[tool(description = "Retract a rule-emitted durable context capsule; idempotent")]
    async fn retract_emitted_capsule(
        &self,
        Parameters(params): Parameters<EmittedCapsuleIdParam>,
    ) -> Result<CallToolResult, McpError> {
        self.retract_emitted_capsule_impl(params).await
    }

    // ── Execution ──

    #[tool(
        description = "Execute all pending agenda items, returning fired actions and generated consequences"
    )]
    async fn fire_rules(&self) -> Result<CallToolResult, McpError> {
        self.fire_rules_impl().await
    }

    #[tool(
        description = "Peek at the current agenda (pending rule activations). Returns {agenda: [...]} as structured JSON."
    )]
    async fn get_agenda(&self) -> Result<CallToolResult, McpError> {
        self.get_agenda_impl().await
    }

    #[tool(
        description = "Check for active Constraint-type consequences, optionally filtered by predicate"
    )]
    async fn check_constraints(
        &self,
        Parameters(params): Parameters<PredicateFilter>,
    ) -> Result<CallToolResult, McpError> {
        self.check_constraints_impl(params).await
    }

    // ── Consequence Query ──

    #[tool(
        description = "Get accumulated consequences, optionally filtered by kind (event, snapshot, constraint, affordance). Returns {consequences: [...]} as structured JSON."
    )]
    async fn get_consequences(
        &self,
        Parameters(params): Parameters<KindFilter>,
    ) -> Result<CallToolResult, McpError> {
        self.get_consequences_impl(params).await
    }

    // ── Rules Extraction ──

    #[tool(
        description = "Submit a markdown file from the project for rules extraction. Parses the file for enforceable patterns and constraints, converts them to phronesis Rules, and loads them into the RETE network. Path must resolve inside the project root."
    )]
    async fn extract_rules(
        &self,
        Parameters(params): Parameters<FilePathParam>,
    ) -> Result<CallToolResult, McpError> {
        self.extract_rules_impl(params).await
    }

    #[tool(
        description = "Persist the current in-memory rules to .phronesis/rules.json. By default merges with the existing file (rules with matching IDs are updated; new rules append; disk-only rules are preserved). Use dry_run to preview without writing."
    )]
    async fn save_rules(
        &self,
        Parameters(params): Parameters<SaveRulesParams>,
    ) -> Result<CallToolResult, McpError> {
        self.save_rules_impl(params).await
    }

    #[tool(
        description = "Hydrate the in-memory network from .phronesis/rules.json. Adds each rule (preserving its phase) and skips rules whose ID already exists. After a load error, a repaired file replaces the loaded rules wholesale (with autopersist on; without it the load stays additive, keeping rules added in memory)."
    )]
    async fn load_rules_file(
        &self,
        Parameters(_): Parameters<LoadRulesFileParams>,
    ) -> Result<CallToolResult, McpError> {
        self.load_rules_file_impl().await
    }

    #[tool(
        description = "Declare which section of a patterns-guide document the agent is currently working in. Retracts any previous section-context fact and asserts `markdown_rule(file, section)`. Patterns-guide rules with matching conditions will fire on the next `fire_rules`."
    )]
    async fn set_section_context(
        &self,
        Parameters(params): Parameters<SetSectionContextParams>,
    ) -> Result<CallToolResult, McpError> {
        self.set_section_context_impl(params).await
    }

    #[tool(
        description = "Retract the current section context fact. Patterns-guide rules will stop firing until `set_section_context` is called again."
    )]
    async fn clear_section_context(
        &self,
        Parameters(_): Parameters<ClearSectionContextParams>,
    ) -> Result<CallToolResult, McpError> {
        self.clear_section_context_impl().await
    }

    #[tool(
        description = "Read entries from the action log at .phronesis/log.jsonl. Default returns the most recent 100 entries across both hook and MCP events in {entries: [...]} structured JSON. Filter by `kind` (hook|mcp), `event` name, `since` timestamp, or `only_nonzero_exit: true` to find blocks/warnings."
    )]
    async fn get_action_log(
        &self,
        Parameters(params): Parameters<GetActionLogParams>,
    ) -> Result<CallToolResult, McpError> {
        self.get_action_log_impl(params).await
    }

    #[tool(description = "Clear all accumulated consequences from memory")]
    async fn clear_consequences(&self) -> Result<CallToolResult, McpError> {
        self.clear_consequences_impl().await
    }

    #[tool(
        description = "Aggregate rule-firing statistics from the action log (per-rule blocked/warned counts, last-fired timestamp, window label). Mirrors the `phr-mcp stats` CLI. Optional filters: `since` (e.g. \"7d\"), `rule` (single rule id), `format` (\"json\" default, or \"table\")."
    )]
    async fn get_stats(
        &self,
        Parameters(params): Parameters<GetStatsParams>,
    ) -> Result<CallToolResult, McpError> {
        self.get_stats_impl(params).await
    }

    #[tool(
        description = "Audit the project tree for violations of phronesis rules. Unlike the pre-check hook (which only sees diffs), this runs each opted-in rule's predicates against every matching file's current contents and reports per-rule violation counts plus the specific files and lines. Use this to find grandfathered tech debt, prioritize cleanup, or measure debt shrinkage over time. Optional filters: `rule` (single rule id), `path` (subdirectory), `format` (\"json\" default, or \"table\"). Each call writes a snapshot to the action log so `get_debt_trend` can show shrinkage over time."
    )]
    async fn audit_codebase(
        &self,
        Parameters(params): Parameters<AuditCodebaseParams>,
    ) -> Result<CallToolResult, McpError> {
        self.audit_codebase_impl(params).await
    }

    #[tool(
        description = "Show debt-over-time by diffing audit snapshots from the action log. Each `audit_codebase` call writes a snapshot; this tool reads them back and reports per-rule hit counts across snapshots plus net change (negative = improvement). Use after running audit_codebase a few times to see whether cleanup is making progress. Optional filters: `last` (default 5), `since` (e.g. \"7d\"), `rule`, `format` (\"json\" default, or \"table\")."
    )]
    async fn get_debt_trend(
        &self,
        Parameters(params): Parameters<GetDebtTrendParams>,
    ) -> Result<CallToolResult, McpError> {
        self.get_debt_trend_impl(params).await
    }

    #[tool(
        description = "Detect drift between written guidance and enforced rules across every corpus: root and package-level CLAUDE.md/AGENTS.md imperatives, Claude Code auto-memory entries, ADR decisions under docs/decisions/ (legacy .phronesis/wiki/decisions/ still read), and rules naming code the graph no longer defines. Read-only, heuristic, no LLM call — output is a triage list, not ground truth. `source` selects one of \"claude_md\", \"memory\", \"wiki\", \"code\", or \"all\" (default). With \"all\" the response is a bounded summary: use a single source plus a higher `limit` for detail. A corpus that does not exist is reported as unavailable rather than failing the call. Optional: `limit` (default 5, max 50), `format` (\"json\" default or \"table\"), `suggest` (default false — set true to get a draft rule per item, which is large), `memory_dir`, `wiki_dir`."
    )]
    async fn get_drift(
        &self,
        Parameters(params): Parameters<GetDriftParams>,
    ) -> Result<CallToolResult, McpError> {
        self.get_drift_impl(params).await
    }

    #[tool(
        description = "Query the structural code graph at `.phronesis/graph.jsonl` — a map of code, configuration, and governance relationships built by the PostToolUse sensor. Relations include `defines_fn`, `tested_by`, `imports`, `test_imports` (a `use` under `#[cfg(test)]`; excluded from `in_cycle`), `in_cycle`, `generates`, `deserializes`, `data_flows_to`, `decision_enforces` [decision, rule], `rule_governed_by` [rule, decision], `decision_missing_rule`, `proposed_decision_enforces`, `superseded_decision_enforces`, and `rule_without_decision`. Use `\"*\"` for an unconstrained position; embedded `*` and `?` are globs. A bare name (no `*` or `?`) also matches a suffix of a fully qualified ID that starts right after a `:` — a `::` separator or a prefix such as `rust:` — so `fire_all_consequences`, `ReteNetwork::fire_all_consequences`, and `phronesis::wme` all resolve. Worked examples: tests covering a function -> `tested_by my_fn *`; Config flowing into consumers -> `data_flows_to yaml:* *`; accepted ADRs governing a rule -> `rule_governed_by no-unwrap *`. Omit `relation` or pass `\"overview\"` to inspect vocabulary and edge distribution. When queries return 0 results, structured diagnostics provide triage and format suggestions. Call `rebuild_code_graph` if the graph has never been built or its status is stale or outdated."
    )]
    async fn query_code_graph(
        &self,
        Parameters(params): Parameters<QueryCodeGraphParams>,
    ) -> Result<CallToolResult, McpError> {
        self.query_code_graph_impl(params).await
    }

    #[tool(
        description = "Read the shared static and observed test evidence report for one exact canonical function identity. Returns schema version 1 with graph and coverage status plus rows for direct calls, static reach, binary reach, and current per-test observations. Unknown functions and unavailable or stale sources are reported in the JSON result; this tool never rebuilds or mutates either store."
    )]
    async fn get_test_evidence(
        &self,
        Parameters(params): Parameters<GetTestEvidenceParams>,
    ) -> Result<CallToolResult, McpError> {
        self.get_test_evidence_impl(params).await
    }

    #[tool(
        description = "Explain the indexed Rust ownership evidence for a function, grouped by function and site. Returns, per function: every observed site (clone / filter / await / mutation / synchronous lock) with its source location and the literal operation observed; the derived structural relationships (`filter_before_clone`, `clone_before_await`, `read_before_mutation`, `lock_scope_ends_before_await`) each naming the sites that support it; the evidence level and provider behind every site; type-inference and MIR availability including `unavailable`, `partial`, `failed`, and `stale`; and the explicit limit of each claim. `function` is a canonical Rust function ID, a glob (`*` / `?`), or a bare name such as `Scheduler::acquire`, matching `query_code_graph` semantics. This is evidence, not a verdict: an empty result means no indexed ownership evidence matched, never that the code has no ownership concern. Opt-in per project via `[ownership.rust]` in `.phronesis/graph.toml`; the project root is server-controlled and this tool takes no filesystem path."
    )]
    async fn query_ownership_evidence(
        &self,
        Parameters(params): Parameters<OwnershipEvidenceParams>,
    ) -> Result<CallToolResult, McpError> {
        self.query_ownership_evidence_impl(params).await
    }

    #[tool(
        description = "Select the tests relevant to the working tree's uncommitted changes — the same selection as `phr-mcp coverage select --json`. Returns the changed function and branch regions and, per test, its evidence kind: `coverage_observation` (imported per-test coverage hit a changed region), `coverage_observation_stale` (a hit imported at another revision), or `static_reach` (a code-graph edge reaches a changed function, transitively — broad for central functions). `static_note` explains when graph-based selection was omitted (e.g. the graph is stale: call `rebuild_code_graph`), `coverage_note` when imported coverage cannot be trusted, and `no_coverage_semantics` lists edited files that are evaluated rather than executed. `limit` caps `tests` (default 100, 0 = all); `total_tests` is always the full count. The project root is server-controlled; this tool takes no filesystem path."
    )]
    async fn select_tests(
        &self,
        Parameters(params): Parameters<SelectTestsParams>,
    ) -> Result<CallToolResult, McpError> {
        self.select_tests_impl(params).await
    }

    #[tool(
        description = "Report whether the current project's derived code graph is missing, fresh, stale, or built with an outdated format. Returns generation, indexed-file and edge counts, drifted files, and rule-binding state as structured JSON."
    )]
    async fn get_code_graph_status(&self) -> Result<CallToolResult, McpError> {
        self.get_code_graph_status_impl().await
    }

    #[tool(
        description = "List built-in and project-installed starter language packs for the current project: id, version, origin (built_in/installed), location, extensions, grammar, declared capabilities, per-capability activation status, and validation status/diagnostics. A damaged or removed pack stays visible with diagnostics rather than being silently dropped. Refreshed on every call; never executes a pack's query, script, or fixture, installs anything, or rebuilds the graph."
    )]
    async fn list_language_packs(&self) -> Result<CallToolResult, McpError> {
        self.list_language_packs_impl().await
    }

    #[tool(
        description = "Rebuild the current project's derived code graph from tracked source (Rust, Python, TypeScript/JavaScript, Swift, Java, Lua), reconcile rule bindings, and return the resulting fresh status as structured JSON. The project root is server-controlled; this tool does not accept a filesystem path."
    )]
    async fn rebuild_code_graph(&self) -> Result<CallToolResult, McpError> {
        self.rebuild_code_graph_impl().await
    }

    #[tool(
        description = "Report the confidence band (high/medium/low) and the grounded signals (compile / tests / known-bug) for the open work unit, or `subject` if given. Confidence scoring gates `git commit` on whether the suggested code compiles, its tests pass, and any known-bug test went green. Read-only; reflects `.phronesis/outcomes/`. Returns JSON `{subject, band, signals}`, or `{subject: null}` when no work unit is open. Opt-in per project via `.phronesis/confidence.json`."
    )]
    async fn get_confidence(
        &self,
        Parameters(params): Parameters<GetConfidenceParams>,
    ) -> Result<CallToolResult, McpError> {
        self.get_confidence_impl(params).await
    }

    #[tool(
        description = "Return the journey_* facts that would be asserted right now against `.phronesis/journey/events.jsonl` and the loaded rules — the agent's trajectory at a glance. Optionally pass `explain_rule` to filter to a single rule's referenced facts. Mirrors the `phr-mcp journey` CLI; reads the journey journal + journey.json + rules.json. JSON array of `{predicate, selector, window, extra, rules}` rows. Pass `include_lifecycle: true` to get `{\"facts\": [...], \"lifecycle\": [...]}` instead, adding the recent lifecycle records (sub-agent start/stop, prompts with `fresh`/`mid_turn`/`correction` mode, interrupts, turn stops, commits); prompt text is never included."
    )]
    async fn get_journey(
        &self,
        Parameters(params): Parameters<GetJourneyParams>,
    ) -> Result<CallToolResult, McpError> {
        self.get_journey_impl(params).await
    }

    #[tool(
        description = "Declare a confidence work unit ('subject') — e.g. a cross-language translation or a discrete suggestion — and return its current confidence report. Sets the open subject so subsequent build/test runs accrue grounded signals to it, and records a `unit_start` lifecycle event naming the work item. Optionally pass `spec` (a repo-relative path to the spec this work is built to; it must exist) or `bug_id` (an id from `.phronesis/bugs.json`, which names the unit `bug-<id>` and carries the bug's test name; an unknown id is an error). Returns JSON `{subject, unit_id, summary, spec, band, signals}`; `subject` is the id actually opened, which `bug_id` may rename. Confidence is opt-in per project via `.phronesis/confidence.json`."
    )]
    async fn submit_suggestion(
        &self,
        Parameters(params): Parameters<SubmitSuggestionParams>,
    ) -> Result<CallToolResult, McpError> {
        self.submit_suggestion_impl(params).await
    }

    #[tool(
        description = "Transition a property's status (SPEC-property-ontology.md §4): the promotion act. `because` is required — every transition must name its reason. The transition is journaled as kind:mcp in log.jsonl with the property, old status, new status, and the reason. Statuses: observed | candidate | corroborated | accepted | verified | rejected | superseded. This is the ONLY way to change a property's status — rules report eligibility, never promote."
    )]
    async fn set_property_status(
        &self,
        Parameters(params): Parameters<crate::server_params::SetPropertyStatusParams>,
    ) -> Result<CallToolResult, McpError> {
        self.set_property_status_impl(params).await
    }
}

/// The `instructions` string a connected MCP client receives in
/// `ServerInfo`: a compact version of `docs/guides/FOR_AGENTS.md`. Every backticked
/// snake_case name here must be a registered tool — see
/// `server_instructions_tests`.
pub(crate) const SERVER_INSTRUCTIONS: &str = "\
Phronesis keeps structured, inspectable evidence about the code you are changing. \
It provides: durable rules on disk, evaluated by host hooks at every tool call, that can warn about or block an edit; \
a structural code graph (definitions, callers, tests, imports, import cycles) for Rust, Python, TypeScript/JavaScript, Swift, Java, and Lua; \
test selection for your uncommitted changes (`select_tests`); confidence bands derived from build and test outcomes you actually recorded; \
and provenance for every decision (the rule, lookup, or assertion behind it).

It is not a search engine. Use retrieval to find code; use Phronesis to establish and inspect the evidence for a change.

Where to start: call `get_code_graph_status`; if the graph is missing, stale, or outdated, call `rebuild_code_graph`. \
Then `query_code_graph`: omit `relation` to list the relation vocabulary and edge counts. \
Examples: relation `tested_by` with args [\"my_fn\", \"*\"] lists tests that call my_fn; \
relation `calls` with args [\"*\", \"my_fn\"] lists its callers. \
A bare name also matches a suffix of a fully qualified ID that starts right after a `:` (a `::` separator or a prefix such as `rust:`); `*` and `?` are globs. \
Also useful: `audit_codebase` (whole-tree rule scan), `get_confidence` (band and signals for the open work unit), \
`get_action_log` (what hooks allowed, warned, or blocked, and why), `list_rules` / `add_rule` (inspect or add rules), \
`list_language_packs` (built-in and installed starter language packs, with validation status).

Limits: the graph is static, so tested_by means a test calls the function, not that it checks it. \
Unresolved calls are dropped, not guessed, so an empty answer can mean unknown rather than none. \
The graph reflects the last rebuild; check its status after checkout, rename, or rebase (`select_tests` omits graph-based selection while the graph is stale and says why in `static_note`). \
Confidence reflects only outcomes that were recorded.

Full guide: https://github.com/awaterma/phronesis/blob/main/docs/FOR_AGENTS.md";

#[tool_handler(router = self.tool_router)]
impl ServerHandler for EpistemeMcp {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("phr-mcp", env!("CARGO_PKG_VERSION")))
            .with_instructions(SERVER_INSTRUCTIONS)
    }
}

#[cfg(test)]
mod tests;
