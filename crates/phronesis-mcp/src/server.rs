//! MCP server: the full tool surface phronesis exposes to MCP clients
//! (Claude Code, Gemini CLI, and any other MCP-capable host).
//!
//! This file is intentionally large. The `#[tool_router]` macro from
//! `rmcp` requires the `#[tool]` methods to live in a single `impl`
//! block, and splitting that block would scatter ~25 related tool
//! implementations across files for no real cohesion gain — the
//! grouping that matters here is "MCP tool surface", and grouping by
//! that lives in one place. Parameter types live in `server_params.rs`
//! and persistence helpers in `server_persistence.rs`.
//!
//! phronesis-allow: audit-file-loc-high (coherent MCP tool surface)

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use phr::{
    Action, Condition, Consequence, ConsequenceKind, Fact, LookupRegistry, ReteNetwork, Rule,
};
use rmcp::handler::server::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::*;
use rmcp::{ErrorData as McpError, ServerHandler, tool, tool_handler, tool_router};
use tokio::sync::Mutex;

use crate::action_log::{self, LogEntry};
use crate::rules_file;
use crate::security::{
    self, MAX_CONSEQUENCES, MAX_FACTS, MAX_RULES, require_extension, resolve_safe_path,
    validate_args, validate_string,
};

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

    fn audit_response(body: String, diagnostics: &[String]) -> String {
        if diagnostics.is_empty() {
            body
        } else {
            format!("{}\n\n{}", diagnostics.join("\n"), body)
        }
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

    fn code_graph_status(root: &std::path::Path) -> Result<serde_json::Value, McpError> {
        use crate::graph::{bindings, store, sync};

        let graph_path = store::graph_path(root);
        let index_path = sync::index_path(root);
        let available = graph_path.exists() && index_path.exists();
        let index = sync::load_index(&index_path).map_err(|e| Self::err(e.to_string()))?;
        let edges = store::load(&graph_path).map_err(|e| Self::err(e.to_string()))?;
        let base_edges = edges.iter().filter(|edge| !edge.d).count();
        let derived_edges = edges.len().saturating_sub(base_edges);
        let deprecated_rule_predicates =
            sync::deprecated_graph_rule_predicates(root).map_err(|e| Self::err(e.to_string()))?;
        // Derived state: a corrupt sidecar means no hotspots, not no status.
        let per_file_resolution = sync::load_resolution_stats(root)
            .unwrap_or_default()
            .into_iter()
            .map(|(file, (unresolved, ambiguous))| {
                (
                    file,
                    serde_json::json!({"unresolved": unresolved, "ambiguous": ambiguous}),
                )
            })
            .collect::<serde_json::Map<String, serde_json::Value>>();

        let (status, drifted_files, outdated_format) = if !available {
            ("missing", Vec::new(), false)
        } else {
            match sync::check_freshness(root, &index) {
                sync::Freshness::Fresh => ("fresh", Vec::new(), false),
                sync::Freshness::Stale(files) => ("stale", files, false),
                sync::Freshness::Outdated { .. } => ("outdated", Vec::new(), true),
            }
        };

        let binding_set =
            bindings::load(&bindings::bindings_path(root)).map_err(|e| Self::err(e.to_string()))?;
        let bindings_available = binding_set.is_some();
        let mut bound = 0;
        let mut moved = 0;
        let mut stale = 0;
        if let Some(set) = binding_set {
            for binding in set.bindings {
                match binding.state {
                    bindings::BindingState::Bound => bound += 1,
                    bindings::BindingState::Moved => moved += 1,
                    bindings::BindingState::Stale => stale += 1,
                }
            }
        }

        Ok(serde_json::json!({
            "status": status,
            "available": available,
            "fresh": status == "fresh",
            "generation": index.generation,
            "graph_format": index.format,
            "expected_format": sync::GRAPH_FORMAT,
            "outdated_format": outdated_format,
            // On-disk inputs the graph was built from; the graph file's own
            // integrity hash is bookkeeping, and an embedded pack's digest
            // names no file.
            "files_indexed": index
                .entries
                .keys()
                .filter(|file| {
                    file.as_str() != store::GRAPH_REL_PATH
                        && !file.starts_with(phronesis_graph::mcp_support::BUILTIN_PACK_KEY_PREFIX)
                })
                .count(),
            "drifted_files": drifted_files,
            "base_edges": base_edges,
            "derived_edges": derived_edges,
            "rule_predicate_drift": deprecated_rule_predicates,
            "per_file_resolution": per_file_resolution,
            "bindings": {
                "available": bindings_available,
                "bound": bound,
                "moved": moved,
                "stale": stale,
            },
        }))
    }

    /// Grouped ownership evidence for `function`, as the structured payload
    /// the MCP tool returns.
    ///
    /// Split out from the `#[tool]` method for the same reason
    /// [`Self::code_graph_status`] is: it takes an explicit root, so a test
    /// can assert this payload is byte-identical to what the CLI prints
    /// without mutating `PHRONESIS_PROJECT_ROOT` (§13.2). All shaping lives
    /// in `graph::ownership::query`; nothing is added here.
    fn ownership_evidence_payload(
        root: &std::path::Path,
        function: &str,
        limit: usize,
    ) -> Result<serde_json::Value, McpError> {
        use crate::graph::ownership::query as ownership;
        let report =
            ownership::load(root, function, limit).map_err(|e| Self::err(e.to_string()))?;
        serde_json::to_value(&report).map_err(|e| Self::err(e.to_string()))
    }

    /// `PackInventory` for `root`, as the structured payload `list_language_packs`
    /// and `phr-mcp pack list --json` both return — the same underlying
    /// `language_packs::inspect` call either way, so the two surfaces cannot
    /// drift. Takes an explicit root for the same reason
    /// [`Self::ownership_evidence_payload`] does: a test can assert parity
    /// without mutating `PHRONESIS_PROJECT_ROOT`.
    fn language_pack_inventory_payload(
        root: &std::path::Path,
    ) -> Result<serde_json::Value, McpError> {
        let inventory = crate::language_packs::inspect(root);
        serde_json::to_value(&inventory).map_err(|e| Self::err(e.to_string()))
    }

    pub(crate) fn err(msg: impl ToString) -> McpError {
        McpError::new(ErrorCode(-1), msg.to_string(), None::<serde_json::Value>)
    }

    fn validate_rule_params(params: &AddRuleParams) -> Result<(), security::SecurityError> {
        validate_string(&params.id, "rule.id")?;
        for c in &params.conditions {
            validate_string(&c.predicate, "condition.predicate")?;
            validate_args(&c.args, "condition.args")?;
            if let Some(s) = &c.script {
                validate_string(s, "condition.script")?;
            }
        }
        for a in &params.actions {
            validate_string(&a.action_type, "action.action_type")?;
            validate_args(&a.params, "action.params")?;
        }
        Ok(())
    }

    fn validate_fact_params(params: &AssertFactParams) -> Result<(), security::SecurityError> {
        validate_string(&params.id, "fact.id")?;
        validate_string(&params.predicate, "fact.predicate")?;
        validate_args(&params.args, "fact.args")?;
        Ok(())
    }

    fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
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

    /// Validate that `phase` is `"pre"` or `"post"` and return it unchanged,
    /// or return an [`McpError`] if it is neither.
    fn validate_default_phase(phase: &str) -> Result<&str, McpError> {
        if phase == "pre" || phase == "post" {
            Ok(phase)
        } else {
            Err(Self::err(format!(
                "phase must be \"pre\" or \"post\", got: {}",
                phase
            )))
        }
    }

    /// Serialize the opt-in `get_journey` envelope: derived facts plus the
    /// lifecycle records the CLI renders, with the same field names. Only
    /// reached when the caller passes `include_lifecycle: true`.
    fn journey_payload(
        rows: &[crate::journey_cli::JourneyRow],
        lifecycle: &[crate::journey_cli::LifecycleRow],
    ) -> String {
        serde_json::json!({ "facts": rows, "lifecycle": lifecycle }).to_string()
    }
}

// Persistence helpers (autoload, autosave) live in server_persistence.rs.

// --- Input types for tools ---

// Parameter types extracted to server_params.rs to keep server.rs
// focused on the tool surface itself. Re-exported here so callers
// referencing crate::server::AddRuleParams etc. still resolve.
pub use crate::server_params::*;

// --- Tool implementations ---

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
        Self::validate_rule_params(&params).map_err(|e| Self::err(e.to_string()))?;
        self.ensure_autosave_safe().await?;
        // The same shape checks the rules-file loader applies, so a rule the
        // hook would refuse to load is refused here instead of being saved.
        rules_file::check_conditions_nonempty(&params.id, "conditions", params.conditions.len())
            .map_err(Self::err)?;
        rules_file::check_single_action(&params.id, "actions", params.actions.len())
            .map_err(Self::err)?;
        for action in &params.actions {
            rules_file::check_action_type(&params.id, "action_type", &action.action_type)
                .map_err(Self::err)?;
        }
        for action in &params.actions {
            if action.action_type == "emit_capsule" {
                let data = action
                    .data
                    .as_ref()
                    .ok_or_else(|| Self::err("emit_capsule requires structured data"))?;
                crate::capsule::build_capsule(
                    data,
                    &crate::capsule::CapsuleOrigin::validation(&params.id),
                )
                .map_err(Self::err)?;
            }
        }

        // Only record a phase when the caller explicitly set one. Leaving the
        // entry absent lets `save_rules`'s `phase` argument supply the default.
        let explicit_phase = match params.phase.as_deref() {
            None => None,
            Some("pre") | Some("post") => params.phase.clone(),
            Some(other) => {
                return Err(Self::err(format!(
                    "rule `{}`: field `phase` has invalid value `{}`; allowed: pre, post",
                    params.id, other
                )));
            }
        };

        let network = self.network.lock().await;
        // Same id = update. Appending a second rule with the id would put a
        // duplicate on disk, which the loader rejects — locking every hook.
        let replaces = network
            .get_rule_by_id(&params.id)
            .map_err(Self::err)?
            .is_some();
        let existing = network.get_all_rules().map_err(Self::err)?.len();
        if !replaces && existing >= MAX_RULES {
            return Err(Self::err(format!(
                "rule limit reached: {} (max {})",
                existing, MAX_RULES
            )));
        }
        if replaces {
            network.remove_rule(&params.id).map_err(Self::err)?;
        }

        let rule = Rule {
            id: params.id.clone(),
            priority: params.priority,
            conditions: params
                .conditions
                .into_iter()
                .map(|c| Condition {
                    predicate: c.predicate,
                    args: c.args,
                    script: c.script,
                })
                .collect(),
            actions: params
                .actions
                .into_iter()
                .map(|a| Action {
                    action_type: a.action_type,
                    params: a.params,
                    data: a.data,
                })
                .collect(),
        };

        network.add_rule(rule).await.map_err(Self::err)?;
        drop(network);
        let phase_for_log = explicit_phase.clone().unwrap_or_else(|| "pre".to_string());
        if let Some(phase) = explicit_phase {
            self.phase_map.lock().await.insert(params.id.clone(), phase);
        }
        self.persistent_rule_ids
            .lock()
            .await
            .insert(params.id.clone());
        self.autosave().await?;
        Self::log_event("add_rule", |e| {
            e.with("rule_id", params.id.clone())
                .with("priority", params.priority)
                .with("phase", phase_for_log)
        });
        let verb = if replaces { "replaced" } else { "added" };
        Self::ok_text(format!("Rule '{}' {verb}", params.id))
    }

    #[tool(
        description = "List all rules currently loaded in the RETE network. Returns {rules: [...]} as structured JSON."
    )]
    async fn list_rules(&self) -> Result<CallToolResult, McpError> {
        let _ = self.ensure_disk_rules_load().await;
        let network = self.network.lock().await;
        let rules = network.get_all_rules().map_err(Self::err)?;
        drop(network);
        // An empty list is ambiguous; say when it is empty because the rules
        // on disk do not load.
        match self.disk_load_error.lock().await.clone() {
            None => Self::ok_collection("rules", rules),
            Some(error) => Self::ok_json(serde_json::json!({
                "rules": rules,
                "load_error": error,
            })),
        }
    }

    #[tool(description = "Get a specific rule by its ID")]
    async fn get_rule(
        &self,
        Parameters(params): Parameters<RuleIdParam>,
    ) -> Result<CallToolResult, McpError> {
        self.ensure_disk_rules_load().await?;
        let network = self.network.lock().await;
        match network
            .get_rule_by_id(params.rule_id.as_str())
            .map_err(Self::err)?
        {
            Some(rule) => {
                let json =
                    serde_json::to_string_pretty(&rule).map_err(|e| Self::err(e.to_string()))?;
                Self::ok_text(json)
            }
            None => Self::ok_text(format!("Rule '{}' not found", params.rule_id)),
        }
    }

    #[tool(description = "Remove a rule from the RETE network by its ID")]
    async fn remove_rule(
        &self,
        Parameters(params): Parameters<RuleIdParam>,
    ) -> Result<CallToolResult, McpError> {
        self.ensure_autosave_safe().await?;
        if self
            .managed_rule_ids
            .lock()
            .await
            .contains(params.rule_id.as_str())
            && !self
                .persistent_rule_ids
                .lock()
                .await
                .contains(params.rule_id.as_str())
        {
            return Err(Self::err(
                "pack or external layer rule is managed by its source; remove or override it there",
            ));
        }
        let network = self.network.lock().await;
        network
            .remove_rule(params.rule_id.as_str())
            .map_err(Self::err)?;
        drop(network);
        self.phase_map.lock().await.remove(params.rule_id.as_str());
        self.persistent_rule_ids
            .lock()
            .await
            .remove(params.rule_id.as_str());
        self.autosave().await?;
        Self::log_event("remove_rule", |e| {
            e.with("rule_id", params.rule_id.as_str().to_string())
        });
        Self::ok_text(format!("Rule '{}' removed", params.rule_id))
    }

    // ── Extensible Predicate Providers ──

    #[tool(
        description = "Create a sandboxed Rhai fact provider under `.phronesis/predicates/`. Providers receive a normalized read-only `event` and call `emit_fact(predicate, args)` to add project-defined LHS predicates before RETE matching. The script is validated before writing. Existing providers are never replaced unless `replace=true`."
    )]
    async fn add_predicate_provider(
        &self,
        Parameters(params): Parameters<AddPredicateProviderParams>,
    ) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        let path =
            crate::predicate_provider::add(&root, &params.name, &params.script, params.replace)
                .map_err(Self::err)?;
        Self::log_event("add_predicate_provider", |entry| {
            entry
                .with("provider", params.name.clone())
                .with("path", path.display().to_string())
                .with("replace", params.replace)
        });
        Self::ok_text(format!(
            "Predicate provider '{}' written to {}",
            params.name,
            path.display()
        ))
    }

    #[tool(description = "List project Rhai predicate providers in deterministic load order")]
    async fn list_predicate_providers(
        &self,
        Parameters(_params): Parameters<ListPredicateProvidersParams>,
    ) -> Result<CallToolResult, McpError> {
        let providers =
            crate::predicate_provider::list(&security::project_root()).map_err(Self::err)?;
        Self::ok_text(
            serde_json::to_string_pretty(&serde_json::json!({"providers": providers}))
                .map_err(Self::err)?,
        )
    }

    #[tool(description = "Read one project Rhai predicate provider by name")]
    async fn get_predicate_provider(
        &self,
        Parameters(params): Parameters<PredicateProviderNameParam>,
    ) -> Result<CallToolResult, McpError> {
        let script = crate::predicate_provider::get(&security::project_root(), &params.name)
            .map_err(Self::err)?;
        Self::ok_text(
            serde_json::to_string_pretty(
                &serde_json::json!({"name": params.name, "script": script}),
            )
            .map_err(Self::err)?,
        )
    }

    #[tool(
        description = "Evaluate a Rhai predicate-provider script against a supplied normalized event without writing it. Returns the facts it would emit; use this before add_predicate_provider."
    )]
    async fn test_predicate_provider(
        &self,
        Parameters(params): Parameters<TestPredicateProviderParams>,
    ) -> Result<CallToolResult, McpError> {
        let event = crate::predicate_provider::ProviderEvent {
            phase: params.event.phase,
            tool_name: params.event.tool_name,
            // Derived, not supplied: the test surface must relativize exactly
            // as the real hook does, or a script that joins graph facts would
            // pass here and silently never fire in production.
            file_rel: phronesis_graph::mcp_support::repo_relative(
                &crate::security::project_root(),
                &params.event.file_path,
            )
            .unwrap_or_default(),
            file_path: params.event.file_path,
            files: params.event.files,
            old_content: params.event.old_content,
            new_content: params.event.new_content,
            command: params.event.command,
            output: params.event.output,
        };
        let facts =
            crate::predicate_provider::test_script(&params.script, &event).map_err(Self::err)?;
        Self::ok_text(
            serde_json::to_string_pretty(&serde_json::json!({"facts": facts}))
                .map_err(Self::err)?,
        )
    }

    #[tool(description = "Remove one project Rhai predicate provider by name")]
    async fn remove_predicate_provider(
        &self,
        Parameters(params): Parameters<PredicateProviderNameParam>,
    ) -> Result<CallToolResult, McpError> {
        crate::predicate_provider::remove(&security::project_root(), &params.name)
            .map_err(Self::err)?;
        Self::log_event("remove_predicate_provider", |entry| {
            entry.with("provider", params.name.clone())
        });
        Self::ok_text(format!("Predicate provider '{}' removed", params.name))
    }

    // ── Facts Management ──

    #[tool(description = "Assert a fact into working memory")]
    async fn assert_fact(
        &self,
        Parameters(params): Parameters<AssertFactParams>,
    ) -> Result<CallToolResult, McpError> {
        Self::validate_fact_params(&params).map_err(|e| Self::err(e.to_string()))?;
        if phronesis_governance::effect::is_observation_predicate(&params.predicate) {
            return Err(Self::err(format!(
                "predicate `{}` is host-owned: it records what a target durably did \
                 and is asserted only by observe_effect",
                params.predicate
            )));
        }

        let network = self.network.lock().await;
        let existing = network.get_all_wmes().await.map_err(Self::err)?.len();
        if existing >= MAX_FACTS {
            return Err(Self::err(format!(
                "fact limit reached: {} (max {})",
                existing, MAX_FACTS
            )));
        }

        let fact = Fact {
            id: params.id.clone(),
            predicate: params.predicate,
            args: params.args,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            source: Some(params.source.unwrap_or_else(|| "mcp".to_string())),
        };
        network.assert_fact(fact).await.map_err(Self::err)?;
        Self::ok_text(format!("Fact '{}' asserted", params.id))
    }

    #[tool(
        description = "Read what a target durably did for one operation and record it as the host-owned fact observed_effect(operation, binding, state). Runs the observer configured under that id in .phronesis/observers.json; the caller cannot supply the command. `binding` is your digest of the exact operation, so rules can join it against the approved operation. State is committed (with receipt), rejected, no_effect, or unavailable when the target could not be read. A new observation of the same operation replaces the earlier one. Returns {observer, operation, binding, state, receipt, reason}."
    )]
    async fn observe_effect(
        &self,
        Parameters(params): Parameters<ObserveEffectParams>,
    ) -> Result<CallToolResult, McpError> {
        use phronesis_governance::effect::{self, EffectObserver as _, OperationRef};

        for (value, field) in [
            (&params.observer, "observer"),
            (&params.operation, "operation"),
            (&params.binding, "binding"),
        ] {
            validate_string(value, field).map_err(|e| Self::err(e.to_string()))?;
            if value.is_empty() {
                return Err(Self::err(format!("{field} must not be empty")));
            }
        }
        let observer = crate::effect_observer::load(&security::project_root(), &params.observer)
            .map_err(Self::err)?;
        let operation = OperationRef {
            operation: params.operation,
            binding: params.binding,
        };
        let observation = {
            let (observer, operation) = (observer.clone(), operation.clone());
            tokio::task::spawn_blocking(move || observer.observe(&operation))
                .await
                .map_err(Self::err)?
        };
        let fact =
            effect::observation_fact(observer.name(), &operation, &observation, Self::now_secs());
        {
            let network = self.network.lock().await;
            let held = network.get_all_wmes().await.map_err(Self::err)?;
            if held.iter().any(|wme| wme.fact.id == fact.id) {
                network
                    .retract_fact(fact.id.as_str())
                    .await
                    .map_err(Self::err)?;
            } else if held.len() >= MAX_FACTS {
                return Err(Self::err(format!(
                    "fact limit reached: {} (max {})",
                    held.len(),
                    MAX_FACTS
                )));
            }
            network.assert_fact(fact).await.map_err(Self::err)?;
        }
        let state = observation.state();
        Self::log_event("observe_effect", |entry| {
            entry
                .with("observer", observer.name().to_string())
                .with("operation", operation.operation.clone())
                .with("state", state.to_string())
        });
        Self::ok_json(serde_json::json!({
            "observer": observer.name(),
            "operation": operation.operation,
            "binding": operation.binding,
            "state": state,
            "receipt": observation.receipt(),
            "reason": observation.reason(),
        }))
    }

    #[tool(description = "Retract a fact from working memory")]
    async fn retract_fact(
        &self,
        Parameters(params): Parameters<FactIdParam>,
    ) -> Result<CallToolResult, McpError> {
        let network = self.network.lock().await;
        let wme = network
            .retract_fact(params.fact_id.as_str())
            .await
            .map_err(Self::err)?;
        let json = serde_json::to_string_pretty(&wme.fact).map_err(|e| Self::err(e.to_string()))?;
        Self::ok_text(format!("Retracted: {}", json))
    }

    #[tool(
        description = "List or query facts in working memory. No params → all facts. `predicate` → facts with that predicate, optionally narrowed by `arg_filters` (positional arg = value constraints). `predicates` → facts whose predicate is in the set. Results are sorted by fact id and returned as {facts: [...]} structured JSON."
    )]
    async fn list_facts(
        &self,
        Parameters(params): Parameters<PredicateFilter>,
    ) -> Result<CallToolResult, McpError> {
        let network = self.network.lock().await;
        let facts = select_facts(&network, &params).map_err(Self::err)?;
        Self::ok_collection("facts", facts)
    }

    #[tool(description = "Get a specific fact by its ID")]
    async fn get_fact(
        &self,
        Parameters(params): Parameters<FactIdParam>,
    ) -> Result<CallToolResult, McpError> {
        let network = self.network.lock().await;
        match network
            .get_fact_by_id(params.fact_id.as_str())
            .map_err(Self::err)?
        {
            Some(fact) => {
                let json =
                    serde_json::to_string_pretty(&fact).map_err(|e| Self::err(e.to_string()))?;
                Self::ok_text(json)
            }
            None => Self::ok_text(format!("Fact '{}' not found", params.fact_id)),
        }
    }

    #[tool(description = "List rule-emitted durable context capsules")]
    async fn list_emitted_capsules(&self) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        let capsules = crate::capsule::read_snapshot(&root).map_err(Self::err)?;
        Self::ok_collection("capsules", capsules)
    }

    #[tool(description = "Acknowledge delivery of a next_interaction emitted capsule; idempotent")]
    async fn acknowledge_emitted_capsule(
        &self,
        Parameters(params): Parameters<EmittedCapsuleIdParam>,
    ) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        let removed = crate::capsule::transaction(&root, |storage| {
            let matches_token = storage.get_capsule(&params.id).is_some_and(|capsule| {
                capsule.lifecycle == crate::capsule::CapsuleLifecycle::NextInteraction
                    && params
                        .lease_token
                        .as_deref()
                        .is_none_or(|token| capsule.lease_token.as_deref() == Some(token))
            });
            Ok(matches_token
                .then(|| storage.retract(&params.id))
                .flatten()
                .is_some())
        })
        .map_err(Self::err)?;
        Self::log_event("acknowledge_emitted_capsule", |entry| {
            entry.with("id", params.id.clone()).with("removed", removed)
        });
        Self::ok_json(serde_json::json!({"success": true, "removed": removed, "id": params.id}))
    }

    #[tool(description = "Retract a rule-emitted durable context capsule; idempotent")]
    async fn retract_emitted_capsule(
        &self,
        Parameters(params): Parameters<EmittedCapsuleIdParam>,
    ) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        let removed =
            crate::capsule::transaction(&root, |storage| Ok(storage.retract(&params.id).is_some()))
                .map_err(Self::err)?;
        Self::log_event("retract_emitted_capsule", |entry| {
            entry.with("id", params.id.clone()).with("removed", removed)
        });
        Self::ok_json(serde_json::json!({"success": true, "removed": removed, "id": params.id}))
    }

    // ── Execution ──

    #[tool(
        description = "Execute all pending agenda items, returning fired actions and generated consequences"
    )]
    async fn fire_rules(&self) -> Result<CallToolResult, McpError> {
        self.ensure_disk_rules_load().await?;
        let new_consequences = {
            let network = self.network.lock().await;
            network.fire_all_consequences().map_err(Self::err)?
        };
        let actions = new_consequences
            .iter()
            .map(|consequence| Action {
                action_type: consequence.payload["action_type"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                params: consequence.payload["params"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|value| value.as_str().map(str::to_string))
                    .collect(),
                data: consequence
                    .payload
                    .get("data")
                    .filter(|value| !value.is_null())
                    .cloned(),
            })
            .collect::<Vec<_>>();
        let root = security::project_root();
        let session_id = crate::journey::current_sid(&root);
        let now = crate::capsule::unix_secs_now();
        let capsule_diagnostics =
            crate::capsule::capture_consequences(&root, &new_consequences, &session_id, now);

        // Extend the shared consequence store and FIFO-evict against the cap.
        {
            let mut consequences = self.consequences.lock().await;
            consequences.extend(new_consequences.clone());
            if consequences.len() > MAX_CONSEQUENCES {
                let excess = consequences.len() - MAX_CONSEQUENCES;
                consequences.drain(0..excess);
            }
        }

        let actions_fired = actions.len();
        let consequences_generated = new_consequences.len();
        let action_types: Vec<String> = {
            let mut seen = std::collections::HashSet::new();
            actions
                .iter()
                .filter_map(|a| {
                    if seen.insert(a.action_type.clone()) {
                        Some(a.action_type.clone())
                    } else {
                        None
                    }
                })
                .collect()
        };

        // A guard that cannot be evaluated fires its rule (fail closed). That
        // suits a rule that blocks; a caller reading a firing as permission
        // needs to see which firings were not judged.
        let mut guard_errors: Vec<serde_json::Value> = Vec::new();
        for consequence in &new_consequences {
            let (Some(error), phr::Provenance::RuleFiring { rule_id, .. }) = (
                consequence.payload.get("guard_error"),
                &consequence.provenance,
            ) else {
                continue;
            };
            let entry = serde_json::json!({"rule_id": rule_id, "error": error});
            if !guard_errors.contains(&entry) {
                guard_errors.push(entry);
            }
        }

        let result = serde_json::json!({
            "actions_fired": actions_fired,
            "actions": actions,
            "guard_errors": guard_errors,
            "consequences_generated": consequences_generated,
            "consequences": new_consequences,
            "capsule_diagnostics": capsule_diagnostics,
        });
        let json = serde_json::to_string_pretty(&result).map_err(|e| Self::err(e.to_string()))?;
        Self::log_event("fire_rules", |e| {
            e.with("actions_fired", actions_fired)
                .with("consequences_generated", consequences_generated)
                .with("action_types", action_types)
        });
        Self::ok_text(json)
    }

    #[tool(
        description = "Peek at the current agenda (pending rule activations). Returns {agenda: [...]} as structured JSON."
    )]
    async fn get_agenda(&self) -> Result<CallToolResult, McpError> {
        let network = self.network.lock().await;
        let items = network
            .agenda_snapshot()
            .map_err(|e| Self::err(e.to_string()))?;
        let summaries: Vec<_> = items
            .iter()
            .map(|item| {
                serde_json::json!({
                    "rule_id": item.rule.id,
                    "salience": item.salience,
                    "wme_count": item.wme_list.len(),
                    "bindings": item.bindings.bindings,
                })
            })
            .collect();
        Self::ok_collection("agenda", summaries)
    }

    #[tool(
        description = "Check for active Constraint-type consequences, optionally filtered by predicate"
    )]
    async fn check_constraints(
        &self,
        Parameters(params): Parameters<PredicateFilter>,
    ) -> Result<CallToolResult, McpError> {
        let consequences = self.consequences.lock().await;
        let constraints: Vec<_> = consequences
            .iter()
            .filter(|c| c.kind == ConsequenceKind::Constraint)
            .filter(|c| {
                params
                    .predicate
                    .as_ref()
                    .is_none_or(|p| c.predicate.contains(p.as_str()))
            })
            .collect();
        if constraints.is_empty() {
            Self::ok_text("No constraint violations".to_string())
        } else {
            let json =
                serde_json::to_string_pretty(&constraints).map_err(|e| Self::err(e.to_string()))?;
            Self::ok_text(format!(
                "{} constraint(s) active:\n{}",
                constraints.len(),
                json
            ))
        }
    }

    // ── Consequence Query ──

    #[tool(
        description = "Get accumulated consequences, optionally filtered by kind (event, snapshot, constraint, affordance). Returns {consequences: [...]} as structured JSON."
    )]
    async fn get_consequences(
        &self,
        Parameters(params): Parameters<KindFilter>,
    ) -> Result<CallToolResult, McpError> {
        let consequences = self.consequences.lock().await;
        let filtered: Vec<_> = consequences
            .iter()
            .filter(|c| {
                params.kind.as_ref().is_none_or(|k| {
                    let k_lower = k.to_lowercase();
                    match c.kind {
                        ConsequenceKind::Event => k_lower == "event",
                        ConsequenceKind::Snapshot => k_lower == "snapshot",
                        ConsequenceKind::Constraint => k_lower == "constraint",
                        ConsequenceKind::Affordance => k_lower == "affordance",
                    }
                })
            })
            .collect();
        Self::ok_collection("consequences", filtered)
    }

    // ── Rules Extraction ──

    #[tool(
        description = "Submit a markdown file from the project for rules extraction. Parses the file for enforceable patterns and constraints, converts them to phronesis Rules, and loads them into the RETE network. Path must resolve inside the project root."
    )]
    async fn extract_rules(
        &self,
        Parameters(params): Parameters<FilePathParam>,
    ) -> Result<CallToolResult, McpError> {
        let content = {
            validate_string(&params.file_path, "file_path")
                .map_err(|e| Self::err(e.to_string()))?;
            let root = security::project_root();
            let safe_path = resolve_safe_path(&params.file_path, &root)
                .map_err(|e| Self::err(format!("path rejected: {}", e)))?;
            require_extension(&safe_path, "md").map_err(|e| Self::err(e.to_string()))?;
            security::read_file_capped(&safe_path).map_err(|e| Self::err(e.to_string()))?
        };

        let rules = extract_rules_from_markdown(&content, &params.file_path);
        let count = rules.len();
        self.ensure_autosave_safe().await?;

        let network = self.network.lock().await;
        let loaded: HashSet<String> = network
            .get_all_rules()
            .map_err(Self::err)?
            .into_iter()
            .map(|rule| rule.id)
            .collect();
        let new = rules
            .iter()
            .filter(|rule| !loaded.contains(&rule.id))
            .count();
        if loaded.len() + new > MAX_RULES {
            return Err(Self::err(format!(
                "extracting would exceed rule limit: {} + {} > {}",
                loaded.len(),
                new,
                MAX_RULES
            )));
        }

        // Re-extracting a guide (the documented once-per-session workflow
        // meets autoload in the next session) replaces its rules by id rather
        // than duplicating them.
        for rule in &rules {
            if loaded.contains(&rule.id) {
                network.remove_rule(&rule.id).map_err(Self::err)?;
            }
            network.add_rule(rule.clone()).await.map_err(Self::err)?;
        }
        drop(network);
        self.persistent_rule_ids
            .lock()
            .await
            .extend(rules.iter().map(|rule| rule.id.clone()));
        // Extracted rules have no inherent phase; autosave defaults to "pre".
        self.autosave().await?;
        Self::log_event("extract_rules", |e| {
            e.with("source_file", params.file_path.clone())
                .with("rules_count", count)
        });

        let json = serde_json::to_string_pretty(&rules).map_err(|e| Self::err(e.to_string()))?;
        Self::ok_text(format!(
            "Extracted {} rule(s) from '{}':\n{}",
            count, params.file_path, json
        ))
    }

    #[tool(
        description = "Persist the current in-memory rules to .phronesis/rules.json. By default merges with the existing file (rules with matching IDs are updated; new rules append; disk-only rules are preserved). Use dry_run to preview without writing."
    )]
    async fn save_rules(
        &self,
        Parameters(params): Parameters<SaveRulesParams>,
    ) -> Result<CallToolResult, McpError> {
        let default_phase = Self::validate_default_phase(params.phase.as_deref().unwrap_or("pre"))?;
        self.ensure_disk_rules_load().await?;

        let path = {
            let root = security::project_root();
            rules_file::default_path(&root)
        };

        let existing = if params.merge {
            rules_file::read(&path).map_err(|e| Self::err(e.to_string()))?
        } else {
            rules_file::RulesFile { rules: vec![] }
        };

        let persistent_ids = self.persistent_rule_ids.lock().await.clone();
        let in_memory = {
            let network = self.network.lock().await;
            network
                .get_all_rules()
                .map_err(Self::err)?
                .into_iter()
                .filter(|rule| persistent_ids.contains(&rule.id))
                .collect::<Vec<_>>()
        };

        let phase_map = self.phase_map.lock().await.clone();

        let json = {
            let result = rules_file::merge(&existing, &in_memory, &phase_map, default_phase);
            let summary = serde_json::json!({
                "path": path.display().to_string(),
                "added": result.added,
                "updated": result.updated,
                "preserved": result.preserved,
                "total": result.merged.rules.len(),
                "dry_run": params.dry_run,
            });
            if !params.dry_run {
                rules_file::write_atomic(&path, &result.merged)
                    .map_err(|e| Self::err(e.to_string()))?;
            }
            serde_json::to_string_pretty(&summary).map_err(|e| Self::err(e.to_string()))?
        };

        Self::ok_text(json)
    }

    #[tool(
        description = "Hydrate the in-memory network from .phronesis/rules.json. Adds each rule (preserving its phase) and skips rules whose ID already exists. After a load error, a repaired file replaces the loaded rules wholesale (with autopersist on; without it the load stays additive, keeping rules added in memory)."
    )]
    async fn load_rules_file(
        &self,
        Parameters(_): Parameters<LoadRulesFileParams>,
    ) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        let loader_path = crate::rule_layers::config_path(&root);
        let project_path = rules_file::default_path(&root);
        let path = if loader_path.exists() {
            loader_path
        } else {
            project_path.clone()
        };
        let resolved = crate::rule_layers::resolve(&root).map_err(|e| Self::err(e.to_string()))?;
        // The file loads. If it failed earlier, clear the recorded error. With
        // autopersist on, every rule the server holds came from disk and may
        // be stale, so reload wholesale and report that reload; without it,
        // rules added in memory are the user's and the load stays additive.
        let recovered = self.disk_load_error.lock().await.take().is_some();
        if !recovered && !Self::autopersist_disabled() {
            self.refresh_disk_managed(&root, resolved.clone(), false)
                .await
                .map_err(Self::err)?;
        }
        if recovered && !Self::autopersist_disabled() {
            let loaded = resolved.rules.len();
            let overrides = resolved.overrides.len();
            self.reload_from(&root, resolved).await.map_err(Self::err)?;
            let summary = serde_json::json!({
                "path": path.display().to_string(),
                "loaded": loaded,
                "skipped_duplicate_ids": 0,
                "overrides": overrides,
            });
            let json =
                serde_json::to_string_pretty(&summary).map_err(|e| Self::err(e.to_string()))?;
            return Self::ok_text(json);
        }

        let (loaded, skipped) = {
            let network = self.network.lock().await;
            let existing_ids: std::collections::HashSet<String> = network
                .get_all_rules()
                .map_err(Self::err)?
                .into_iter()
                .map(|r| r.id)
                .collect();
            let mut phase_map = self.phase_map.lock().await;
            let (loaded, skipped) = crate::server_persistence::hydrate_rules(
                &network,
                &mut phase_map,
                &resolved.rules,
                &existing_ids,
            )
            .await
            .map_err(Self::err)?;
            for fact in crate::rule_layers::override_facts(&resolved.overrides) {
                network.assert_fact(fact).await.map_err(Self::err)?;
            }
            (loaded, skipped)
        };

        let project_ids = resolved
            .origins
            .iter()
            .filter_map(|(id, origin)| (origin.path == project_path).then_some(id.clone()));
        self.persistent_rule_ids.lock().await.extend(project_ids);
        let project_file = rules_file::read(&project_path).map_err(|e| Self::err(e.to_string()))?;
        let shadowed = project_file.rules.into_iter().filter(|rule| {
            resolved
                .origins
                .get(&rule.id)
                .is_some_and(|origin| origin.path != project_path)
        });
        self.shadowed_project_rules
            .lock()
            .await
            .extend(shadowed.map(|rule| (rule.id.clone(), rule)));

        let summary = serde_json::json!({
            "path": path.display().to_string(),
            "loaded": loaded,
            "skipped_duplicate_ids": skipped,
            "overrides": resolved.overrides.len(),
        });
        let json = serde_json::to_string_pretty(&summary).map_err(|e| Self::err(e.to_string()))?;
        Self::ok_text(json)
    }

    #[tool(
        description = "Declare which section of a patterns-guide document the agent is currently working in. Retracts any previous section-context fact and asserts `markdown_rule(file, section)`. Patterns-guide rules with matching conditions will fire on the next `fire_rules`."
    )]
    async fn set_section_context(
        &self,
        Parameters(params): Parameters<SetSectionContextParams>,
    ) -> Result<CallToolResult, McpError> {
        validate_string(&params.file, "file").map_err(|e| Self::err(e.to_string()))?;
        validate_string(&params.section, "section").map_err(|e| Self::err(e.to_string()))?;

        let network = self.network.lock().await;

        // Retract any existing context fact. The well-known ID lets us replace
        // it deterministically; if there's none, ignore the error.
        let _ = network.retract_fact("__section_context__").await;

        network
            .assert_fact(Fact {
                id: "__section_context__".to_string(),
                predicate: "markdown_rule".to_string(),
                args: vec![params.file.clone(), params.section.clone()],
                timestamp: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
                source: Some("context".to_string()),
            })
            .await
            .map_err(Self::err)?;

        Self::log_event("set_section_context", |e| {
            e.with("file", params.file.clone())
                .with("section", params.section.clone())
        });
        Self::ok_text(format!(
            "Section context set: {} / {}",
            params.file, params.section
        ))
    }

    #[tool(
        description = "Retract the current section context fact. Patterns-guide rules will stop firing until `set_section_context` is called again."
    )]
    async fn clear_section_context(
        &self,
        Parameters(_): Parameters<ClearSectionContextParams>,
    ) -> Result<CallToolResult, McpError> {
        let network = self.network.lock().await;
        let result = network.retract_fact("__section_context__").await;
        let cleared = result.is_ok();
        Self::log_event("clear_section_context", |e| e.with("cleared", cleared));
        match result {
            Ok(_) => Self::ok_text("Section context cleared".to_string()),
            Err(_) => Self::ok_text("No section context was set".to_string()),
        }
    }

    #[tool(
        description = "Read entries from the action log at .phronesis/log.jsonl. Default returns the most recent 100 entries across both hook and MCP events in {entries: [...]} structured JSON. Filter by `kind` (hook|mcp), `event` name, `since` timestamp, or `only_nonzero_exit: true` to find blocks/warnings."
    )]
    async fn get_action_log(
        &self,
        Parameters(params): Parameters<GetActionLogParams>,
    ) -> Result<CallToolResult, McpError> {
        let opts = action_log::ReadOpts {
            limit: Some(params.limit.unwrap_or(100)),
            since: params.since,
            kind: params.kind,
            event: params.event,
            only_nonzero_exit: params.only_nonzero_exit,
        };
        let path = action_log::default_path(&security::project_root());
        let entries =
            action_log::read_recent(&path, &opts).map_err(|e| Self::err(e.to_string()))?;
        Self::ok_collection("entries", entries)
    }

    #[tool(description = "Clear all accumulated consequences from memory")]
    async fn clear_consequences(&self) -> Result<CallToolResult, McpError> {
        let mut consequences = self.consequences.lock().await;
        let count = consequences.len();
        consequences.clear();
        Self::ok_text(format!("Cleared {} consequence(s)", count))
    }

    #[tool(
        description = "Aggregate rule-firing statistics from the action log (per-rule blocked/warned counts, last-fired timestamp, window label). Mirrors the `phr-mcp stats` CLI. Optional filters: `since` (e.g. \"7d\"), `rule` (single rule id), `format` (\"json\" default, or \"table\")."
    )]
    async fn get_stats(
        &self,
        Parameters(params): Parameters<GetStatsParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::stats::{StatsOpts, aggregate, parse_since, render_json, render_table};

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        // Mirror CLI behaviour: unrecognized window falls back to all-time.
        // We can't print to stderr from inside the MCP handler without polluting
        // the JSON-RPC stream, so the action_log record is the only signal.
        let since_secs = params.since.as_deref().and_then(parse_since);

        let entries = {
            let opts_log = action_log::ReadOpts {
                kind: Some("hook".to_string()),
                ..action_log::ReadOpts::default()
            };
            let path = action_log::default_path(&security::project_root());
            action_log::read_recent(&path, &opts_log).map_err(|e| Self::err(e.to_string()))?
        };

        let stats_opts = StatsOpts {
            since_secs,
            rule_filter: params.rule.clone(),
            now_secs: now,
        };
        let stats = aggregate(&entries, &stats_opts);

        Self::log_event("get_stats", |e| {
            e.with("since", params.since.clone().unwrap_or_default())
                .with("rule", params.rule.clone().unwrap_or_default())
                .with("per_rule_count", stats.per_rule.len() as u64)
        });

        let format = params.format.as_deref().unwrap_or("json");
        match format {
            "table" => Self::ok_text(render_table(&stats)),
            // Default + any other value: JSON.
            _ => Self::ok_text(render_json(&stats)),
        }
    }

    #[tool(
        description = "Audit the project tree for violations of phronesis rules. Unlike the pre-check hook (which only sees diffs), this runs each opted-in rule's predicates against every matching file's current contents and reports per-rule violation counts plus the specific files and lines. Use this to find grandfathered tech debt, prioritize cleanup, or measure debt shrinkage over time. Optional filters: `rule` (single rule id), `path` (subdirectory), `format` (\"json\" default, or \"table\"). Each call writes a snapshot to the action log so `get_debt_trend` can show shrinkage over time."
    )]
    async fn audit_codebase(
        &self,
        Parameters(params): Parameters<AuditCodebaseParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::audit::{AuditOpts, render_json, render_table, run};
        use crate::rules_file::RulesFile;

        let project_root = crate::security::project_root();
        let rules = {
            match crate::rule_layers::resolve(&project_root) {
                Ok(resolved) => RulesFile {
                    rules: resolved.rules,
                },
                Err(e) => {
                    return Self::ok_text(format!("phronesis: cannot read rules file: {}", e));
                }
            }
        };
        if rules.rules.is_empty() {
            return Self::ok_text("no rules configured; run `phr-mcp init` first".to_string());
        }

        let scan_root = crate::audit::resolve_scan_root(params.path.as_deref(), &project_root);

        let (report, diagnostics) = {
            let opts = AuditOpts {
                project_root: project_root.clone(),
                scan_root,
                rule_filter: params.rule.clone(),
            };
            let mut report = run(&rules, &opts);
            if !report.incomplete.is_empty() {
                return Err(Self::err(format!(
                    "audit incomplete: {}",
                    report.incomplete.join("; ")
                )));
            }
            // Structural rules join relations across the whole repository, so
            // the file-scan loop skips them. Mirror the CLI and fold in the
            // graph findings — otherwise this tool reports zero structural
            // debt however much the graph holds, and the snapshot below
            // teaches `get_debt_trend` the same falsehood permanently.
            {
                let engine_rules: Vec<phr::Rule> = rules
                    .rules
                    .iter()
                    .filter(|r| r.audit == Some(true))
                    .map(|r| crate::rules_file::rule_from_disk(r).0)
                    .collect();
                let hits =
                    crate::graph::audit::audit_graph_rules(&project_root, &engine_rules).await;
                let scope = crate::audit::graph_scope_prefix(&project_root, &opts.scan_root);
                crate::audit::merge_graph_hits(
                    &mut report,
                    &hits,
                    params.rule.as_deref(),
                    scope.as_deref(),
                );
            }
            let report = report;
            let empty_diag = crate::audit::empty_result_diagnostic(
                &report,
                &rules,
                params.rule.as_deref(),
                &opts.scan_root,
            );
            let mut diagnostics = crate::audit::script_diagnostics(&rules, params.rule.as_deref());
            if let Some(message) = empty_diag {
                diagnostics.insert(0, message);
            }
            (report, diagnostics)
        };

        // Write the audit snapshot to the log so get_debt_trend can read it.
        Self::log_event("audit_codebase", |e| {
            crate::audit::audit_snapshot_entry(e, &report)
        });

        let body = match params.format.as_deref() {
            Some("table") => {
                let expand = params.rule.is_some();
                render_table(&report, expand)
            }
            _ => render_json(&report),
        };
        let response = Self::audit_response(body, &diagnostics);
        Self::ok_text(response)
    }

    #[tool(
        description = "Show debt-over-time by diffing audit snapshots from the action log. Each `audit_codebase` call writes a snapshot; this tool reads them back and reports per-rule hit counts across snapshots plus net change (negative = improvement). Use after running audit_codebase a few times to see whether cleanup is making progress. Optional filters: `last` (default 5), `since` (e.g. \"7d\"), `rule`, `format` (\"json\" default, or \"table\")."
    )]
    async fn get_debt_trend(
        &self,
        Parameters(params): Parameters<GetDebtTrendParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::action_log::{self, ReadOpts};
        use crate::audit::{TrendOpts, compute_trend, render_trend_json, render_trend_table};
        use crate::stats::parse_since;

        let path = action_log::default_path(&crate::security::project_root());
        let opts_log = ReadOpts {
            event: Some("audit_codebase".to_string()),
            ..ReadOpts::default()
        };
        let entries = action_log::read_recent(&path, &opts_log).unwrap_or_default();

        let since_secs = params.since.as_deref().and_then(parse_since);
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let opts = TrendOpts {
            last: params.last.map(|n| n as usize).or(Some(5)),
            since_secs,
            rule_filter: params.rule.clone(),
            now_secs,
        };
        let trend = compute_trend(&entries, &opts);

        Self::log_event("get_debt_trend", |e| {
            e.with("snapshots_considered", trend.snapshots_considered as u64)
                .with("rules_count", trend.rules.len() as u64)
        });

        match params.format.as_deref() {
            Some("table") => Self::ok_text(render_trend_table(&trend)),
            _ => Self::ok_text(render_trend_json(&trend)),
        }
    }

    #[tool(
        description = "Detect drift between written guidance and enforced rules across every corpus: root and package-level CLAUDE.md/AGENTS.md imperatives, Claude Code auto-memory entries, ADR decisions under docs/decisions/ (legacy .phronesis/wiki/decisions/ still read), and rules naming code the graph no longer defines. Read-only, heuristic, no LLM call — output is a triage list, not ground truth. `source` selects one of \"claude_md\", \"memory\", \"wiki\", \"code\", or \"all\" (default). With \"all\" the response is a bounded summary: use a single source plus a higher `limit` for detail. A corpus that does not exist is reported as unavailable rather than failing the call. Optional: `limit` (default 5, max 50), `format` (\"json\" default or \"table\"), `suggest` (default false — set true to get a draft rule per item, which is large), `memory_dir`, `wiki_dir`."
    )]
    async fn get_drift(
        &self,
        Parameters(params): Parameters<GetDriftParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::drift::{self, Source, SourceInputs};

        let root = security::project_root();

        let sources: Vec<Source> = match params.source.as_deref().unwrap_or("all") {
            "all" => Source::ALL.to_vec(),
            "claude_md" => vec![Source::ClaudeMd],
            "memory" => vec![Source::Memory],
            "wiki" => vec![Source::Wiki],
            "code" => vec![Source::Code],
            other => {
                return Err(Self::err(format!(
                    "unknown source {other:?} — expected one of: claude_md, memory, wiki, code, all"
                )));
            }
        };

        let memory_dir = params.memory_dir.as_deref().map(std::path::PathBuf::from);
        let wiki_dir = params.wiki_dir.as_deref().map(std::path::PathBuf::from);
        let inputs = SourceInputs {
            project_root: &root,
            claude_md: None,
            memory_dir: memory_dir.as_deref(),
            wiki_dir: wiki_dir.as_deref(),
            suggest: params.suggest.unwrap_or(false),
        };

        let limit = params.limit.unwrap_or(drift::DEFAULT_LIMIT);
        let agg = drift::run_all(&sources, &inputs, limit);

        Self::log_event("get_drift", |e| {
            e.with("sources_present", agg.totals.sources_present as u64)
                .with("sources_missing", agg.totals.sources_missing as u64)
                .with("sources_errored", agg.totals.sources_errored as u64)
                .with("uncovered_total", agg.totals.uncovered_total as u64)
        });

        let body = if params.format.as_deref() == Some("table") {
            drift::render_table(&agg)
        } else {
            drift::render_json(&agg)
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(body)]))
    }

    #[tool(
        description = "Query the structural code graph at `.phronesis/graph.jsonl` — a map of code, configuration, and governance relationships built by the PostToolUse sensor. Relations include `defines_fn`, `tested_by`, `imports`, `test_imports` (a `use` under `#[cfg(test)]`; excluded from `in_cycle`), `in_cycle`, `generates`, `deserializes`, `data_flows_to`, `decision_enforces` [decision, rule], `rule_governed_by` [rule, decision], `decision_missing_rule`, `proposed_decision_enforces`, `superseded_decision_enforces`, and `rule_without_decision`. Use `\"*\"` for an unconstrained position; embedded `*` and `?` are globs. A bare name (no `*` or `?`) also matches a suffix of a fully qualified ID that starts right after a `:` — a `::` separator or a prefix such as `rust:` — so `fire_all_consequences`, `ReteNetwork::fire_all_consequences`, and `phronesis::wme` all resolve. Worked examples: tests covering a function -> `tested_by my_fn *`; Config flowing into consumers -> `data_flows_to yaml:* *`; accepted ADRs governing a rule -> `rule_governed_by no-unwrap *`. Omit `relation` or pass `\"overview\"` to inspect vocabulary and edge distribution. When queries return 0 results, structured diagnostics provide triage and format suggestions. Call `rebuild_code_graph` if the graph has never been built or its status is stale or outdated."
    )]
    async fn query_code_graph(
        &self,
        Parameters(params): Parameters<QueryCodeGraphParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::graph::{query as q, store};

        let root = security::project_root();
        let edges = store::load(&store::graph_path(&root)).unwrap_or_default();
        if edges.is_empty() {
            return Self::ok_text(
                serde_json::json!({
                    "error": "no code graph found",
                    "fix": "run `phr-mcp graph rebuild` in the project root",
                })
                .to_string(),
            );
        }

        // No relation or "overview" is a discovery request, unless a real relation named "overview" exists.
        let is_overview = match params.relation.as_deref() {
            None => true,
            Some(r) if r.eq_ignore_ascii_case("overview") => {
                !edges.iter().any(|e| e.p.eq_ignore_ascii_case("overview"))
            }
            _ => false,
        };
        if is_overview {
            let summary = q::relation_summary(&edges);
            return Self::ok_text(
                serde_json::json!({
                    "total_edges": edges.len(),
                    "distinct_relations": summary.len(),
                    "relations": summary
                        .iter()
                        .map(|(r, n)| serde_json::json!({"relation": r, "edges": n}))
                        .collect::<Vec<_>>(),
                })
                .to_string(),
            );
        }
        let Some(relation) = params.relation.as_deref() else {
            return Self::ok_text(
                serde_json::json!({
                    "error": "missing relation parameter",
                })
                .to_string(),
            );
        };

        let mut tokens = vec![relation.to_string()];
        tokens.extend(params.args.clone().unwrap_or_default());
        let pattern = q::Pattern::parse(&tokens);
        let limit = params.limit.unwrap_or(50);
        let total = q::count(&edges, &pattern);
        let rows = q::query(&edges, &pattern, limit);

        Self::log_event("query_code_graph", |e| {
            e.with("relation", relation.to_string())
                .with("matches", total as u64)
        });

        let mut response = serde_json::json!({
            "total": total,
            "returned": rows.len(),
            "truncated": rows.len() < total,
            "results": rows
                .iter()
                .map(|e| serde_json::json!({"relation": e.p, "args": e.a, "derived": e.d}))
                .collect::<Vec<_>>(),
        });
        if total == 0
            && let Some(diag) = q::query_diagnostics(&edges, &pattern)
        {
            response["diagnostics"] = serde_json::to_value(diag).unwrap_or(serde_json::Value::Null);
        }

        Self::ok_text(response.to_string())
    }

    #[tool(
        description = "Explain the indexed Rust ownership evidence for a function, grouped by function and site. Returns, per function: every observed site (clone / filter / await / mutation / synchronous lock) with its source location and the literal operation observed; the derived structural relationships (`filter_before_clone`, `clone_before_await`, `read_before_mutation`, `lock_scope_ends_before_await`) each naming the sites that support it; the evidence level and provider behind every site; type-inference and MIR availability including `unavailable`, `partial`, `failed`, and `stale`; and the explicit limit of each claim. `function` is a canonical Rust function ID, a glob (`*` / `?`), or a bare name such as `Scheduler::acquire`, matching `query_code_graph` semantics. This is evidence, not a verdict: an empty result means no indexed ownership evidence matched, never that the code has no ownership concern. Opt-in per project via `[ownership.rust]` in `.phronesis/graph.toml`; the project root is server-controlled and this tool takes no filesystem path."
    )]
    async fn query_ownership_evidence(
        &self,
        Parameters(params): Parameters<OwnershipEvidenceParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::graph::ownership::query as ownership;

        let root = security::project_root();
        let limit = params.limit.unwrap_or(ownership::DEFAULT_FUNCTION_LIMIT);
        let payload = Self::ownership_evidence_payload(&root, &params.function, limit)?;

        Self::log_event("query_ownership_evidence", |e| {
            e.with("function", params.function.clone()).with(
                "matched_functions",
                payload["matched_functions"].as_u64().unwrap_or(0),
            )
        });
        // `ok_json` rejects a non-object, so the functions list stays under a
        // key rather than being returned as a bare array.
        Self::ok_json(payload)
    }

    #[tool(
        description = "Select the tests relevant to the working tree's uncommitted changes — the same selection as `phr-mcp coverage select --json`. Returns the changed function and branch regions and, per test, its evidence kind: `coverage_observation` (imported per-test coverage hit a changed region), `coverage_observation_stale` (a hit imported at another revision), or `static_reach` (a code-graph edge reaches a changed function, transitively — broad for central functions). `static_note` explains when graph-based selection was omitted (e.g. the graph is stale: call `rebuild_code_graph`), `coverage_note` when imported coverage cannot be trusted, and `no_coverage_semantics` lists edited files that are evaluated rather than executed. `limit` caps `tests` (default 100, 0 = all); `total_tests` is always the full count. The project root is server-controlled; this tool takes no filesystem path."
    )]
    async fn select_tests(
        &self,
        Parameters(params): Parameters<SelectTestsParams>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(change) = &params.change {
            validate_string(change, "change").map_err(|e| Self::err(e.to_string()))?;
        }
        let root = security::project_root();
        let limit = params.limit.unwrap_or(DEFAULT_SELECT_TESTS_LIMIT);
        let selection = crate::coverage::select::select(&root, params.change.as_deref())
            .map_err(|e| Self::err(e.to_string()))?;
        let total = selection.tests.len();
        let mut payload = crate::coverage::select::to_json(&selection);
        if limit != 0
            && let Some(tests) = payload["tests"].as_array_mut()
        {
            tests.truncate(limit);
        }
        payload["total_tests"] = total.into();
        payload["returned"] = payload["tests"].as_array().map_or(0, Vec::len).into();

        Self::log_event("select_tests", |e| {
            e.with("change", selection.change.clone())
                .with("total_tests", total)
        });
        Self::ok_json(payload)
    }

    #[tool(
        description = "Report whether the current project's derived code graph is missing, fresh, stale, or built with an outdated format. Returns generation, indexed-file and edge counts, drifted files, and rule-binding state as structured JSON."
    )]
    async fn get_code_graph_status(&self) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        Self::ok_json(Self::code_graph_status(&root)?)
    }

    #[tool(
        description = "List built-in and project-installed starter language packs for the current project: id, version, origin (built_in/installed), location, extensions, grammar, declared capabilities, per-capability activation status, and validation status/diagnostics. A damaged or removed pack stays visible with diagnostics rather than being silently dropped. Refreshed on every call; never executes a pack's query, script, or fixture, installs anything, or rebuilds the graph."
    )]
    async fn list_language_packs(&self) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        Self::ok_json(Self::language_pack_inventory_payload(&root)?)
    }

    #[tool(
        description = "Rebuild the current project's derived code graph from tracked source (Rust, Python, TypeScript/JavaScript, Swift, Java, Lua), reconcile rule bindings, and return the resulting fresh status as structured JSON. The project root is server-controlled; this tool does not accept a filesystem path."
    )]
    async fn rebuild_code_graph(&self) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        let generation_before =
            crate::graph::sync::load_index(&crate::graph::sync::index_path(&root))
                .map_err(|e| Self::err(e.to_string()))?
                .generation;
        let outcome = crate::graph::sync::rebuild(&root).map_err(|e| Self::err(e.to_string()))?;
        let mut status = Self::code_graph_status(&root)?;
        let generation_after = status["generation"].as_u64().unwrap_or(0);
        let object = status
            .as_object_mut()
            .ok_or_else(|| Self::err("code graph status was not an object"))?;
        object.insert(
            "generation_before".to_string(),
            serde_json::json!(generation_before),
        );
        object.insert(
            "generation_after".to_string(),
            serde_json::json!(generation_after),
        );
        object.insert(
            "skipped_items".to_string(),
            serde_json::json!(outcome.skipped),
        );
        object.insert(
            "migrated_rules".to_string(),
            serde_json::json!(outcome.migrated_rules),
        );
        // Spec §8.2: analysis the compiler-aware provider did not perform must
        // be recorded, not left for the caller to assume complete. Empty for
        // every project that has not opted into `provider = "rust-analyzer"`.
        object.insert(
            "diagnostics".to_string(),
            serde_json::json!(outcome.diagnostics),
        );

        Self::log_event("rebuild_code_graph", |entry| {
            entry
                .with("generation_before", generation_before)
                .with("generation_after", generation_after)
                .with("base_edges", outcome.base as u64)
                .with("derived_edges", outcome.derived as u64)
                .with("skipped_items", outcome.skipped as u64)
                .with("migrated_rules", outcome.migrated_rules as u64)
        });
        Self::ok_json(status)
    }

    #[tool(
        description = "Report the confidence band (high/medium/low) and the grounded signals (compile / tests / known-bug) for the open work unit, or `subject` if given. Confidence scoring gates `git commit` on whether the suggested code compiles, its tests pass, and any known-bug test went green. Read-only; reflects `.phronesis/outcomes/`. Returns JSON `{subject, band, signals}`, or `{subject: null}` when no work unit is open. Opt-in per project via `.phronesis/confidence.json`."
    )]
    async fn get_confidence(
        &self,
        Parameters(params): Parameters<GetConfidenceParams>,
    ) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        match crate::outcomes::report(&root, params.subject.as_deref()) {
            Some(r) => {
                Self::log_event("get_confidence", |e| {
                    e.with("subject", r.subject.clone())
                        .with("band", r.band.as_str())
                });
                let out = serde_json::json!({
                    "subject": r.subject,
                    "band": r.band.as_str(),
                    "signals": r.signals,
                });
                Self::ok_text(
                    serde_json::to_string_pretty(&out).map_err(|e| Self::err(e.to_string()))?,
                )
            }
            None => Self::ok_text(
                serde_json::json!({ "subject": null, "message": "no open work unit" }).to_string(),
            ),
        }
    }

    #[tool(
        description = "Return the journey_* facts that would be asserted right now against `.phronesis/journey/events.jsonl` and the loaded rules — the agent's trajectory at a glance. Optionally pass `explain_rule` to filter to a single rule's referenced facts. Mirrors the `phr-mcp journey` CLI; reads the journey journal + journey.json + rules.json. JSON array of `{predicate, selector, window, extra, rules}` rows. Pass `include_lifecycle: true` to get `{\"facts\": [...], \"lifecycle\": [...]}` instead, adding the recent lifecycle records (sub-agent start/stop, prompts with `fresh`/`mid_turn`/`correction` mode, interrupts, turn stops, commits); prompt text is never included."
    )]
    async fn get_journey(
        &self,
        Parameters(params): Parameters<GetJourneyParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::journey_cli;
        let root = security::project_root();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let sid = crate::journey::current_sid(&root);
        let rows = journey_cli::compute(&root, params.explain_rule.as_deref(), now, &sid)
            .await
            .map_err(|e| Self::err(e.to_string()))?;
        let lifecycle = if params.include_lifecycle {
            journey_cli::lifecycle_rows(&root, 50).unwrap_or_default()
        } else {
            Vec::new()
        };
        Self::log_event("get_journey", |e| {
            e.with("rows", rows.len() as u64)
                .with("lifecycle_rows", lifecycle.len() as u64)
                .with(
                    "explain_rule",
                    params.explain_rule.clone().unwrap_or_default(),
                )
        });
        if params.include_lifecycle {
            return Self::ok_text(Self::journey_payload(&rows, &lifecycle));
        }
        // Default: the bare fact array this tool has always returned.
        let json = journey_cli::render_json(&rows).map_err(|e| Self::err(e.to_string()))?;
        Self::ok_text(json)
    }

    /// The `submit_suggestion` body, minus MCP plumbing: open the work item
    /// through the one shared code path and return the response object.
    ///
    /// Takes `root` explicitly rather than calling `security::project_root`
    /// so it is testable without an environment variable.
    pub fn submit_suggestion_report(
        root: &std::path::Path,
        params: &SubmitSuggestionParams,
    ) -> anyhow::Result<serde_json::Value> {
        // `start` sets the subject itself, ending any open unit first, and
        // records exactly one `unit_start` (spec §"Where the name comes
        // from": "so there is one code path").
        // One sealed write: the unit start touches the journal, the log and
        // the lifecycle state files together (`crate::seal::with`).
        let started = crate::seal::with(root, || {
            crate::lifecycle::unit_cli::start(
                root,
                crate::lifecycle::unit_cli::StartRequest {
                    id: Some(params.subject.clone()),
                    spec: params.spec.clone(),
                    bug_id: params.bug_id.clone(),
                },
            )
        })?;
        let report = crate::outcomes::report(root, Some(&started.unit_id));
        let band = report.as_ref().map(|r| r.band.as_str()).unwrap_or("low");
        let signals = report.map(|r| r.signals).unwrap_or_default();
        Ok(serde_json::json!({
            // `subject` is the id that was actually opened, which differs from
            // the caller's when `bug_id` renamed it.
            "subject": started.unit_id,
            "unit_id": started.unit_id,
            "summary": params.summary,
            "spec": started.spec,
            "band": band,
            "signals": signals,
        }))
    }

    #[tool(
        description = "Declare a confidence work unit ('subject') — e.g. a cross-language translation or a discrete suggestion — and return its current confidence report. Sets the open subject so subsequent build/test runs accrue grounded signals to it, and records a `unit_start` lifecycle event naming the work item. Optionally pass `spec` (a repo-relative path to the spec this work is built to; it must exist) or `bug_id` (an id from `.phronesis/bugs.json`, which names the unit `bug-<id>` and carries the bug's test name; an unknown id is an error). Returns JSON `{subject, unit_id, summary, spec, band, signals}`; `subject` is the id actually opened, which `bug_id` may rename. Confidence is opt-in per project via `.phronesis/confidence.json`."
    )]
    async fn submit_suggestion(
        &self,
        Parameters(params): Parameters<SubmitSuggestionParams>,
    ) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        let out =
            Self::submit_suggestion_report(&root, &params).map_err(|e| Self::err(e.to_string()))?;
        let subject = out["subject"].as_str().unwrap_or_default().to_string();
        let band = out["band"].as_str().unwrap_or("low").to_string();
        Self::log_event("submit_suggestion", |e| {
            e.with("subject", subject).with("band", band)
        });
        Self::ok_text(serde_json::to_string_pretty(&out).map_err(|e| Self::err(e.to_string()))?)
    }
    #[tool(
        description = "Transition a property's status (SPEC-property-ontology.md §4): the promotion act. `because` is required — every transition must name its reason. The transition is journaled as kind:mcp in log.jsonl with the property, old status, new status, and the reason. Statuses: observed | candidate | corroborated | accepted | verified | rejected | superseded. This is the ONLY way to change a property's status — rules report eligibility, never promote."
    )]
    async fn set_property_status(
        &self,
        Parameters(params): Parameters<crate::server_params::SetPropertyStatusParams>,
    ) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        let out = crate::properties::status::set_property_status_handler(
            &root,
            &params.property_id,
            &params.new_status,
            &params.because,
        )
        .map_err(|e| Self::err(e.to_string()))?;
        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&out).unwrap_or_default(),
        )]))
    }
}

/// The `instructions` string a connected MCP client receives in
/// `ServerInfo`: a compact version of `docs/guides/FOR_AGENTS.md`. Every backticked
/// snake_case name here must be a registered tool — see
/// `server_instructions_tests`.
/// Default cap on `select_tests` results: static reach is transitive, so a
/// central function can select most of a suite.
const DEFAULT_SELECT_TESTS_LIMIT: usize = 100;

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

/// Per-line classification produced by [`classify_md_line`].
enum MdLineKind {
    /// A `## <section>` heading — caller should update the current-section state.
    Section(String),
    /// A `### <title>` heading inside an anti-patterns section with a long enough title.
    /// The text has already been formatted as `"Avoid: <title>"`.
    AntiPattern(String),
    /// A recognized callout (`**Problem**:`, `**Pattern**:`, etc.) with text ≥ 10 chars.
    Callout(String),
    /// A directive bullet (`Avoid`, `Never`, `Prefer`, `❌`, etc.) with text ≥ 10 chars.
    Directive(String),
}

/// Classify a single trimmed markdown line (outside a code fence) into an
/// [`MdLineKind`], or return `None` for lines that produce no rule.
///
/// The `in_anti_patterns` flag indicates whether the enclosing `##` section
/// is an anti-patterns section; it governs `### ` sub-heading handling.
/// Fence and current-section state are the caller's responsibility.
fn classify_md_line(trimmed: &str, in_anti_patterns: bool) -> Option<MdLineKind> {
    if let Some(section) = trimmed.strip_prefix("## ") {
        return Some(MdLineKind::Section(section.trim().to_string()));
    }

    if let Some(sub) = trimmed.strip_prefix("### ") {
        if in_anti_patterns {
            let title = strip_numbered_prefix(sub.trim());
            if title.len() >= 5 {
                return Some(MdLineKind::AntiPattern(format!("Avoid: {}", title)));
            }
        }
        return None;
    }

    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }

    if let Some((_kind, text)) = parse_callout(trimmed) {
        return if text.len() >= 10 {
            Some(MdLineKind::Callout(text.to_string()))
        } else {
            None
        };
    }

    if let Some(constraint_text) = strip_directive_prefix(trimmed)
        && constraint_text.len() >= 10
    {
        return Some(MdLineKind::Directive(constraint_text.to_string()));
    }

    None
}

/// Extract enforceable rules from a markdown document.
///
/// Recognizes:
/// - Directive bullets: `- Avoid X`, `- Never Y`, `- Prefer Z`, `- ❌ ...`, etc.
/// - Callout lines: `**Problem**: ...`, `**Pattern**: ...`, `**Anti-Pattern**: ...`
/// - Subsection titles inside a `## Anti-Patterns` section (e.g., `### 3. Overusing unwrap()`)
///
/// Skips content inside fenced code blocks to avoid false positives from code comments.
/// Tracks the enclosing `##` section so each rule is tagged with its category.
pub fn extract_rules_from_markdown(content: &str, source_file: &str) -> Vec<Rule> {
    let source_slug = slugify(
        source_file
            .rsplit('/')
            .next()
            .unwrap_or(source_file)
            .trim_end_matches(".md"),
    );

    let rules: Vec<Rule> = {
        let mut rules = Vec::new();
        let mut in_code_fence = false;
        let mut current_section: Option<String> = None;

        for line in content.lines() {
            let trimmed = line.trim();

            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                in_code_fence = !in_code_fence;
                continue;
            }
            if in_code_fence {
                continue;
            }

            if let Some(kind) = classify_md_line(
                trimmed,
                section_is_anti_patterns(current_section.as_deref()),
            ) {
                match kind {
                    MdLineKind::Section(s) => current_section = Some(s),
                    MdLineKind::AntiPattern(text) => {
                        rules.push(make_rule(ExtractedRuleInput {
                            source_slug: &source_slug,
                            idx: rules.len() + 1,
                            source_file,
                            section: current_section.as_deref(),
                            text: &text,
                        }));
                    }
                    MdLineKind::Callout(text) => {
                        rules.push(make_rule(ExtractedRuleInput {
                            source_slug: &source_slug,
                            idx: rules.len() + 1,
                            source_file,
                            section: current_section.as_deref(),
                            text: &text,
                        }));
                    }
                    MdLineKind::Directive(text) => {
                        rules.push(make_rule(ExtractedRuleInput {
                            source_slug: &source_slug,
                            idx: rules.len() + 1,
                            source_file,
                            section: current_section.as_deref(),
                            text: &text,
                        }));
                    }
                }
            }
        }

        rules
    };

    rules
}

struct ExtractedRuleInput<'a> {
    source_slug: &'a str,
    idx: usize,
    source_file: &'a str,
    section: Option<&'a str>,
    text: &'a str,
}

fn make_rule(input: ExtractedRuleInput<'_>) -> Rule {
    let id = match input.section {
        Some(s) => format!("{}-{}-{}", input.source_slug, slugify(s), input.idx),
        None => format!("{}-{}", input.source_slug, input.idx),
    };
    let mut condition_args = vec![input.source_file.to_string()];
    if let Some(s) = input.section {
        condition_args.push(s.to_string());
    }
    // SPEC-extract-rules-defaults (scoped slice for 0.14.0):
    // - Default action is `warn` (constraint_warning), not `block`. Block was
    //   too sharp for advisory pattern reminders — every pre-check fired every
    //   rule in a section context simultaneously, blocking the model.
    // - The bracketed `[<kind>]` prefix is stripped from the user-facing
    //   message; it was an extraction-time discriminator that leaked into
    //   the sentence the model reads at hook time.
    Rule {
        id,
        priority: 5,
        conditions: vec![Condition {
            predicate: "markdown_rule".to_string(),
            args: condition_args,
            script: None,
        }],
        actions: vec![Action {
            action_type: "constraint_warning".to_string(),
            params: vec![input.text.to_string()],
            data: None,
        }],
    }
}

fn slugify(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'A'..='Z' => c.to_ascii_lowercase(),
            'a'..='z' | '0'..='9' => c,
            _ => '-',
        })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn section_is_anti_patterns(section: Option<&str>) -> bool {
    section
        .map(|s| {
            let lower = s.to_ascii_lowercase();
            lower.contains("anti-pattern") || lower.contains("antipattern")
        })
        .unwrap_or(false)
}

fn strip_numbered_prefix(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i > 0 && i < bytes.len() && (bytes[i] == b'.' || bytes[i] == b')') {
        i += 1;
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        &s[i..]
    } else {
        s
    }
}

/// Recognize callout-style lines used in coding standards docs.
/// Returns (kind, text) where kind tags the rule for downstream consumers.
pub fn parse_callout(line: &str) -> Option<(&'static str, &str)> {
    let stripped = line.trim_start_matches(['-', ' ']).trim_start();
    let callouts: &[(&str, &str)] = &[
        ("**Problem**:", "problem"),
        ("**Anti-Pattern**:", "anti_pattern"),
        ("**Anti-pattern**:", "anti_pattern"),
        ("**Pattern**:", "pattern"),
        ("**Recommendation**:", "pattern"),
        ("**Use Case**:", "context"),
    ];
    for (prefix, kind) in callouts {
        if let Some(rest) = stripped.strip_prefix(prefix) {
            let text = rest.trim_start_matches([' ', '*']).trim();
            if !text.is_empty() {
                return Some((kind, text));
            }
        }
    }
    None
}

/// Strip a leading directive marker (Avoid, Don't, Never, Prefer, Always, Use, ❌) from a line.
///
/// Requires a non-alphanumeric character to follow the directive word so that
/// `Use` does not match `Useful` and `Never` does not match `Nevertheless`.
pub fn strip_directive_prefix(line: &str) -> Option<&str> {
    let prefixes = [
        "- \u{274c}",
        "\u{274c}",
        "- **Avoid",
        "- Avoid",
        "Avoid",
        "- **Don't",
        "- Don't",
        "Don't",
        "- **Never",
        "- Never",
        "Never",
        "- **Prefer",
        "- Prefer",
        "Prefer",
        "- **Always",
        "- Always",
        "Always",
        "- **Use",
        "- Use",
    ];

    for prefix in &prefixes {
        if let Some(rest) = line.strip_prefix(prefix) {
            // Require a word boundary after alphabetic directive words to avoid
            // matching e.g. "Useful" via the "Use" prefix.
            let last_alpha = prefix.chars().last().is_some_and(|c| c.is_alphanumeric());
            if last_alpha {
                let next_alpha = rest.chars().next().is_some_and(|c| c.is_alphanumeric());
                if next_alpha {
                    continue;
                }
            }
            let rest = rest
                .trim_start_matches([' ', '-', ':', '\u{2014}', '*'])
                .trim();
            if !rest.is_empty() {
                return Some(rest);
            }
        }
    }

    None
}

/// Dispatch a `list_facts` query to the engine's 0.11 fact-query API.
/// Precedence: predicate set → single predicate (+ optional positional arg
/// filters) → all facts. Pulled out as a pure function so the dispatch is
/// unit-testable without the MCP `CallToolResult` envelope.
fn select_facts(
    network: &phr::ReteNetwork,
    params: &PredicateFilter,
) -> Result<Vec<phr::Fact>, phr::ReteError> {
    if let Some(predicates) = &params.predicates {
        let refs: Vec<&str> = predicates.iter().map(String::as_str).collect();
        network.facts_matching_predicates(&refs)
    } else if let Some(predicate) = &params.predicate {
        let filters: Vec<(usize, &str)> = params
            .arg_filters
            .iter()
            .flatten()
            .map(|f| (f.index, f.value.as_str()))
            .collect();
        network.facts_matching(predicate, &filters)
    } else {
        network.facts_snapshot()
    }
}

#[cfg(test)]
mod list_facts_query_tests {
    use super::*;

    fn fact(id: &str, predicate: &str, args: &[&str]) -> phr::Fact {
        phr::Fact {
            id: id.into(),
            predicate: predicate.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            timestamp: 0,
            source: None,
        }
    }

    #[tokio::test]
    async fn select_facts_dispatches_all_three_query_shapes() {
        let net = phr::ReteNetwork::new();
        for f in [
            fact("e1", "equipped", &["alice", "head"]),
            fact("e2", "equipped", &["bob", "head"]),
            fact("g1", "gold", &["alice", "30"]),
        ] {
            net.assert_fact(f).await.unwrap();
        }

        // no params → every fact
        let all = select_facts(
            &net,
            &PredicateFilter {
                predicate: None,
                predicates: None,
                arg_filters: None,
            },
        )
        .unwrap();
        assert_eq!(all.len(), 3);

        // single predicate + positional arg filter
        let alice_equipped = select_facts(
            &net,
            &PredicateFilter {
                predicate: Some("equipped".into()),
                predicates: None,
                arg_filters: Some(vec![ArgFilter {
                    index: 0,
                    value: "alice".into(),
                }]),
            },
        )
        .unwrap();
        assert_eq!(alice_equipped.len(), 1);
        assert_eq!(alice_equipped[0].id, "e1");

        // predicate set membership
        let set = select_facts(
            &net,
            &PredicateFilter {
                predicate: None,
                predicates: Some(vec!["equipped".into(), "gold".into()]),
                arg_filters: None,
            },
        )
        .unwrap();
        assert_eq!(set.len(), 3);
    }
}

#[cfg(test)]
mod tool_registration_tests {
    use super::*;

    /// Regression: the stats tool was once registered as `get_values` (a
    /// leftover from a codebase-wide `Stats` → `Values` rename). The CLI
    /// subcommand was correctly reverted to `phr-mcp stats`, but the MCP
    /// method name was missed in the same pass, leaving the user-facing
    /// surface inconsistent. This test guards against the mismatch
    /// reappearing — the MCP tool name must match the CLI subcommand.
    #[test]
    fn stats_tool_registered_as_get_stats_not_get_values() {
        let mcp = EpistemeMcp::new();
        assert!(
            mcp.tool_router.has_route("get_stats"),
            "get_stats tool must be registered (matches `phr-mcp stats` CLI). Registered tools: {:?}",
            mcp.tool_router
                .list_all()
                .iter()
                .map(|t| t.name.to_string())
                .collect::<Vec<_>>()
        );
        assert!(
            !mcp.tool_router.has_route("get_values"),
            "get_values must NOT be registered — the surface uses `stats`, not `values`"
        );
    }

    /// One drift tool, not three. The three removed names must NOT be
    /// registered — an incomplete removal is the failure this catches, and
    /// it is the same class of SPEC-vs-code gap the previous versions of
    /// these assertions were written to guard against.
    #[test]
    fn drift_is_one_tool_and_the_three_old_names_are_gone() {
        let mcp = EpistemeMcp::new();
        assert!(
            mcp.tool_router.has_route("get_drift"),
            "get_drift tool must be registered (matches `phr-mcp drift` CLI)"
        );
        for gone in ["get_claude_md_drift", "get_memory_drift", "get_wiki_drift"] {
            assert!(
                !mcp.tool_router.has_route(gone),
                "{gone} must be removed — superseded by get_drift(source)"
            );
        }
    }

    /// The confidence-scoring MCP tools are registered.
    #[test]
    fn confidence_tools_are_registered() {
        let mcp = EpistemeMcp::new();
        assert!(
            mcp.tool_router.has_route("get_confidence"),
            "get_confidence tool must be registered"
        );
        assert!(
            mcp.tool_router.has_route("submit_suggestion"),
            "submit_suggestion tool must be registered"
        );
    }

    /// Broader regression: no MCP tool should carry the `values` naming
    /// the broken sweep introduced. Catches future drift in either
    /// direction.
    #[test]
    fn no_registered_tool_uses_values_naming() {
        let mcp = EpistemeMcp::new();
        let stragglers: Vec<String> = mcp
            .tool_router
            .list_all()
            .iter()
            .map(|t| t.name.to_string())
            .filter(|n| n.contains("values"))
            .collect();
        assert!(
            stragglers.is_empty(),
            "no MCP tool should carry 'values' in its name — the surface uses 'stats'. Found: {:?}",
            stragglers
        );
    }

    /// Regression: `get_journey` (0.13.0) is registered.
    #[test]
    fn journey_tool_is_registered() {
        let mcp = EpistemeMcp::new();
        assert!(
            mcp.tool_router.has_route("get_journey"),
            "get_journey tool must be registered (matches `phr-mcp journey` CLI)"
        );
    }

    /// Regression: `query_code_graph` (0.9.0) is registered.
    #[test]
    fn code_graph_query_tool_is_registered() {
        let mcp = EpistemeMcp::new();
        assert!(
            mcp.tool_router.has_route("query_code_graph"),
            "query_code_graph tool must be registered (matches `phr-mcp graph query` CLI)"
        );
        assert!(
            mcp.tool_router.has_route("get_code_graph_status"),
            "get_code_graph_status must expose `phr-mcp graph status` over MCP"
        );
        assert!(
            mcp.tool_router.has_route("rebuild_code_graph"),
            "rebuild_code_graph must expose `phr-mcp graph rebuild` over MCP"
        );
    }

    /// The `#[tool]` macro only registers methods inside the single
    /// `#[tool_router] impl` block. A method placed in the other `impl
    /// EpistemeMcp` block compiles cleanly and is silently absent from the
    /// tool list — this is the assertion that catches it.
    #[test]
    fn ownership_evidence_tool_is_registered() {
        let mcp = EpistemeMcp::new();
        assert!(
            mcp.tool_router.has_route("query_ownership_evidence"),
            "query_ownership_evidence must be registered (matches `phr-mcp graph ownership` CLI). Registered tools: {:?}",
            mcp.tool_router
                .list_all()
                .iter()
                .map(|t| t.name.to_string())
                .collect::<Vec<_>>()
        );
    }
}

#[cfg(test)]
mod clear_consequences_tool_tests {
    use super::*;

    #[tokio::test]
    async fn clear_consequences_reports_count_and_empties_memory() {
        let server = EpistemeMcp::new();
        server.consequences.lock().await.extend([
            Consequence {
                kind: ConsequenceKind::Event,
                predicate: "one".into(),
                payload: serde_json::json!({}),
                provenance: phr::Provenance::Asserted { by: "test".into() },
            },
            Consequence {
                kind: ConsequenceKind::Constraint,
                predicate: "two".into(),
                payload: serde_json::json!({}),
                provenance: phr::Provenance::Asserted { by: "test".into() },
            },
        ]);
        let result = server.clear_consequences().await.expect("tool response");
        let text = match &result.content[0] {
            ContentBlock::Text(text) => text.text.as_str(),
            other => panic!("unexpected response: {other:?}"),
        };
        assert_eq!(text, "Cleared 2 consequence(s)");
        assert!(server.consequences.lock().await.is_empty());
    }
}

#[cfg(test)]
mod audit_tool_tests {
    use super::*;

    #[test]
    fn audit_response_prepends_diagnostics_to_mcp_text_body() {
        let body = r#"{"files_scanned":1,"rules":[]}"#.to_string();
        let diagnostics = vec![
            "phronesis: audit rule `bad-script` was skipped because its `__script__` guard is unsupported."
                .to_string(),
        ];

        let response = EpistemeMcp::audit_response(body.clone(), &diagnostics);
        assert!(response.starts_with(&diagnostics[0]), "{response}");
        assert!(response.ends_with(&body), "{response}");
        assert_eq!(EpistemeMcp::audit_response(body.clone(), &[]), body);
    }
}

#[cfg(test)]
mod list_language_packs_tool_tests {
    use super::*;

    fn write_pack(dir: &std::path::Path, id: &str, ext: &str) {
        let queries = dir.join("queries");
        std::fs::create_dir_all(&queries).unwrap();
        std::fs::write(queries.join("decls.scm"), "(function_definition) @def").unwrap();
        let manifest = serde_json::json!({
            "schema_version": 1, "adapter_api": 1, "id": id, "version": "0.1.0",
            "language": id, "extensions": [ext], "grammar": "python",
            "capabilities": ["structural_facts"],
            "queries": [{"id": "decls", "path": "queries/decls.scm", "emit": [
                {"kind": "declaration", "name": "${name}", "scope": "", "span_capture": "def"}
            ]}],
        });
        std::fs::write(dir.join("pack.json"), manifest.to_string()).unwrap();
    }

    #[test]
    fn tool_is_registered() {
        let mcp = EpistemeMcp::new();
        assert!(
            mcp.tool_router.has_route("list_language_packs"),
            "list_language_packs must be registered. Registered tools: {:?}",
            mcp.tool_router
                .list_all()
                .iter()
                .map(|t| t.name.to_string())
                .collect::<Vec<_>>()
        );
    }

    /// The MCP tool and `phr-mcp pack list --json` must return the same
    /// document for the same project: both call `language_packs::inspect`
    /// through this one payload builder, so they cannot drift.
    #[test]
    fn payload_matches_direct_inspect_call() {
        let project = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        write_pack(src.path(), "demo_mcp", "demomcp");
        crate::language_packs::install::install(project.path(), src.path(), false)
            .expect("install");

        let payload =
            EpistemeMcp::language_pack_inventory_payload(project.path()).expect("payload builds");
        let direct = serde_json::to_value(crate::language_packs::inspect(project.path()))
            .expect("inspect serializes");
        assert_eq!(payload, direct);
    }

    /// Listing is read-only: it must not write anything to the project, and
    /// a pack installed or removed between two calls must be reflected —
    /// there is no server-side cache of the registry snapshot.
    #[test]
    fn install_and_remove_are_visible_across_two_calls_with_no_writes() {
        let project = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        write_pack(src.path(), "demo_visibility", "demovis");

        let before = EpistemeMcp::language_pack_inventory_payload(project.path()).unwrap();
        assert!(
            before["packs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == "go" && p["origin"] == "built_in")
        );
        assert!(
            before["packs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["id"] != "demo_visibility")
        );
        assert!(
            !project.path().join(".phronesis").exists(),
            "listing an empty project must not create .phronesis"
        );

        crate::language_packs::install::install(project.path(), src.path(), false)
            .expect("install");
        let after_install = EpistemeMcp::language_pack_inventory_payload(project.path()).unwrap();
        assert!(
            after_install["packs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == "demo_visibility" && p["origin"] == "installed")
        );
        assert!(
            after_install["packs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == "go" && p["origin"] == "built_in")
        );

        std::fs::remove_dir_all(project.path().join(".phronesis/packs/demo_visibility")).unwrap();
        let after_remove = EpistemeMcp::language_pack_inventory_payload(project.path()).unwrap();
        assert!(
            after_remove["packs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["id"] != "demo_visibility")
        );
        assert!(
            after_remove["packs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == "go" && p["origin"] == "built_in")
        );
    }

    /// A broken pack (unparseable manifest) stays a visible, diagnosable
    /// entry rather than being silently dropped from the list.
    #[test]
    fn broken_pack_remains_visible_with_diagnostics() {
        let project = tempfile::tempdir().unwrap();
        let pack_dir = project.path().join(".phronesis/packs/broken");
        std::fs::create_dir_all(&pack_dir).unwrap();
        std::fs::write(pack_dir.join("pack.json"), "{ not valid json").unwrap();

        let payload = EpistemeMcp::language_pack_inventory_payload(project.path()).unwrap();
        let packs = payload["packs"].as_array().unwrap();
        let broken = packs
            .iter()
            .find(|p| {
                p["location"]
                    .as_str()
                    .is_some_and(|path| path.ends_with("/broken"))
            })
            .expect("broken installed row");
        assert_eq!(broken["status"], "invalid");
        assert!(!broken["diagnostics"].as_array().unwrap().is_empty());
        assert!(
            packs
                .iter()
                .any(|p| p["id"] == "go" && p["origin"] == "built_in")
        );
        assert_eq!(payload["complete"], false);
    }
}

#[cfg(test)]
mod ownership_evidence_tool_tests {
    use super::*;
    use crate::graph::model::Edge;
    use crate::graph::ownership::query as ownership;
    use crate::graph::{ownership as own, store};

    const FUNCTION: &str = "rust:demo::llm::scheduler::Scheduler::acquire";
    const LOCK: &str = "rust:demo::llm::scheduler::Scheduler::acquire#ownership:lock:12";
    const AWAIT: &str = "rust:demo::llm::scheduler::Scheduler::acquire#ownership:await:80";

    /// A project root with ownership enabled and a small graph on disk.
    fn seed(root: &std::path::Path) {
        let phr = root.join(".phronesis");
        std::fs::create_dir_all(&phr).expect("create .phronesis");
        std::fs::write(
            phr.join("graph.toml"),
            "[ownership.rust]\nenabled = true\ninclude = [\"src/**/*.rs\"]\n",
        )
        .expect("write graph.toml");
        let edges = vec![
            Edge::base(own::OWNERSHIP_SITE, &[LOCK], "src/scheduler.rs"),
            Edge::base(
                own::OWNERSHIP_SITE_IN_FUNCTION,
                &[LOCK, FUNCTION],
                "src/scheduler.rs",
            ),
            Edge::base(
                own::OWNERSHIP_SITE_SPAN,
                &[LOCK, "src/scheduler.rs", "12", "40"],
                "src/scheduler.rs",
            ),
            Edge::base(
                own::SYNC_LOCK_SITE,
                &[LOCK, "lock", "guard"],
                "src/scheduler.rs",
            ),
            Edge::base(
                own::OWNERSHIP_EVIDENCE,
                &[LOCK, "ast", own::PROVIDER_TREE_SITTER_RUST],
                "src/scheduler.rs",
            ),
            Edge::base(own::OWNERSHIP_SITE, &[AWAIT], "src/scheduler.rs"),
            Edge::base(
                own::OWNERSHIP_SITE_IN_FUNCTION,
                &[AWAIT, FUNCTION],
                "src/scheduler.rs",
            ),
            Edge::base(
                own::OWNERSHIP_SITE_SPAN,
                &[AWAIT, "src/scheduler.rs", "80", "92"],
                "src/scheduler.rs",
            ),
            Edge::base(own::AWAIT_SITE, &[AWAIT], "src/scheduler.rs"),
            Edge::base(
                own::OWNERSHIP_EVIDENCE,
                &[AWAIT, "ast", own::PROVIDER_TREE_SITTER_RUST],
                "src/scheduler.rs",
            ),
            Edge::base(
                own::LOCK_SCOPE_ENDS_BEFORE_AWAIT,
                &[FUNCTION, LOCK, AWAIT],
                "src/scheduler.rs",
            ),
            Edge::base(
                own::OWNERSHIP_ANALYSIS_STATUS,
                &[FUNCTION, "mir_lowering", "unavailable", "async_lowering"],
                "src/scheduler.rs",
            ),
        ];
        store::write_atomic(&store::graph_path(root), &edges).expect("write graph");
    }

    /// §13.2: CLI and MCP must return identical grouped evidence. Today the
    /// two graph-query surfaces already disagree about their JSON envelope
    /// (`{total, returned, results}` vs. the same plus `truncated`), which is
    /// exactly the drift this pins shut: the MCP payload must equal the
    /// bytes the CLI prints under `--json`, field for field.
    #[test]
    fn the_mcp_payload_is_the_same_document_the_cli_prints() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        seed(dir.path());

        let cli_report = ownership::load(dir.path(), FUNCTION, 20).expect("cli report");
        let cli_json: serde_json::Value =
            serde_json::from_str(&ownership::render_json(&cli_report)).expect("cli json parses");
        let mcp_json =
            EpistemeMcp::ownership_evidence_payload(dir.path(), FUNCTION, 20).expect("mcp payload");

        assert_eq!(
            mcp_json, cli_json,
            "the MCP tool must not add, drop, or rename a field the CLI renders"
        );
        assert!(
            mcp_json.is_object(),
            "ok_json rejects a non-object payload at runtime"
        );
        assert_eq!(
            mcp_json["functions"][0]["relationships"][0]["relation"],
            own::LOCK_SCOPE_ENDS_BEFORE_AWAIT,
            "the grouped evidence must survive the MCP envelope"
        );
    }

    /// The three empty states must survive the MCP boundary as distinct
    /// answers rather than collapsing into one empty list.
    #[test]
    fn the_mcp_payload_distinguishes_disabled_no_graph_and_no_match() {
        let disabled = tempfile::TempDir::new().expect("tempdir");
        let payload = EpistemeMcp::ownership_evidence_payload(disabled.path(), "*", 20)
            .expect("disabled payload");
        assert_eq!(
            payload["state"], "disabled",
            "a project without [ownership.rust] reports disabled, not empty"
        );

        let no_graph = tempfile::TempDir::new().expect("tempdir");
        std::fs::create_dir_all(no_graph.path().join(".phronesis")).expect("mkdir");
        std::fs::write(
            no_graph.path().join(".phronesis/graph.toml"),
            "[ownership.rust]\nenabled = true\n",
        )
        .expect("write config");
        let payload = EpistemeMcp::ownership_evidence_payload(no_graph.path(), "*", 20)
            .expect("no-graph payload");
        assert_eq!(
            payload["state"], "no_graph",
            "an unbuilt graph reports no_graph, not an empty match"
        );

        let seeded = tempfile::TempDir::new().expect("tempdir");
        seed(seeded.path());
        let payload = EpistemeMcp::ownership_evidence_payload(seeded.path(), "rust:other::*", 20)
            .expect("no-match payload");
        assert_eq!(
            payload["state"], "no_match",
            "a graph that matched nothing reports no_match"
        );
        assert!(
            payload["message"]
                .as_str()
                .is_some_and(|m| m.contains("not proof")),
            "an empty match must never read as proof the code is clean: {payload}"
        );
    }
}

#[cfg(test)]
mod get_journey_tests {
    use super::*;

    /// Default shape: the bare fact array `get_journey` has always returned.
    /// Adding lifecycle records must not move an existing consumer's cheese.
    #[test]
    fn get_journey_payload_defaults_to_the_bare_fact_array() {
        let rows = vec![crate::journey_cli::JourneyRow {
            predicate: "journey_seen".into(),
            selector: "auth".into(),
            window: "s".into(),
            extra: vec![],
            rules: vec!["auth-churn".into()],
        }];
        let payload = crate::journey_cli::render_json(&rows).expect("render");
        let v: serde_json::Value = serde_json::from_str(&payload).expect("valid json");
        assert!(
            v.is_array(),
            "the default response is still a bare array: {payload}"
        );
        assert_eq!(v[0]["predicate"], "journey_seen");
    }

    /// Opt-in shape: `include_lifecycle: true` wraps the same array under `facts`
    /// and adds `lifecycle`.
    #[test]
    fn get_journey_payload_envelope_carries_facts_and_lifecycle() {
        let rows = vec![crate::journey_cli::JourneyRow {
            predicate: "journey_seen".into(),
            selector: "auth".into(),
            window: "s".into(),
            extra: vec![],
            rules: vec!["auth-churn".into()],
        }];
        let life = vec![crate::journey_cli::LifecycleRow {
            ts: 10,
            sid: "s-1".into(),
            seq: 3,
            kind: "prompt".into(),
            mode: Some("correction".into()),
            host: Some("claude".into()),
            agent_type: None,
            kalpa: Some("demo".into()),
        }];
        let payload = EpistemeMcp::journey_payload(&rows, &life);
        let v: serde_json::Value = serde_json::from_str(&payload).expect("valid json");
        assert_eq!(v["facts"][0]["predicate"], "journey_seen");
        assert_eq!(
            v["facts"],
            serde_json::json!(rows),
            "facts is the unchanged row array"
        );
        assert_eq!(v["lifecycle"][0]["kind"], "prompt");
        assert_eq!(v["lifecycle"][0]["mode"], "correction");
        assert_eq!(v["lifecycle"][0]["kalpa"], "demo");
        assert!(
            !payload.contains("\"prompt\":"),
            "no prompt text over MCP: {payload}"
        );
    }

    /// The parameter itself: absent means false, so an old caller's argument-less
    /// invocation deserializes and keeps the old shape.
    #[test]
    fn get_journey_params_default_include_lifecycle_is_false() {
        let p: crate::server_params::GetJourneyParams =
            serde_json::from_str("{}").expect("empty params deserialize");
        assert!(!p.include_lifecycle);
        let p: crate::server_params::GetJourneyParams =
            serde_json::from_str(r#"{"include_lifecycle":true}"#).expect("params deserialize");
        assert!(p.include_lifecycle);
    }
}

#[cfg(test)]
mod server_instructions_tests {
    use super::*;

    #[test]
    fn instructions_name_the_graph_entry_points_and_the_agent_guide() {
        let info = EpistemeMcp::new().get_info();
        let text = info.instructions.unwrap_or_default();
        assert_eq!(text, SERVER_INSTRUCTIONS);
        for needle in [
            "query_code_graph",
            "get_code_graph_status",
            "rebuild_code_graph",
            "select_tests",
            "list_language_packs",
            "https://github.com/awaterma/phronesis/blob/main/docs/FOR_AGENTS.md",
        ] {
            assert!(text.contains(needle), "instructions must mention {needle}");
        }
    }

    /// Every backticked snake_case name containing `_` that is not a graph
    /// relation or response field must be a registered tool, so the instructions
    /// cannot point an agent at a tool that does not exist.
    #[test]
    fn every_backticked_tool_name_in_instructions_is_registered() {
        let mcp = EpistemeMcp::new();
        // Graph relations and response fields, not tools.
        let not_tools = ["tested_by", "static_note"];
        let names: Vec<&str> = SERVER_INSTRUCTIONS
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|t| t.contains('_') && t.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
            .filter(|t| !not_tools.contains(t))
            .collect();
        assert!(names.len() >= 8, "expected tool names, found {names:?}");
        for name in names {
            assert!(
                mcp.tool_router.has_route(name),
                "instructions mention `{name}` but no such tool is registered"
            );
        }
    }
}
