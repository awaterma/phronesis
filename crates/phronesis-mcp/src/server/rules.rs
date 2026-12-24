//! Rule management, markdown extraction, and rules-file persistence tools.

use super::EpistemeMcp;
use super::markdown::extract_rules_from_markdown;
use crate::rules_file;
use crate::security;
use crate::security::MAX_RULES;
use crate::security::require_extension;
use crate::security::resolve_safe_path;
use crate::security::validate_args;
use crate::security::validate_string;
use crate::server_params::AddRuleParams;
use crate::server_params::FilePathParam;
use crate::server_params::RuleIdParam;
use crate::server_params::SaveRulesParams;
use phr::Action;
use phr::Condition;
use phr::Rule;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;
use std::collections::HashSet;

impl EpistemeMcp {
    pub(super) fn validate_rule_params(
        params: &AddRuleParams,
    ) -> Result<(), security::SecurityError> {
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

    /// Validate that `phase` is `"pre"` or `"post"` and return it unchanged,
    /// or return an [`McpError`] if it is neither.
    pub(super) fn validate_default_phase(phase: &str) -> Result<&str, McpError> {
        if phase == "pre" || phase == "post" {
            Ok(phase)
        } else {
            Err(Self::err(format!(
                "phase must be \"pre\" or \"post\", got: {}",
                phase
            )))
        }
    }

    pub(super) async fn add_rule_impl(
        &self,
        params: AddRuleParams,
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

    pub(super) async fn list_rules_impl(&self) -> Result<CallToolResult, McpError> {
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

    pub(super) async fn get_rule_impl(
        &self,
        params: RuleIdParam,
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

    pub(super) async fn remove_rule_impl(
        &self,
        params: RuleIdParam,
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

    pub(super) async fn extract_rules_impl(
        &self,
        params: FilePathParam,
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

    pub(super) async fn save_rules_impl(
        &self,
        params: SaveRulesParams,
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

    pub(super) async fn load_rules_file_impl(&self) -> Result<CallToolResult, McpError> {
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
}
