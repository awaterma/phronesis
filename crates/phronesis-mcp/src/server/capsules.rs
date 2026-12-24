//! Emitted-capsule and section-context tools.

use super::EpistemeMcp;
use crate::security;
use crate::security::validate_string;
use crate::server_params::EmittedCapsuleIdParam;
use crate::server_params::SetSectionContextParams;
use phr::Fact;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

impl EpistemeMcp {
    pub(super) async fn list_emitted_capsules_impl(&self) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        let capsules = crate::capsule::read_snapshot(&root).map_err(Self::err)?;
        Self::ok_collection("capsules", capsules)
    }

    pub(super) async fn acknowledge_emitted_capsule_impl(
        &self,
        params: EmittedCapsuleIdParam,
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

    pub(super) async fn retract_emitted_capsule_impl(
        &self,
        params: EmittedCapsuleIdParam,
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

    pub(super) async fn set_section_context_impl(
        &self,
        params: SetSectionContextParams,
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

    pub(super) async fn clear_section_context_impl(&self) -> Result<CallToolResult, McpError> {
        let network = self.network.lock().await;
        let result = network.retract_fact("__section_context__").await;
        let cleared = result.is_ok();
        Self::log_event("clear_section_context", |e| e.with("cleared", cleared));
        match result {
            Ok(_) => Self::ok_text("Section context cleared".to_string()),
            Err(_) => Self::ok_text("No section context was set".to_string()),
        }
    }
}
