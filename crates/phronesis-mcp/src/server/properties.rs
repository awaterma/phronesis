//! Property status transition tool.

use super::EpistemeMcp;
use crate::security;
use crate::server_params::SetPropertyStatusParams;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;
use rmcp::model::ContentBlock;

impl EpistemeMcp {
    pub(super) async fn set_property_status_impl(
        &self,
        params: SetPropertyStatusParams,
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
