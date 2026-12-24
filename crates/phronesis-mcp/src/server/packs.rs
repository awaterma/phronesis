//! Language-pack inventory tool.

use super::EpistemeMcp;
use crate::security;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

impl EpistemeMcp {
    /// `PackInventory` for `root`, as the structured payload `list_language_packs`
    /// and `phr-mcp pack list --json` both return — the same underlying
    /// `language_packs::inspect` call either way, so the two surfaces cannot
    /// drift. Takes an explicit root for the same reason
    /// [`Self::ownership_evidence_payload`] does: a test can assert parity
    /// without mutating `PHRONESIS_PROJECT_ROOT`.
    pub(super) fn language_pack_inventory_payload(
        root: &std::path::Path,
    ) -> Result<serde_json::Value, McpError> {
        let inventory = crate::language_packs::inspect(root);
        serde_json::to_value(&inventory).map_err(|e| Self::err(e.to_string()))
    }

    pub(super) async fn list_language_packs_impl(&self) -> Result<CallToolResult, McpError> {
        let root = security::project_root();
        Self::ok_json(Self::language_pack_inventory_payload(&root)?)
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
