//! The reviewed repository presets remind agents to run the
//! `maintain-phronesis-docs` skill before opening a pull request. The hook sees
//! shell commands, not skill invocations, so the evidence is the skill's final
//! step: `scripts/check-docs.sh`.
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const REMINDER: &str = "Run the maintain-phronesis-docs skill";
const CHECK: &str = "scripts/check-docs.sh --source-only --strict";
const CREATE: &str = "gh pr create --title x --body y";

fn project() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let ph = root.path().join(".phronesis");
    std::fs::create_dir_all(ph.join("journey")).unwrap();
    std::fs::write(
        ph.join("rules.json"),
        include_str!("../../../config/phronesis/rules.json"),
    )
    .unwrap();
    std::fs::write(
        ph.join("journey.json"),
        include_str!("../../../config/phronesis/journey.json"),
    )
    .unwrap();
    session(root.path(), "one");
    root
}

fn session(root: &Path, id: &str) {
    std::fs::write(root.join(".phronesis/journey/session"), id).unwrap();
}

fn hook(root: &Path, phase: &str, command: &str) -> Output {
    let payload = serde_json::json!({
        "tool_name": "Bash",
        "tool_input": { "command": command },
        "tool_response": { "stdout": "", "stderr": "" }
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
        .arg(phase)
        .current_dir(root)
        .env("PHRONESIS_PROJECT_ROOT", root)
        .env_remove("PHRONESIS_NO_JOURNEY")
        .env_remove("PHRONESIS_NO_ACTION_LOG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

/// Number of reminders the pre-hook prints; also pins "warns, never blocks".
fn reminders(root: &Path, command: &str) -> usize {
    let out = hook(root, "pre-check", command);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let count = stderr.matches(REMINDER).count();
    assert_eq!(
        out.status.code(),
        Some(i32::from(count > 0)),
        "{command}: {stderr}"
    );
    count
}

fn completed(root: &Path, command: &str) {
    let out = hook(root, "post-check", command);
    assert!(
        out.status.success(),
        "{command}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn opening_a_pr_without_the_docs_check_warns_once() {
    let root = project();
    for command in [
        CREATE,
        "git push -u origin topic && gh pr create --fill",
        "URL=$(gh pr create --fill)",
        "GH_TOKEN=x gh pr new --fill",
        "gh api repos/o/r/pulls -f title=x -f head=b -f base=main",
        "gh api -X POST \"repos/o/r/pulls\" --input pr.json",
    ] {
        assert_eq!(reminders(root.path(), command), 1, "{command}");
    }
}

#[test]
fn commands_that_do_not_open_a_pr_are_silent() {
    let root = project();
    for command in [
        "gh pr view 208",
        "gh api repos/o/r/pulls",
        "gh api 'repos/o/r/pulls?state=open'",
        "gh api -X PATCH repos/o/r/pulls/208 -f title=x",
        "gh api -X POST repos/o/r/pulls/208/comments -f body=x",
        "grep -rn 'gh pr create' docs",
        "git commit -F - <<'EOF'\ngh pr create is now governed\nEOF",
    ] {
        assert_eq!(reminders(root.path(), command), 0, "{command}");
    }
}

#[test]
fn docs_check_in_the_session_satisfies_the_reminder() {
    for check in [
        CHECK,
        "bash scripts/check-docs.sh --source-only",
        "cd /repo && LC_ALL=C.UTF-8 ./scripts/check-docs.sh --strict",
    ] {
        let root = project();
        completed(root.path(), check);
        assert_eq!(reminders(root.path(), CREATE), 0, "{check}");
    }
}

#[test]
fn reading_the_checker_is_not_running_it() {
    let root = project();
    completed(root.path(), "cat scripts/check-docs.sh");
    assert_eq!(reminders(root.path(), CREATE), 1);
}

#[test]
fn each_pr_needs_its_own_docs_check() {
    let root = project();
    completed(root.path(), CHECK);
    completed(root.path(), CREATE);
    assert_eq!(reminders(root.path(), CREATE), 1);
    completed(root.path(), CHECK);
    assert_eq!(reminders(root.path(), CREATE), 0);
}

#[test]
fn a_docs_check_from_an_earlier_session_does_not_count() {
    let root = project();
    completed(root.path(), CHECK);
    completed(root.path(), CREATE);
    session(root.path(), "two");
    assert_eq!(reminders(root.path(), CREATE), 1);
}

/// Runs one Codex hook event and reports whether it printed the reminder.
fn codex_reminds(root: &Path, event: &str, command: &str) -> bool {
    let payload = serde_json::json!({
        "hook_event_name": event,
        "session_id": "codex",
        "tool_name": "Bash",
        "tool_input": { "command": command },
        "tool_response": "ok"
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
        .args(["codex-hook", event])
        .current_dir(root)
        .env("PHRONESIS_PROJECT_ROOT", root)
        .env_remove("PHRONESIS_NO_JOURNEY")
        .env_remove("PHRONESIS_NO_ACTION_LOG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!stdout.contains("deny"), "advisory only: {stdout}");
    stdout.contains(REMINDER)
}

#[test]
fn codex_docs_check_satisfies_the_reminder() {
    let root = project();
    assert!(codex_reminds(root.path(), "PreToolUse", CREATE));
    codex_reminds(root.path(), "PostToolUse", CHECK);
    assert!(!codex_reminds(root.path(), "PreToolUse", CREATE));
    codex_reminds(root.path(), "PostToolUse", CREATE);
    assert!(codex_reminds(root.path(), "PreToolUse", CREATE));
}
