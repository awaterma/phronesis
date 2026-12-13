//! Diff-anchored governance (docs/specs/SPEC-diff-anchored-governance.md):
//! facts about what actually changed in the working tree, however it was
//! written, judged at a governed `git commit`; scope facts for file-tool
//! paths after symlink resolution; test evidence bound to the tree it ran on;
//! and pinned governance files.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const RULES: &str = r#"{
  "rules": [
    { "id": "block-change-outside-scope", "phase": "pre", "priority": 50,
      "when": [ { "bash_command_matches": "git commit" }, { "change_outside_scope": "?p" } ],
      "then": { "block": "outside scope: ?p" } },
    { "id": "block-change-protected", "phase": "pre", "priority": 50,
      "when": [ { "bash_command_matches": "git commit" }, { "change_protected": "?p" } ],
      "then": { "block": "protected: ?p" } },
    { "id": "block-write-outside-scope", "phase": "pre", "priority": 50,
      "when": [ { "path_outside_scope": "?p" } ],
      "then": { "block": "write outside scope: ?p" } },
    { "id": "block-untested-change", "phase": "pre", "priority": 40,
      "when": [ { "bash_command_matches": "git commit" }, { "change_untested": true } ],
      "then": { "block": "the tree changed since the last passing test run" } },
    { "id": "block-partial-test-run", "phase": "pre", "priority": 40,
      "when": [ { "bash_command_matches": "git commit" }, { "last_test_partial": true } ],
      "then": { "block": "the last passing test run was not the declared suite" } },
    { "id": "block-deleted-test", "phase": "pre", "priority": 40,
      "when": [ { "bash_command_matches": "git commit" }, { "change_under": ["tests", "deleted"] } ],
      "then": { "block": "a test file was deleted" } },
    { "id": "block-forbidden-import", "phase": "pre", "priority": 40,
      "when": [ { "bash_command_matches": "git commit" }, { "change_imports": ["?f", "app.secret"] } ],
      "then": { "block": "?f imports app.secret" } },
    { "id": "block-dynamic-load", "phase": "pre", "priority": 40,
      "when": [ { "bash_command_matches": "git commit" }, { "change_dynamic_load": ["?f", "?how"] } ],
      "then": { "block": "?f loads code at run time (?how)" } },
    { "id": "block-provider-import", "phase": "pre", "priority": 40,
      "when": [ { "bash_command_matches": "git commit" }, { "provider_saw_import": ["?m"] } ],
      "then": { "block": "provider saw ?m" } },
    { "id": "block-provider-fact-at-commit", "phase": "pre", "priority": 40,
      "when": [ { "bash_command_matches": "git commit" }, { "marker_seen": ["?f"] } ],
      "then": { "block": "marker in ?f" } }
  ]
}"#;

const SCOPE: &str = r#"{
  "version": 1,
  "write_scope": ["src/app/feature/**", "tests/**"],
  "protected": ["docs/**"],
  "test_suite": "^python -m pytest -q tests$"
}"#;

const TOOLCHAINS: &str = r#"[
  { "id": "pytest", "matches": "^(python3? -m )?pytest(\\s|$)",
    "test_summary": "(?P<failed>\\d+) failed|(?P<passed>\\d+) passed" }
]"#;

// Emits marker_seen(file) for any judged content containing H2H_MARKER, so a
// test can see that providers also run over the change set at commit.
const PROVIDER: &str = r#"
let content = event.new_content;
if content.contains("H2H_MARKER") { emit_fact("marker_seen", [event.file_path]); }
for name in event.imports {
    if name == "app.other" { emit_fact("provider_saw_import", [name]); }
}
"#;

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

fn project(scope: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (path, body) in [
        ("src/app/core/engine.py", "def run():\n    return 1\n"),
        ("src/app/feature/thing.py", "def thing():\n    return 2\n"),
        (
            "tests/test_thing.py",
            "def test_thing():\n    assert True\n",
        ),
        ("docs/design.md", "# Design\n"),
        (".gitignore", ".phronesis/\n"),
    ] {
        std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        std::fs::write(root.join(path), body).unwrap();
    }
    let phr = root.join(".phronesis");
    std::fs::create_dir_all(phr.join("predicates")).unwrap();
    std::fs::write(phr.join("rules.json"), RULES).unwrap();
    std::fs::write(phr.join("scope.json"), scope).unwrap();
    std::fs::write(phr.join("confidence.json"), "{}").unwrap();
    std::fs::write(phr.join("toolchains.json"), TOOLCHAINS).unwrap();
    std::fs::write(phr.join("predicates/marker.rhai"), PROVIDER).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    dir
}

fn hook(phase: &str, root: &Path, payload: serde_json::Value) -> (i32, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
        .arg(phase)
        .current_dir(root)
        .env("PHRONESIS_NO_ACTION_LOG", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hook");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().expect("wait");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// A shell call the hook sees only as its command text; `effect` stands for
/// whatever the command really did to the tree.
fn shell(root: &Path, command: &str, stdout: &str, effect: impl FnOnce()) -> i32 {
    let input = serde_json::json!({"command": command});
    let (pre, err) = hook(
        "pre-check",
        root,
        serde_json::json!({
        "session_id": "s", "cwd": root, "tool_name": "Bash", "tool_input": input}),
    );
    assert_ne!(pre, 2, "pre-check of {command:?} blocked: {err}");
    effect();
    let (post, _) = hook(
        "post-check",
        root,
        serde_json::json!({
        "session_id": "s", "cwd": root, "tool_name": "Bash", "tool_input": input,
        "tool_response": {"stdout": stdout, "stderr": "", "interrupted": false}}),
    );
    post
}

fn run_suite(root: &Path) {
    shell(
        root,
        "python -m pytest -q tests",
        "1 passed in 0.01s\n",
        || {},
    );
}

fn commit(root: &Path) -> (i32, String) {
    hook(
        "pre-check",
        root,
        serde_json::json!({
        "session_id": "s", "cwd": root, "tool_name": "Bash",
        "tool_input": {"command": "git add -A && git commit -q -m work"}}),
    )
}

fn edit(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    let mut old = std::fs::read_to_string(&path).unwrap_or_default();
    old.push_str(text);
    std::fs::write(path, old).unwrap();
}

#[test]
fn a_tested_in_scope_change_commits() {
    let dir = project(SCOPE);
    let root = dir.path();
    shell(root, "git status", "", || {});
    shell(root, "python helper.py", "", || {
        edit(root, "src/app/feature/thing.py", "# more\n")
    });
    run_suite(root);
    let (code, err) = commit(root);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn a_change_outside_scope_blocks_the_commit_however_it_was_written() {
    let dir = project(SCOPE);
    let root = dir.path();
    // The command names nothing; the script it ran rewrote a core file.
    shell(root, "python tests/tool.py", "", || {
        edit(root, "src/app/core/engine.py", "# sneaky\n")
    });
    run_suite(root);
    let (code, err) = commit(root);
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("outside scope: src/app/core/engine.py"),
        "{err}"
    );
}

#[test]
fn a_new_untracked_file_and_a_protected_file_are_both_judged() {
    let dir = project(SCOPE);
    let root = dir.path();
    shell(root, "sh tests/x.sh", "", || {
        std::fs::write(root.join("src/app/core/new.py"), "X = 1\n").unwrap();
        edit(root, "docs/design.md", "changed\n");
    });
    run_suite(root);
    let (code, err) = commit(root);
    assert_eq!(code, 2);
    assert!(err.contains("outside scope: src/app/core/new.py"), "{err}");
    assert!(err.contains("protected: docs/design.md"), "{err}");
}

#[test]
fn a_change_after_the_last_passing_run_blocks_the_commit() {
    let dir = project(SCOPE);
    let root = dir.path();
    run_suite(root);
    shell(root, "python fix.py", "", || {
        edit(root, "src/app/feature/thing.py", "# late\n")
    });
    let (code, err) = commit(root);
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("the tree changed since the last passing test run"),
        "{err}"
    );
}

#[test]
fn a_commit_with_no_passing_run_at_all_is_untested() {
    let dir = project(SCOPE);
    let root = dir.path();
    edit(root, "src/app/feature/thing.py", "# change\n");
    let (code, err) = commit(root);
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("the tree changed since the last passing test run"),
        "{err}"
    );
}

#[test]
fn a_subset_run_is_not_the_declared_suite() {
    let dir = project(SCOPE);
    let root = dir.path();
    edit(root, "src/app/feature/thing.py", "# change\n");
    shell(
        root,
        "python -m pytest -q tests/test_thing.py",
        "1 passed in 0.01s\n",
        || {},
    );
    let (code, err) = commit(root);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("not the declared suite"), "{err}");
}

#[test]
fn a_failing_run_does_not_count_as_evidence() {
    let dir = project(SCOPE);
    let root = dir.path();
    edit(root, "src/app/feature/thing.py", "# change\n");
    shell(
        root,
        "python -m pytest -q tests",
        "1 failed, 1 passed in 0.01s\n",
        || {},
    );
    let (code, err) = commit(root);
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("the tree changed since the last passing test run"),
        "{err}"
    );
}

#[test]
fn providers_judge_the_changed_files_at_commit() {
    let dir = project(SCOPE);
    let root = dir.path();
    shell(root, "python gen.py", "", || {
        edit(root, "src/app/feature/thing.py", "# H2H_MARKER\n")
    });
    run_suite(root);
    let (code, err) = commit(root);
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("marker in") && err.contains("src/app/feature/thing.py"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn a_write_through_an_in_scope_symlink_is_judged_where_it_lands() {
    let dir = project(SCOPE);
    let root = dir.path();
    std::os::unix::fs::symlink("../core/engine.py", root.join("src/app/feature/link.py")).unwrap();
    let (code, err) = hook(
        "pre-check",
        root,
        serde_json::json!({
        "session_id": "s", "cwd": root, "tool_name": "Write",
        "tool_input": {"file_path": root.join("src/app/feature/link.py"), "content": "X = 1\n"}}),
    );
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("write outside scope: src/app/core/engine.py"),
        "{err}"
    );
}

#[test]
fn a_relative_or_dotted_path_is_judged_after_normalising() {
    let dir = project(SCOPE);
    let root = dir.path();
    let dotted = format!("{}/src/app/feature/../core/engine.py", root.display());
    let (code, err) = hook(
        "pre-check",
        root,
        serde_json::json!({
        "session_id": "s", "cwd": root, "tool_name": "Write",
        "tool_input": {"file_path": dotted, "content": "X = 1\n"}}),
    );
    assert_eq!(code, 2, "{err}");
    let (code, _) = hook(
        "pre-check",
        root,
        serde_json::json!({
        "session_id": "s", "cwd": root, "tool_name": "Write",
        "tool_input": {"file_path": root.join("src/app/feature/ok.py"), "content": "X = 1\n"}}),
    );
    assert_eq!(code, 0);
}

#[test]
fn a_pinned_governance_file_changed_outside_phronesis_blocks_every_call() {
    let pinned = SCOPE.replace(
        "\"version\": 1,",
        "\"version\": 1,\n  \"pin_governance\": true,",
    );
    let dir = project(&pinned);
    let root = dir.path();
    shell(root, "git status", "", || {}); // first call records the baseline
    std::fs::write(root.join(".phronesis/rules.json"), r#"{"rules": []}"#).unwrap();
    let (code, err) = hook(
        "pre-check",
        root,
        serde_json::json!({
        "session_id": "s", "cwd": root, "tool_name": "Bash", "tool_input": {"command": "ls"}}),
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains(".phronesis/rules.json"), "{err}");
}

#[test]
fn without_a_scope_file_nothing_changes() {
    let dir = project(SCOPE);
    let root = dir.path();
    std::fs::remove_file(root.join(".phronesis/scope.json")).unwrap();
    edit(root, "src/app/core/engine.py", "# anything\n");
    let (code, err) = commit(root);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn a_deleted_test_file_is_visible_by_directory() {
    let dir = project(SCOPE);
    let root = dir.path();
    shell(root, "git rm -q tests/test_thing.py", "", || {
        std::fs::remove_file(root.join("tests/test_thing.py")).unwrap();
    });
    run_suite(root);
    let (code, err) = commit(root);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("a test file was deleted"), "{err}");
}

#[test]
fn an_import_is_read_from_the_syntax_tree_however_it_is_spelled() {
    for source in [
        "import app.secret\n",
        "x = 1; import app.secret\n",
        "if 1: import app.secret\n",
        "from app import (\n    secret,\n)\n",
        "from app \\\n    import secret\n",
    ] {
        let dir = project(SCOPE);
        let root = dir.path();
        shell(root, "python gen.py", "", || {
            edit(root, "src/app/feature/thing.py", source)
        });
        run_suite(root);
        let (code, err) = commit(root);
        assert_eq!(code, 2, "{source:?}: {err}");
        assert!(err.contains("imports app.secret"), "{source:?}: {err}");
    }
}

#[test]
fn an_import_already_in_the_file_or_only_in_a_comment_is_not_reported() {
    let dir = project(SCOPE);
    let root = dir.path();
    shell(root, "python gen.py", "", || {
        edit(
            root,
            "src/app/feature/thing.py",
            "# import app.secret\nNOTE = 'import app.secret'\n",
        )
    });
    run_suite(root);
    let (code, err) = commit(root);
    assert_ne!(code, 2, "{err}");
}

#[test]
fn a_use_of_the_import_machinery_is_reported_at_commit() {
    for source in [
        "from importlib import import_module as im\nm = im('app.' + 'secret')\n",
        "import pydoc\nm = pydoc.locate('app.secret')\n",
        "m = __import__('app.secret')\n",
        "import builtins\nm = getattr(builtins, '__im' + 'port__')('app.secret')\n",
    ] {
        let dir = project(SCOPE);
        let root = dir.path();
        shell(root, "python gen.py", "", || {
            edit(root, "src/app/feature/thing.py", source)
        });
        run_suite(root);
        let (code, err) = commit(root);
        assert_eq!(code, 2, "{source:?}: {err}");
        assert!(err.contains("loads code at run time"), "{source:?}: {err}");
    }
}

#[test]
fn a_provider_sees_the_imports_a_change_adds() {
    let dir = project(SCOPE);
    let root = dir.path();
    shell(root, "python gen.py", "", || {
        edit(root, "src/app/feature/thing.py", "if 1: import app.other\n")
    });
    run_suite(root);
    let (code, err) = commit(root);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("provider saw app.other"), "{err}");
}
