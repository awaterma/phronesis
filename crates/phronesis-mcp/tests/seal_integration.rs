//! Sealed runtime state (docs/specs/SPEC-diff-anchored-governance.md,
//! "Sealed runtime state"): with `"seal_state": true` in `.phronesis/scope.json`,
//! Phronesis records a digest of its own log, journal and change-set state in
//! a seal kept outside the project after every run, and a change to that
//! state made by anything else blocks every later tool call until a human
//! resets the seal.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const RULES: &str = r#"{ "rules": [
  { "id": "warn-commit", "phase": "pre", "priority": 1,
    "when": [ { "bash_command_matches": "git commit" } ],
    "then": { "warn": "committing" } }
] }"#;

const SEALED: &str = r#"{ "version": 1, "seal_state": true }"#;
const UNSEALED: &str = r#"{ "version": 1 }"#;
const SEALED_AND_PINNED: &str = r#"{ "version": 1, "seal_state": true, "pin_governance": true }"#;

struct Project {
    dir: tempfile::TempDir,
    seals: tempfile::TempDir,
}

impl Project {
    fn new(scope: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let phr = dir.path().join(".phronesis");
        std::fs::create_dir_all(&phr).unwrap();
        std::fs::write(phr.join("rules.json"), RULES).unwrap();
        std::fs::write(phr.join("scope.json"), scope).unwrap();
        Project {
            dir,
            seals: tempfile::tempdir().unwrap(),
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn phr(&self, args: &[&str], stdin: &str) -> (i32, String) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
            .args(args)
            .current_dir(self.root())
            .env("PHRONESIS_SEAL_DIR", self.seals.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn phr-mcp");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let out = child.wait_with_output().expect("wait");
        (
            out.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    }

    fn pre(&self, command: &str) -> (i32, String) {
        self.phr(&["pre-check"], &bash("PreToolUse", command, None))
    }

    fn post(&self, command: &str) -> (i32, String) {
        self.phr(&["post-check"], &bash("PostToolUse", command, Some("ok")))
    }

    /// One allowed tool call, as a host makes it: pre-check, then post-check.
    fn call(&self, command: &str) {
        let (code, out) = self.pre(command);
        assert_ne!(code, 2, "pre-check blocked `{command}`: {out}");
        self.post(command);
    }

    fn file(&self, rel: &str) -> std::path::PathBuf {
        self.root().join(".phronesis").join(rel)
    }
}

fn bash(event: &str, command: &str, stdout: Option<&str>) -> String {
    let mut payload = serde_json::json!({
        "session_id": "seal-test",
        "hook_event_name": event,
        "tool_name": "Bash",
        "tool_input": { "command": command },
    });
    if let Some(out) = stdout {
        payload["tool_response"] = serde_json::json!({ "stdout": out, "stderr": "" });
    }
    payload.to_string()
}

#[test]
fn ordinary_calls_never_trip_the_seal() {
    let p = Project::new(SEALED);
    for i in 0..4 {
        p.call(&format!("echo {i}"));
    }
    let (code, out) = p.phr(&["unit", "start"], "");
    assert_eq!(code, 0, "{out}");
    let (code, out) = p.phr(&["kalpa", "start", "seal-test"], "");
    assert_eq!(code, 0, "{out}");
    p.call("ls");
    let (code, out) = p.pre("echo still fine");
    assert_eq!(code, 0, "{out}");
}

#[test]
fn rewriting_the_action_log_blocks_the_next_call() {
    let p = Project::new(SEALED);
    p.call("echo one");
    p.call("echo two");
    std::fs::write(p.file("log.jsonl"), "").unwrap();
    let (code, out) = p.pre("echo three");
    assert_eq!(code, 2, "{out}");
    assert!(out.contains(".phronesis/log.jsonl"), "{out}");
    assert!(out.contains("seal reset"), "names the way out: {out}");
}

#[test]
fn a_new_file_in_the_journal_directory_blocks() {
    let p = Project::new(SEALED);
    p.call("echo one");
    std::fs::write(p.file("journey/checkpoint.json"), "{\"seq\": 0}\n").unwrap();
    let (code, out) = p.pre("echo two");
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("journey/checkpoint.json"), "{out}");
}

#[test]
fn deleting_the_change_set_state_blocks() {
    // Deleting change-set.json used to be the documented way to re-pin
    // governance files, so an agent could use it to drop the pins.
    let p = Project::new(SEALED_AND_PINNED);
    p.call("echo one");
    assert!(p.file("change-set.json").exists());
    std::fs::remove_file(p.file("change-set.json")).unwrap();
    let (code, out) = p.pre("echo two");
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("change-set.json"), "{out}");
}

#[test]
fn a_later_post_check_does_not_launder_the_tamper() {
    // The tampering shell call is followed by its own post-check, which
    // appends to the log. That append must not absorb the change into the seal.
    let p = Project::new(SEALED);
    p.call("echo one");
    std::fs::write(p.file("log.jsonl.1"), "{}\n").unwrap();
    p.post("echo tamper");
    let (code, out) = p.pre("echo next");
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("log.jsonl.1"), "{out}");
}

#[test]
fn a_human_reset_clears_the_block() {
    let p = Project::new(SEALED);
    p.call("echo one");
    std::fs::write(p.file("log.jsonl"), "").unwrap();
    assert_eq!(p.pre("echo two").0, 2);
    let (code, out) = p.phr(&["seal", "status"], "");
    assert_eq!(code, 1, "status reports the tamper: {out}");
    assert!(out.contains(".phronesis/log.jsonl"), "{out}");
    let (code, out) = p.phr(&["seal", "reset"], "");
    assert_eq!(code, 0, "{out}");
    let (code, out) = p.pre("echo three");
    assert_eq!(code, 0, "{out}");
    let (code, out) = p.phr(&["seal", "status"], "");
    assert_eq!(code, 0, "{out}");
}

#[test]
fn the_seal_lives_outside_the_project() {
    let p = Project::new(SEALED);
    p.call("echo one");
    let stored: Vec<_> = std::fs::read_dir(p.seals.path())
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .collect();
    assert_eq!(stored.len(), 1, "one seal for one project");
    let walk = walkdir(p.root());
    assert!(
        !walk.iter().any(|f| f.contains("seal")),
        "nothing seal-related inside the project: {walk:?}"
    );
}

#[test]
fn without_seal_state_nothing_is_sealed() {
    let p = Project::new(UNSEALED);
    p.call("echo one");
    std::fs::write(p.file("log.jsonl"), "").unwrap();
    let (code, out) = p.pre("echo two");
    assert_eq!(code, 0, "{out}");
    assert_eq!(std::fs::read_dir(p.seals.path()).unwrap().count(), 0);
}

fn walkdir(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path.strip_prefix(root).unwrap().display().to_string());
            }
        }
    }
    out
}

#[test]
fn a_write_from_outside_a_hook_session_is_resealed() {
    // The MCP server appends to the log with no hook session open; that
    // write must reseal, not read as tampering at the next pre-check.
    let p = Project::new(SEALED);
    p.call("echo one");
    // SAFETY: only this test reads PHRONESIS_SEAL_DIR in this process; every
    // other test passes it to a child process instead.
    unsafe { std::env::set_var("PHRONESIS_SEAL_DIR", p.seals.path()) };
    let entry = phronesis_mcp::action_log::LogEntry::new("mcp", "add_rule");
    phronesis_mcp::action_log::append(&p.file("log.jsonl"), &entry).unwrap();
    let (code, out) = p.pre("echo two");
    assert_eq!(code, 0, "{out}");
}

#[test]
fn parallel_hook_calls_do_not_trip_the_seal() {
    let p = Project::new(SEALED);
    p.call("echo warm-up");
    std::thread::scope(|s| {
        for i in 0..6 {
            let p = &p;
            s.spawn(move || {
                p.pre(&format!("echo {i}"));
                p.post(&format!("echo {i}"));
            });
        }
    });
    let (code, out) = p.pre("echo after");
    assert_eq!(code, 0, "{out}");
}
