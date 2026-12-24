//! Work-unit confidence, journey, and suggestion tools.

use super::EpistemeMcp;
use crate::security;
use crate::server_params::GetConfidenceParams;
use crate::server_params::GetJourneyParams;
use crate::server_params::SubmitSuggestionParams;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

impl EpistemeMcp {
    /// Serialize the opt-in `get_journey` envelope: derived facts plus the
    /// lifecycle records the CLI renders, with the same field names. Only
    /// reached when the caller passes `include_lifecycle: true`.
    pub(super) fn journey_payload(
        rows: &[crate::journey_cli::JourneyRow],
        lifecycle: &[crate::journey_cli::LifecycleRow],
    ) -> String {
        serde_json::json!({ "facts": rows, "lifecycle": lifecycle }).to_string()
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

    pub(super) async fn get_confidence_impl(
        &self,
        params: GetConfidenceParams,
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

    pub(super) async fn get_journey_impl(
        &self,
        params: GetJourneyParams,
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

    pub(super) async fn submit_suggestion_impl(
        &self,
        params: SubmitSuggestionParams,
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
