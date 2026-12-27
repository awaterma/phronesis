//! End-to-end contract for `phr-mcp graph evidence` against the real binary.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

fn run(
    function: &str,
    path: &std::path::Path,
    cwd: &std::path::Path,
    json: bool,
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_phr-mcp"));
    command
        .current_dir(cwd)
        .args(["graph", "evidence", function, "--path"]);
    command.arg(path);
    if json {
        command.arg("--json");
    }
    command.output().expect("run graph evidence")
}

#[test]
fn explicit_path_uses_untrusted_graph_precedence_and_emits_empty_json_rows() {
    let project = tempfile::tempdir().expect("project dir");
    let caller = tempfile::tempdir().expect("caller dir");
    let output = run("rust:demo::missing", project.path(), caller.path(), true);

    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(
        output.stderr.is_empty(),
        "JSON mode has no stderr: {output:?}"
    );
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON report");
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["function"], "rust:demo::missing");
    assert_eq!(report["function_status"], "unknown");
    assert_eq!(report["graph"]["status"], "unavailable");
    assert_eq!(report["evidence"], serde_json::json!([]));
}

#[test]
fn current_graph_unknown_function_returns_four_with_a_report() {
    let project = tempfile::tempdir().expect("project dir");
    let caller = tempfile::tempdir().expect("caller dir");
    std::fs::create_dir_all(project.path().join("src")).expect("create source dir");
    std::fs::write(
        project.path().join("src/lib.rs"),
        "pub fn known_function() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn exercises_known_function() {\n        super::known_function();\n    }\n}\n",
    )
    .expect("write source");
    phronesis_mcp::graph::sync::rebuild(project.path()).expect("build a fresh fixture graph");

    let unknown = run("rust:demo::missing", project.path(), caller.path(), true);
    assert_eq!(unknown.status.code(), Some(4), "{unknown:?}");
    assert!(
        unknown.stderr.is_empty(),
        "JSON mode has no stderr: {unknown:?}"
    );
    let unknown_report: serde_json::Value =
        serde_json::from_slice(&unknown.stdout).expect("stdout is one JSON report");
    assert_eq!(unknown_report["function_status"], "unknown");
    assert_eq!(unknown_report["graph"]["status"], "current");
    assert_eq!(unknown_report["evidence"], serde_json::json!([]));

    let graph =
        phronesis_mcp::graph::store::load(&phronesis_mcp::graph::store::graph_path(project.path()))
            .expect("load the generated fixture graph");
    let known_function = graph
        .iter()
        .find(|edge| {
            edge.p == "defines_fn"
                && edge
                    .a
                    .get(1)
                    .is_some_and(|name| name.ends_with("known_function"))
        })
        .and_then(|edge| edge.a.get(1))
        .expect("canonical identity for known_function");
    let known = run(known_function, project.path(), caller.path(), true);
    assert_eq!(known.status.code(), Some(0), "{known:?}");
    assert!(
        known.stderr.is_empty(),
        "JSON mode has no stderr: {known:?}"
    );
    let known_report: serde_json::Value =
        serde_json::from_slice(&known.stdout).expect("stdout is one JSON report");
    assert_eq!(known_report["function_status"], "known");
    let evidence = known_report["evidence"].as_array().expect("evidence array");
    assert!(
        !evidence.is_empty(),
        "the test call should yield static evidence"
    );

    let human = run(known_function, project.path(), caller.path(), false);
    assert_eq!(human.status.code(), Some(0), "{human:?}");
    let human_stdout = String::from_utf8_lossy(&human.stdout);
    assert!(
        human_stdout.contains(&format!("Function: {known_function} (Known)")),
        "{human_stdout}"
    );
    assert!(human_stdout.contains("Graph: current"), "{human_stdout}");
    let human_lines: Vec<_> = human_stdout.lines().collect();
    assert!(
        human_lines[0].contains(&format!("Function: {known_function} (Known)")),
        "{human_stdout}"
    );
    assert_eq!(human_lines[1], "Graph: current", "{human_stdout}");
    let row_lines = &human_lines[3..];
    assert_eq!(row_lines.len(), evidence.len(), "{human_stdout}");
    for (line, row) in row_lines.iter().zip(evidence) {
        assert_eq!(
            *line,
            format!(
                "{}  {}",
                row["test"].as_str().expect("test identity"),
                row["kind"].as_str().expect("kind")
            ),
            "human output follows the deterministic resolver order"
        );
    }
}

fn mcp_query(root: &std::path::Path, function: &str) -> Value {
    let mut server = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
        .arg("serve")
        .env("PHRONESIS_PROJECT_ROOT", root)
        .env("PHRONESIS_NO_AUTOPERSIST", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn MCP server");
    let mut stdin = server.stdin.take().expect("server stdin");
    let stdout = server.stdout.take().expect("server stdout");
    let mut lines = BufReader::new(stdout);

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "test-evidence-contract", "version": "0.1"}
            }
        })
    )
    .expect("send initialize");
    let mut line = String::new();
    lines
        .read_line(&mut line)
        .expect("read initialize response");
    let initialize: Value = serde_json::from_str(&line).expect("initialize JSON");
    assert!(initialize.get("error").is_none(), "{initialize}");

    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}})
    )
    .expect("send initialized notification");
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "get_test_evidence",
                "arguments": {"function": function}
            }
        })
    )
    .expect("call get_test_evidence");
    line.clear();
    lines.read_line(&mut line).expect("read MCP tool response");
    let response: Value = serde_json::from_str(&line).expect("MCP response JSON");
    assert!(response.get("error").is_none(), "{response}");
    let payload = response["result"]["structuredContent"].clone();
    let _ = server.kill();
    let _ = server.wait();
    payload
}

#[test]
fn human_status_keeps_stale_revision_and_hides_corruption_details() {
    let project = tempfile::tempdir().expect("project dir");
    std::fs::create_dir_all(project.path().join("src")).expect("create source dir");
    std::fs::write(
        project.path().join("src/lib.rs"),
        "pub fn known_function() {}\n",
    )
    .expect("write source");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(project.path())
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["init", "--quiet"]);
    git(&["config", "user.name", "Test Evidence"]);
    git(&["config", "user.email", "test-evidence@example.invalid"]);
    git(&["add", "src/lib.rs"]);
    git(&["commit", "--quiet", "-m", "fixture"]);
    phronesis_mcp::graph::sync::rebuild(project.path()).expect("build a fresh fixture graph");
    let graph =
        phronesis_mcp::graph::store::load(&phronesis_mcp::graph::store::graph_path(project.path()))
            .expect("load fixture graph");
    let function = graph
        .iter()
        .find(|edge| {
            edge.p == "defines_fn"
                && edge
                    .a
                    .get(1)
                    .is_some_and(|name| name.ends_with("known_function"))
        })
        .and_then(|edge| edge.a.get(1))
        .expect("known function identity");
    let stale_revision = "0".repeat(40);
    phronesis_mcp::coverage::store::write_store(
        project.path(),
        &[],
        &phronesis_mcp::coverage::CoverageIndex {
            format: phronesis_mcp::coverage::COVERAGE_FORMAT,
            revision: stale_revision.clone(),
            imported_at: 1,
            tool: "fixture".to_string(),
        },
    )
    .expect("write a valid but stale store");

    let stale = run(function, project.path(), project.path(), false);
    assert_eq!(stale.status.code(), Some(0), "{stale:?}");
    let stale_text = String::from_utf8_lossy(&stale.stdout);
    assert!(
        stale_text.contains(&format!("Coverage: stale {stale_revision}")),
        "stale output should preserve the revision: {stale_text}"
    );

    std::fs::write(
        project.path().join(".phronesis/coverage.jsonl"),
        "not valid coverage json\n",
    )
    .expect("damage records bytes");
    let corrupt = run(function, project.path(), project.path(), false);
    assert_eq!(corrupt.status.code(), Some(0), "{corrupt:?}");
    let corrupt_text = String::from_utf8_lossy(&corrupt.stdout);
    assert!(
        corrupt_text.contains("Coverage: corrupt"),
        "corrupt store status should be visible: {corrupt_text}"
    );
    assert!(
        corrupt_text.contains("coverage store failed validation"),
        "corrupt store should offer plain safe guidance: {corrupt_text}"
    );
    assert!(
        !corrupt_text.contains("digest_mismatch")
            && !corrupt_text.contains("not valid coverage json"),
        "internal corruption details should stay hidden: {corrupt_text}"
    );
}

#[test]
fn mcp_and_cli_return_the_same_untrusted_graph_report() {
    let project = tempfile::tempdir().expect("project dir");
    let caller = tempfile::tempdir().expect("caller dir");
    let function = "rust:demo::missing";
    let output = run(function, project.path(), caller.path(), true);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let cli: Value = serde_json::from_slice(&output.stdout).expect("CLI JSON report");
    assert_eq!(mcp_query(project.path(), function), cli);
}

#[test]
fn mcp_and_cli_match_for_a_known_function_with_direct_and_static_reach_rows() {
    let project = tempfile::tempdir().expect("project dir");
    let caller = tempfile::tempdir().expect("caller dir");
    std::fs::create_dir_all(project.path().join("src")).expect("create source dir");
    std::fs::write(
        project.path().join("src/lib.rs"),
        "pub fn known_function() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn exercises_known_function() {\n        super::known_function();\n    }\n}\n",
    )
    .expect("write source");
    phronesis_mcp::graph::sync::rebuild(project.path()).expect("build a fresh fixture graph");
    let graph =
        phronesis_mcp::graph::store::load(&phronesis_mcp::graph::store::graph_path(project.path()))
            .expect("load the generated fixture graph");
    let function = graph
        .iter()
        .find(|edge| {
            edge.p == "defines_fn"
                && edge
                    .a
                    .get(1)
                    .is_some_and(|name| name.ends_with("known_function"))
        })
        .and_then(|edge| edge.a.get(1))
        .expect("canonical identity for known_function");

    let output = run(function, project.path(), caller.path(), true);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let cli: Value = serde_json::from_slice(&output.stdout).expect("CLI JSON report");
    let rows = cli["evidence"].as_array().expect("evidence rows");
    let kinds: std::collections::BTreeSet<_> =
        rows.iter().filter_map(|row| row["kind"].as_str()).collect();
    assert!(kinds.contains("direct"), "{cli}");
    assert!(kinds.contains("static_reach"), "{cli}");
    assert_eq!(mcp_query(project.path(), function), cli);
}
