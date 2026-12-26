//! Rhai predicate-provider tools.

use super::EpistemeMcp;
use crate::security;
use crate::server_params::AddPredicateProviderParams;
use crate::server_params::PredicateProviderNameParam;
use crate::server_params::TestPredicateProviderParams;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

impl EpistemeMcp {
    pub(super) async fn add_predicate_provider_impl(
        &self,
        params: AddPredicateProviderParams,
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

    pub(super) async fn list_predicate_providers_impl(&self) -> Result<CallToolResult, McpError> {
        let providers =
            crate::predicate_provider::list(&security::project_root()).map_err(Self::err)?;
        Self::ok_text(
            serde_json::to_string_pretty(&serde_json::json!({"providers": providers}))
                .map_err(Self::err)?,
        )
    }

    pub(super) async fn get_predicate_provider_impl(
        &self,
        params: PredicateProviderNameParam,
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

    pub(super) async fn test_predicate_provider_impl(
        &self,
        params: TestPredicateProviderParams,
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

    pub(super) async fn remove_predicate_provider_impl(
        &self,
        params: PredicateProviderNameParam,
    ) -> Result<CallToolResult, McpError> {
        crate::predicate_provider::remove(&security::project_root(), &params.name)
            .map_err(Self::err)?;
        Self::log_event("remove_predicate_provider", |entry| {
            entry.with("provider", params.name.clone())
        });
        Self::ok_text(format!("Predicate provider '{}' removed", params.name))
    }
}
