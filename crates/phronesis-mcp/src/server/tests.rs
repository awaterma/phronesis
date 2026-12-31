//! Tool-registration, server-instruction, and consequence-tool tests.

use super::*;
use phr::ConsequenceKind;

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

    #[tokio::test]
    async fn get_test_evidence_returns_schema_one_with_empty_unknown_rows() {
        let mcp = EpistemeMcp::new();
        let result = mcp
            .get_test_evidence(Parameters(GetTestEvidenceParams {
                function: "rust:phronesis_mcp::not_a_function".to_string(),
            }))
            .await
            .expect("test evidence tool result");
        let wire = serde_json::to_value(result).expect("serialize MCP tool result");
        let payload = &wire["structuredContent"];
        assert_eq!(payload["schema_version"], 1);
        assert_eq!(payload["function_status"], "unknown");
        assert_eq!(payload["evidence"], serde_json::json!([]));
    }

    #[test]
    fn test_evidence_tool_is_registered() {
        let mcp = EpistemeMcp::new();
        assert!(
            mcp.tool_router.has_route("get_test_evidence"),
            "get_test_evidence must expose the shared function evidence query over MCP"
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
