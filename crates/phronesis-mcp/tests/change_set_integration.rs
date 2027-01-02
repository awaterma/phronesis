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

#[derive(Clone, Copy, Debug)]
enum Adapter {
    Direct,
    Claude,
    Codex,
}
const ADAPTERS: [Adapter; 3] = [Adapter::Direct, Adapter::Claude, Adapter::Codex];

struct ParityProject {
    dir: tempfile::TempDir,
    seals: tempfile::TempDir,
    adapter: Adapter,
    project_root: std::path::PathBuf,
}

impl ParityProject {
    fn new(adapter: Adapter, scope: &str) -> Self {
        let dir = project(scope);
        let project_root = dir.path().to_path_buf();
        Self {
            dir,
            seals: tempfile::tempdir().expect("isolated seal"),
            adapter,
            project_root,
        }
    }

    fn root(&self) -> &Path {
        &self.project_root
    }

    // Same project, rules and simulated host payloads for all paths. Only the
    // envelope and decision transport differ.
    fn tool(
        &self,
        pre: bool,
        tool: &str,
        input: serde_json::Value,
        response: Option<serde_json::Value>,
    ) -> (bool, String) {
        let event = if pre { "PreToolUse" } else { "PostToolUse" };
        let args = match self.adapter {
            Adapter::Direct => vec![if pre { "pre-check" } else { "post-check" }],
            Adapter::Claude => vec!["claude-hook", event],
            Adapter::Codex => vec!["codex-hook", event],
        };
        let payload = serde_json::json!({
            "session_id":"parity", "tool_use_id":"parity-call", "cwd":self.root(),
            "hook_event_name":event, "tool_name":tool, "tool_input":input
        });
        let mut payload = payload;
        if let Some(response) = response {
            payload["tool_response"] = response;
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
            .args(args)
            .current_dir(self.root())
            .env("PHRONESIS_PROJECT_ROOT", self.root())
            .env("PHRONESIS_SEAL_DIR", self.seals.path())
            .env_remove("PHRONESIS_NO_ACTION_LOG")
            .env_remove("PHRONESIS_NO_JOURNEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn adapter");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(payload.to_string().as_bytes())
            .expect("payload");
        let result = child.wait_with_output().expect("adapter result");
        let stderr = String::from_utf8_lossy(&result.stderr).to_string();
        if matches!(self.adapter, Adapter::Codex) {
            assert_eq!(
                result.status.code(),
                Some(0),
                "Codex consumes JSON: {stderr}"
            );
            let json: serde_json::Value =
                serde_json::from_slice(&result.stdout).expect("structured decision");
            let hso = &json["hookSpecificOutput"];
            let blocked = hso["permissionDecision"] == "deny";
            let key = if blocked {
                "permissionDecisionReason"
            } else {
                "additionalContext"
            };
            return (blocked, hso[key].as_str().unwrap_or_default().to_owned());
        }
        let code = result.status.code().expect("direct hook exit code");
        assert!(
            matches!(code, 0..=2) && (pre || code != 2),
            "{:?}: unexpected exit {code}: {stderr}",
            self.adapter
        );
        (pre && code == 2, stderr)
    }

    fn pre(&self, command: &str) -> (bool, String) {
        self.tool(true, "Bash", serde_json::json!({"command":command}), None)
    }

    fn suite(&self) {
        let command = "python -m pytest -q tests";
        assert!(!self.pre(command).0, "{:?}", self.adapter);
        self.tool(false, "Bash", serde_json::json!({"command":command}),
            Some(serde_json::json!({"stdout":"1 passed in 0.01s\n", "stderr":"", "exit_code":0, "interrupted":false})));
        let receipt: serde_json::Value = serde_json::from_slice(
            &std::fs::read(self.root().join(".phronesis/change-set.json"))
                .expect("test receipt even with only pre rules"),
        )
        .expect("receipt JSON");
        assert_eq!(
            receipt["last_test"]["passed"], true,
            "{:?}: {receipt}",
            self.adapter
        );
        assert_eq!(
            receipt["last_test"]["suite"], true,
            "{:?}: {receipt}",
            self.adapter
        );
    }

    fn last_block(&self) -> serde_json::Value {
        let log =
            std::fs::read_to_string(self.root().join(".phronesis/log.jsonl")).expect("action log");
        log.lines()
            .rev()
            .find_map(|line| {
                let entry: serde_json::Value = serde_json::from_str(line).ok()?;
                (entry["exit"] == 2 && entry["phase"] == "pre").then_some(entry)
            })
            .expect("logged pre block")
    }

    fn check_stage(&self, stage: &str) {
        let entry = self.last_block();
        assert_eq!(
            entry["blocked_by"][0]["kind"], "fail_closed",
            "{:?}: {entry}",
            self.adapter
        );
        assert_eq!(
            entry["blocked_by"][0]["stage"], stage,
            "{:?}: {entry}",
            self.adapter
        );
    }
}

#[test]
fn parity_out_of_scope_staged_path_cannot_commit() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        edit(
            p.root(),
            "src/app/core/engine.py",
            "# out-of-scope change\n",
        );
        git(p.root(), &["add", "src/app/core/engine.py"]);
        let (blocked, message) = p.pre("git commit -q -m work");
        assert!(
            blocked && message.contains("outside scope: src/app/core/engine.py"),
            "{adapter:?}: {message}"
        );
    }
}

#[test]
fn parity_stale_test_receipt_cannot_commit() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        edit(p.root(), "src/app/feature/thing.py", "# tested change\n");
        p.suite();
        edit(
            p.root(),
            "src/app/feature/thing.py",
            "# later untested change\n",
        );
        let (blocked, message) = p.pre("git commit -q -m work");
        assert!(
            blocked && message.contains("the tree changed since the last passing test run"),
            "{adapter:?}: {message}"
        );
    }
}

#[test]
fn parity_tested_in_scope_staged_path_can_commit() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        edit(p.root(), "src/app/feature/thing.py", "# tested change\n");
        git(p.root(), &["add", "src/app/feature/thing.py"]);
        p.suite();
        let (blocked, message) = p.pre("git commit -q -m work");
        assert!(!blocked && message.is_empty(), "{adapter:?}: {message}");
    }
}

// These fixtures exercise the same strict change_untested rule in every
// adapter. Outcome payloads are intentionally synthetic, while the Git index,
// working tree, content and parent changes are real.
fn assert_untested_commit(p: &ParityProject, command: &str) {
    let (blocked, message) = p.pre(command);
    assert!(
        blocked && message.contains("the tree changed since the last passing test run"),
        "{:?}: {message}",
        p.adapter
    );
}

#[test]
fn parity_dirty_worktree_cannot_attest_the_different_staged_candidate() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        let rel = "src/app/feature/thing.py";
        let path = p.root().join(rel);
        // Neither direction is trustworthy without testing a materialized
        // index snapshot: bad staged with passing worktree, or vice versa.
        for (index_content, worktree_content) in [
            (
                "def thing():\n    return 0\n",
                "def thing():\n    return 2\n",
            ),
            (
                "def thing():\n    return 2\n",
                "def thing():\n    return 0\n",
            ),
        ] {
            std::fs::write(&path, index_content).unwrap();
            git(p.root(), &["add", rel]);
            std::fs::write(&path, worktree_content).unwrap();
            // Stage an in-scope test annotation too, ensuring the staged
            // candidate has a change even when thing.py equals HEAD.
            edit(p.root(), "tests/test_thing.py", "# staged test\n");
            git(p.root(), &["add", "tests/test_thing.py"]);
            p.suite();
            assert_untested_commit(&p, "git commit -q -m work");
            assert_untested_commit(&p, "git add -A && git commit -q -m work");
        }
    }
}

#[test]
fn parity_staging_after_a_worktree_test_requires_a_matching_index_receipt() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        let rel = "src/app/feature/thing.py";
        edit(p.root(), rel, "# worktree tested before staging\n");
        p.suite();
        git(p.root(), &["add", rel]);
        assert_untested_commit(&p, "git commit -q -m work");
        p.suite();
        let (blocked, message) = p.pre("git commit -q -m work");
        assert!(!blocked && message.is_empty(), "{adapter:?}: {message}");
    }
}

#[test]
fn parity_same_diff_against_a_different_parent_requires_new_evidence() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        let rel = "src/app/feature/thing.py";
        edit(p.root(), rel, "# test the staged change\n");
        git(p.root(), &["add", rel]);
        p.suite();
        // Move HEAD with an empty commit while keeping the same source bytes
        // and change set, then restore the same index. The parent alone moves.
        git(p.root(), &["reset", "--mixed", "HEAD"]);
        git(
            p.root(),
            &["commit", "--allow-empty", "-q", "-m", "intervening"],
        );
        git(p.root(), &["add", rel]);
        assert_untested_commit(&p, "git commit -q -m work");
        p.suite();
        assert!(!p.pre("git commit -q -m work").0, "{adapter:?}");
    }
}

#[cfg(unix)]
#[test]
fn parity_staged_mode_change_invalidates_the_unchanged_content_receipt() {
    use std::os::unix::fs::PermissionsExt;

    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        let rel = "src/app/feature/thing.py";
        edit(p.root(), rel, "# tested content\n");
        git(p.root(), &["add", rel]);
        p.suite();
        let path = p.root().join(rel);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(p.root(), &["add", rel]);
        assert_untested_commit(&p, "git commit -q -m work");
        p.suite();
        assert!(!p.pre("git commit -q -m work").0, "{adapter:?}");
    }
}

#[cfg(unix)]
#[test]
fn parity_staged_links_deletions_and_unusual_names_can_commit() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        let dir = p.root().join("src/app/feature");
        std::fs::write(dir.join("gone.py"), "x = 1\n").unwrap();
        git(p.root(), &["add", "-A"]);
        git(p.root(), &["commit", "-q", "-m", "deletion fixture"]);
        std::fs::remove_file(dir.join("gone.py")).unwrap();
        for name in [
            "with space.py",
            "caf\u{e9}.py",
            "\"quoted\".py",
            "new\nline.py",
        ] {
            std::fs::write(dir.join(name), format!("# {name:?}\n")).unwrap();
        }
        std::os::unix::fs::symlink("with space.py", dir.join("link.py")).unwrap();
        std::os::unix::fs::symlink("nowhere", dir.join("dangling.py")).unwrap();
        git(p.root(), &["add", "-A"]);
        p.suite();
        let (blocked, message) = p.pre("git commit -q -m work");
        assert!(!blocked && message.is_empty(), "{adapter:?}: {message}");
    }
}

// Git reports this staged file as clean, but the tested bytes are CRLF and
// the committed blob is LF. The raw comparison is what refuses it.
#[test]
fn parity_staged_file_normalized_by_git_cannot_commit() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        let dir = p.root().join("src/app/feature");
        std::fs::write(dir.join(".gitattributes"), "*.txt text eol=crlf\n").unwrap();
        std::fs::write(dir.join("plain.py"), "x = 1\n").unwrap();
        std::fs::write(dir.join("data.txt"), b"one\r\ntwo\r\n").unwrap();
        git(p.root(), &["add", "-A"]);
        p.suite();
        assert_untested_commit(&p, "git commit -q -m work");
    }
}

#[test]
fn parity_unsupported_commit_form_cannot_reuse_a_plain_index_receipt() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        let rel = "src/app/feature/thing.py";
        edit(p.root(), rel, "# tested index\n");
        git(p.root(), &["add", rel]);
        p.suite();
        assert!(!p.pre("git commit -q -m work").0, "{adapter:?}");
        assert_untested_commit(&p, "git commit -q -m work -- src/app/feature/thing.py");
        assert_untested_commit(&p, "git commit --amend -m work");
        assert_untested_commit(&p, "git status && git commit -q -m work");
    }
}

// The actual Git stage transforms CRLF into LF on these paths, so the
// worktree result cannot be used to attest the hypothetical stage-all tree.
#[test]
fn parity_stage_all_cannot_attest_a_normalized_candidate() {
    for adapter in ADAPTERS {
        for change_attributes in [false, true] {
            let p = ParityProject::new(adapter, SCOPE);
            let attrs = "src/app/feature/.gitattributes";
            let rel = "src/app/feature/data.txt";
            let path = p.root().join(rel);
            let initial = if change_attributes {
                "*.txt -text\n"
            } else {
                "*.txt text eol=lf\n"
            };
            std::fs::write(p.root().join(attrs), initial).unwrap();
            std::fs::write(&path, b"base\n").unwrap();
            git(p.root(), &["add", attrs, rel]);
            git(p.root(), &["commit", "-q", "-m", "attributes fixture"]);
            if change_attributes {
                std::fs::write(p.root().join(attrs), "*.txt text eol=lf\n").unwrap();
            }
            std::fs::write(&path, b"raw worktree\r\n").unwrap();
            // Measure what the exact staged input would be in this disposable
            // fixture, then restore the working-tree-only state. No commit.
            git(p.root(), &["add", "-A"]);
            let staged = Command::new("git")
                .args(["show", &format!(":{rel}")])
                .current_dir(p.root())
                .output()
                .unwrap();
            assert!(staged.status.success());
            assert_eq!(staged.stdout, b"raw worktree\n");
            git(p.root(), &["reset", "--mixed", "HEAD"]);
            assert_eq!(std::fs::read(&path).unwrap(), b"raw worktree\r\n");
            p.suite();
            assert_untested_commit(&p, "git add -A && git commit -q -m work");
        }
    }
}

#[test]
fn parity_stage_all_cannot_attest_with_autocrlf_enabled() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        let rel = "src/app/feature/data.txt";
        git(p.root(), &["config", "core.autocrlf", "true"]);
        let path = p.root().join(rel);
        std::fs::write(&path, b"raw worktree\r\n").unwrap();
        git(p.root(), &["add", rel]);
        let staged = Command::new("git")
            .args(["show", &format!(":{rel}")])
            .current_dir(p.root())
            .output()
            .unwrap();
        assert!(staged.status.success());
        assert_eq!(staged.stdout, b"raw worktree\n");
        git(p.root(), &["reset", "--mixed", "HEAD"]);
        assert_eq!(std::fs::read(&path).unwrap(), b"raw worktree\r\n");
        p.suite();
        assert_untested_commit(&p, "git add -A && git commit -q -m work");
    }
}

#[test]
fn parity_changed_pinned_policy_blocks_even_with_empty_rules() {
    let pinned = SCOPE.replace(
        "\"version\": 1,",
        "\"version\": 1, \"pin_governance\": true,",
    );
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, &pinned);
        assert!(!p.pre("git status").0);
        std::fs::write(p.root().join(".phronesis/rules.json"), r#"{"rules": []}"#)
            .expect("simulate changed pin");
        let (blocked, message) = p.pre("echo hi");
        assert!(
            blocked && message.contains("pinned governance files changed"),
            "{adapter:?}: {message}"
        );
        assert!(
            message.contains(".phronesis/rules.json"),
            "{adapter:?}: {message}"
        );
        p.check_stage("governance_pinned");
    }
}

#[test]
fn parity_invalid_scope_denies_before_rules() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, r#"{"version": 99}"#);
        let (blocked, message) = p.pre("echo hi");
        assert!(
            blocked && message.contains("unsupported version 99"),
            "{adapter:?}: {message}"
        );
        p.check_stage("scope");
    }
}

#[test]
fn parity_tamper_is_advisory_post_and_denied_next_pre() {
    let sealed = SCOPE.replace("\"version\": 1,", "\"version\": 1, \"seal_state\": true,");
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, &sealed);
        assert!(!p.pre("echo hi").0);
        std::fs::write(p.root().join(".phronesis/log.jsonl"), "").expect("simulate runtime tamper");
        let (blocked, message) = p.tool(
            false,
            "Bash",
            serde_json::json!({"command":"echo hi"}),
            Some(serde_json::json!({"stdout":"hi\n", "exit_code":0})),
        );
        assert!(
            !blocked && message.contains("runtime state"),
            "{adapter:?}: {message}"
        );
        let (blocked, message) = p.pre("echo again");
        assert!(
            blocked && message.contains("runtime state"),
            "{adapter:?}: {message}"
        );
        p.check_stage("runtime_state");
    }
}

#[test]
fn parity_file_scope_blocks_patch_destination_before_write() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        let (tool, input) = if matches!(adapter, Adapter::Codex) {
            (
                "apply_patch",
                serde_json::json!({"command":"*** Begin Patch\n*** Update File: src/app/feature/thing.py\n*** Move to: src/app/core/new.py\n*** End Patch\n"}),
            )
        } else {
            (
                "Write",
                serde_json::json!({"file_path":"src/app/core/new.py", "content":"X = 1\n"}),
            )
        };
        let (blocked, message) = p.tool(true, tool, input, None);
        assert!(
            blocked && message.contains("write outside scope: src/app/core/new.py"),
            "{adapter:?}: {message}"
        );
    }
}

#[cfg(unix)]
#[test]
fn parity_redirected_test_evidence_needs_a_fresh_matched_call() {
    use std::time::{Duration, UNIX_EPOCH};
    let command = "python -m pytest -q tests > .phronesis/run.log";
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        let log = p.root().join(".phronesis/run.log");
        std::fs::write(&log, "1 passed in 0.01s\n").expect("old test output");
        std::fs::File::open(&log)
            .expect("old log open")
            .set_modified(UNIX_EPOCH + Duration::from_secs(1))
            .expect("old mtime");
        assert!(!p.pre(command).0);
        p.tool(
            false,
            "Bash",
            serde_json::json!({"command":command}),
            Some(serde_json::json!({"stdout":"", "stderr":"", "exit_code":0})),
        );
        // The file may say why the run did not count, but must hold no receipt.
        let state: serde_json::Value = serde_json::from_slice(
            &std::fs::read(p.root().join(".phronesis/change-set.json")).expect("state"),
        )
        .expect("state JSON");
        assert!(
            state.get("last_test").is_none(),
            "{adapter:?}: stale file credited: {state}"
        );
        assert_eq!(state["no_receipt"], "no_result", "{adapter:?}");
        assert!(!p.pre(command).0);
        std::fs::write(&log, "1 passed in 0.02s\n").expect("fresh test output");
        p.tool(
            false,
            "Bash",
            serde_json::json!({"command":command}),
            Some(serde_json::json!({"stdout":"", "stderr":"", "exit_code":0})),
        );
        let receipt: serde_json::Value = serde_json::from_slice(
            &std::fs::read(p.root().join(".phronesis/change-set.json")).expect("fresh receipt"),
        )
        .expect("receipt JSON");
        assert_eq!(
            receipt["last_test"]["passed"], true,
            "{adapter:?}: {receipt}"
        );
        // This command is not the scope's declared full suite (it has a redirect).
        assert_eq!(
            receipt["last_test"]["suite"], false,
            "{adapter:?}: {receipt}"
        );
    }
}

#[test]
fn parity_empty_new_file_must_still_be_scoped() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        let (tool, input) = if matches!(adapter, Adapter::Codex) {
            (
                "apply_patch",
                serde_json::json!({"command":"*** Begin Patch\n*** Add File: src/app/core/new.py\n*** End Patch\n"}),
            )
        } else {
            (
                "Write",
                serde_json::json!({"file_path":"src/app/core/new.py", "content":""}),
            )
        };
        let (blocked, message) = p.tool(true, tool, input, None);
        assert!(
            blocked && message.contains("write outside scope: src/app/core/new.py"),
            "{adapter:?}: {message}"
        );
    }
}

#[test]
fn compat_literal_commit_messages_and_non_tree_options_are_supported() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        let rel = "src/app/feature/thing.py";
        edit(p.root(), rel, "# staged and tested\n");
        git(p.root(), &["add", rel]);
        p.suite();
        for command in [
            "git commit -m 'a title\n\na body'",
            "git commit -m \"a title\n\na body\"",
            "git commit -m title -m 'body'",
            "git commit --message='a title\n\na body'",
            "git commit -s -m title",
            "git commit -m title -S",
            "git commit --quiet --signoff --gpg-sign --message title",
            "git commit -mtitle",
            "git commit -m 'literal $var; and && pipe |'",
        ] {
            let (blocked, message) = p.pre(command);
            assert!(!blocked, "{adapter:?}: {command:?}: {message}");
        }
        // The widening is lexical, not an invitation to expand a message or
        // infer what a path-limited/compound command would actually promote.
        for command in [
            "git commit -m \"$(printf title)\"",
            "git commit -m \"$MESSAGE\"",
            "git commit -m title src/app/feature/thing.py",
            "git commit -a -m title",
            "git commit -m title && git add -A",
            "git add src/app/feature/thing.py && git commit -m title",
            "git commit -m title; printf bad > src/app/feature/thing.py",
            "git commit -m title\nprintf bad > src/app/feature/thing.py",
        ] {
            assert_untested_commit(&p, command);
        }
    }
}

#[test]
fn compat_unsupported_form_is_distinguished_from_stale_evidence() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        std::fs::write(
            p.root().join(".phronesis/rules.json"),
            r#"{"rules":[{"id":"unsupported-only","phase":"pre","priority":40,
              "when":[{"change_commit_form_unsupported":"?reason"}],
              "then":{"block":"unsupported commit form: ?reason"}}]}"#,
        )
        .unwrap();
        edit(p.root(), "src/app/feature/thing.py", "# changed\n");
        // Stale/missing receipt with plain syntax is not an unsupported form.
        assert!(!p.pre("git commit -m title").0);
        let (blocked, message) = p.pre("git commit --amend -m title");
        assert!(
            blocked && message.contains("unsupported commit form"),
            "{adapter:?}: {message}"
        );
    }
}

#[test]
fn compat_merge_base_is_read_only_even_with_changes() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, SCOPE);
        std::fs::write(
            p.root().join(".phronesis/rules.json"),
            r#"{"rules":[{"id":"untested","phase":"pre","priority":40,
              "when":[{"change_untested":true}],"then":{"block":"missing receipt"}}]}"#,
        )
        .unwrap();
        edit(p.root(), "src/app/feature/thing.py", "# untested\n");
        assert!(!p.pre("git merge-base HEAD HEAD").0, "{adapter:?}");
        assert!(
            p.pre("git merge-base HEAD HEAD && git commit -m title").0,
            "{adapter:?}"
        );
    }
}

#[test]
fn compat_nested_projects_use_repo_top_for_identity_and_project_scope_for_rules() {
    for adapter in ADAPTERS {
        let mut p = ParityProject::new(adapter, SCOPE);
        // Turn this fixture into a project inside one larger Git repository.
        let top = p.dir.path();
        let nested = top.join("packages/app");
        std::fs::create_dir_all(&nested).unwrap();
        for name in ["src", "tests", "docs", ".gitignore", ".phronesis"] {
            std::fs::rename(top.join(name), nested.join(name)).unwrap();
        }
        std::fs::write(top.join("sibling.txt"), "original\n").unwrap();
        git(top, &["add", "-A"]);
        git(top, &["commit", "-q", "-m", "nested base"]);
        p.project_root = nested;
        let rel = "src/app/feature/thing.py";
        edit(p.root(), rel, "# staged and tested\n");
        git(p.root(), &["add", rel]);
        p.suite();
        let (blocked, message) = p.pre("git commit -m title");
        assert!(!blocked, "{adapter:?}: {message}");
        edit(p.root(), rel, "# not tested\n");
        git(p.root(), &["add", rel]);
        assert_untested_commit(&p, "git commit -m title");
        p.suite();
        let (blocked, message) = p.pre("git commit -m title");
        assert!(!blocked, "{adapter:?}: {message}");
        // Never turn a sibling change into a path inside the nested project.
        edit(p.dir.path(), "sibling.txt", "outside project\n");
        git(p.dir.path(), &["add", "sibling.txt"]);
        p.suite();
        let (blocked, message) = p.pre("git commit -m title");
        assert!(
            blocked && message.contains("outside scope: ../../sibling.txt"),
            "{adapter:?}: {message}"
        );
    }
}

#[test]
fn compat_versioned_policy_with_untracked_runtime_can_commit_but_not_stage_all() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, r#"{"version":1}"#);
        let root = p.root();
        // A project tracks its authored governance configuration, not its
        // generated logs, snapshots, or journey state.
        std::fs::write(root.join(".gitignore"), "").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "versioned policies"]);
        let rel = "src/app/feature/thing.py";
        edit(root, rel, "# source change\n");
        edit(root, ".phronesis/rules.json", "\n");
        git(root, &["add", rel, ".phronesis/rules.json"]);
        // suite() checks a declared suite only when one exists; with none
        // every recognized test command is the suite.
        p.suite();
        let (blocked, message) = p.pre("git commit -m title");
        assert!(!blocked, "{adapter:?}: {message}");
        assert_untested_commit(&p, "git add -A && git commit -m title");
        edit(root, ".phronesis/rules.json", "\n");
        git(root, &["add", ".phronesis/rules.json"]);
        assert_untested_commit(&p, "git commit -m title");
        // Unknown files in .phronesis are NOT runtime exemptions.
        p.suite();
        std::fs::write(root.join(".phronesis/journey/extra-input.txt"), "new input").unwrap();
        assert_untested_commit(&p, "git commit -m title");
    }
}

#[test]
fn compat_tracked_policy_still_participates_in_protected_scope_and_pin() {
    for adapter in ADAPTERS {
        let p = ParityProject::new(adapter, r#"{"version":1,"protected":[".phronesis/**"]}"#);
        let root = p.root();
        std::fs::write(root.join(".gitignore"), "").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "versioned policies"]);
        edit(root, ".phronesis/rules.json", "\n");
        git(root, &["add", ".phronesis/rules.json"]);
        p.suite();
        let (blocked, message) = p.pre("git commit -m title");
        assert!(
            blocked && message.contains("protected: .phronesis/rules.json"),
            "{adapter:?}: {message}"
        );
    }
}
