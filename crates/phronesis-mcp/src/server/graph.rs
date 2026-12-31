//! Code-graph, ownership-evidence, and test-selection tools.

use super::EpistemeMcp;
use crate::security;
use crate::security::validate_string;
use crate::server_params::GetTestEvidenceParams;
use crate::server_params::OwnershipEvidenceParams;
use crate::server_params::QueryCodeGraphParams;
use crate::server_params::SelectTestsParams;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

/// Default cap on `select_tests` results: static reach is transitive, so a
/// central function can select most of a suite.
const DEFAULT_SELECT_TESTS_LIMIT: usize = 100;

impl EpistemeMcp {
    pub(super) fn code_graph_status(root: &std::path::Path) -> Result<serde_json::Value, McpError> {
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
                        && file.as_str()
                            != phronesis_graph::mcp_support::RUST_MODULE_CONTEXT_INDEX_KEY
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
    pub(super) fn ownership_evidence_payload(
        root: &std::path::Path,
        function: &str,
        limit: usize,
    ) -> Result<serde_json::Value, McpError> {
        use crate::graph::ownership::query as ownership;
        let report =
            ownership::load(root, function, limit).map_err(|e| Self::err(e.to_string()))?;
        serde_json::to_value(&report).map_err(|e| Self::err(e.to_string()))
    }

    /// Return the shared resolver report without changing either evidence store.
    pub(super) fn test_evidence_payload(
        root: &std::path::Path,
        function: &str,
    ) -> Result<serde_json::Value, McpError> {
        let report = crate::test_evidence::query(root, function);
        serde_json::to_value(report).map_err(|e| Self::err(e.to_string()))
    }

    pub(super) async fn get_test_evidence_impl(
        &self,
        params: GetTestEvidenceParams,
    ) -> Result<CallToolResult, McpError> {
        validate_string(&params.function, "function").map_err(|e| Self::err(e.to_string()))?;
        let root = security::project_root();
        let payload = Self::test_evidence_payload(&root, &params.function)?;
        let evidence_count = payload["evidence"].as_array().map_or(0, Vec::len);
        Self::log_event("get_test_evidence", |e| {
            e.with("function", params.function.clone())
                .with("evidence_rows", evidence_count)
        });
        Self::ok_json(payload)
    }

    pub(super) async fn query_code_graph_impl(
        &self,
        params: QueryCodeGraphParams,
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

    pub(super) async fn query_ownership_evidence_impl(
        &self,
        params: OwnershipEvidenceParams,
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

    pub(super) async fn select_tests_impl(
        &self,
        params: SelectTestsParams,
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

    pub(super) async fn get_code_graph_status_impl(&self) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        Self::ok_json(Self::code_graph_status(&root)?)
    }

    pub(super) async fn rebuild_code_graph_impl(&self) -> Result<CallToolResult, McpError> {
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

    #[test]
    fn test_evidence_payload_is_the_shared_resolver_json_object() {
        let root = tempfile::TempDir::new().expect("tempdir");
        let expected = serde_json::to_value(crate::test_evidence::query(
            root.path(),
            "rust:demo::missing",
        ))
        .expect("serialize shared query");
        let actual = EpistemeMcp::test_evidence_payload(root.path(), "rust:demo::missing")
            .expect("MCP payload");
        assert_eq!(actual, expected);
        assert!(
            actual.is_object(),
            "the structured MCP result must be an object"
        );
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
