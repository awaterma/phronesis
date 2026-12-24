//! Firing, agenda, and consequence tools.

use super::EpistemeMcp;
use crate::security;
use crate::security::MAX_CONSEQUENCES;
use crate::server_params::KindFilter;
use crate::server_params::PredicateFilter;
use phr::Action;
use phr::ConsequenceKind;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

impl EpistemeMcp {
    pub(super) async fn fire_rules_impl(&self) -> Result<CallToolResult, McpError> {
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

    pub(super) async fn get_agenda_impl(&self) -> Result<CallToolResult, McpError> {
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

    pub(super) async fn check_constraints_impl(
        &self,
        params: PredicateFilter,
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

    pub(super) async fn get_consequences_impl(
        &self,
        params: KindFilter,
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

    pub(super) async fn clear_consequences_impl(&self) -> Result<CallToolResult, McpError> {
        let mut consequences = self.consequences.lock().await;
        let count = consequences.len();
        consequences.clear();
        Self::ok_text(format!("Cleared {} consequence(s)", count))
    }
}
