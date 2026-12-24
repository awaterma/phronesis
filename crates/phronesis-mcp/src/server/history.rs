//! Action-log, stats, audit, trend, and drift tools.

use super::EpistemeMcp;
use crate::action_log;
use crate::security;
use crate::server_params::AuditCodebaseParams;
use crate::server_params::GetActionLogParams;
use crate::server_params::GetDebtTrendParams;
use crate::server_params::GetDriftParams;
use crate::server_params::GetStatsParams;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;
use rmcp::model::ContentBlock;

impl EpistemeMcp {
    pub(super) fn audit_response(body: String, diagnostics: &[String]) -> String {
        if diagnostics.is_empty() {
            body
        } else {
            format!("{}\n\n{}", diagnostics.join("\n"), body)
        }
    }

    pub(super) async fn get_action_log_impl(
        &self,
        params: GetActionLogParams,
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

    pub(super) async fn get_stats_impl(
        &self,
        params: GetStatsParams,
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

    pub(super) async fn audit_codebase_impl(
        &self,
        params: AuditCodebaseParams,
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

    pub(super) async fn get_debt_trend_impl(
        &self,
        params: GetDebtTrendParams,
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

    pub(super) async fn get_drift_impl(
        &self,
        params: GetDriftParams,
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
