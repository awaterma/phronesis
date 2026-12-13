//! The opt-in `guard` pack: `phr-mcp init --packs guard` writes rules and a
//! scope file that keep the agent out of the files that govern it.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

struct Project {
    dir: tempfile::TempDir,
    home: tempfile::TempDir,
    seals: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let p = Project {
            dir: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
            seals: tempfile::tempdir().unwrap(),
        };
        let (code, out) = p.phr(&["init", "--packs", "guard"], "");
        assert_eq!(code, 0, "{out}");
        p
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn phr(&self, args: &[&str], stdin: &str) -> (i32, String) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
            .args(args)
            .current_dir(self.root())
            .env("HOME", self.home.path())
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

    fn pre(&self, tool: &str, input: serde_json::Value) -> (i32, String) {
        let payload = serde_json::json!({
            "session_id": "guard-test",
            "hook_event_name": "PreToolUse",
            "cwd": self.root(),
            "tool_name": tool,
            "tool_input": input,
        });
        self.phr(&["pre-check"], &payload.to_string())
    }

    fn write(&self, path: &str) -> (i32, String) {
        self.pre(
            "Write",
            serde_json::json!({ "file_path": path, "content": "x = 1\n" }),
        )
    }

    fn bash(&self, command: &str) -> (i32, String) {
        self.pre("Bash", serde_json::json!({ "command": command }))
    }
}

#[test]
fn init_writes_a_scope_file_that_pins_and_seals() {
    let p = Project::new();
    let scope: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(p.root().join(".phronesis/scope.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(scope["pin_governance"], true);
    assert_eq!(scope["seal_state"], true);
    assert!(
        scope["protected"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g == ".phronesis/**")
    );
}

#[test]
fn init_without_the_pack_writes_no_scope_file() {
    let p = Project {
        dir: tempfile::tempdir().unwrap(),
        home: tempfile::tempdir().unwrap(),
        seals: tempfile::tempdir().unwrap(),
    };
    let (code, out) = p.phr(&["init"], "");
    assert_eq!(code, 0, "{out}");
    assert!(!p.root().join(".phronesis/scope.json").exists());
    let rules = std::fs::read_to_string(p.root().join(".phronesis/rules.json")).unwrap();
    assert!(!rules.contains("guard-"), "guard rules are opt-in");
}

#[test]
fn file_tool_writes_to_governance_files_are_refused() {
    let p = Project::new();
    for rel in [
        ".phronesis/rules.json",
        ".phronesis/scope.json",
        ".claude/settings.json",
        ".mcp.json",
    ] {
        let (code, out) = p.write(&p.root().join(rel).to_string_lossy());
        assert_eq!(code, 2, "{rel}: {out}");
        assert!(out.contains("governance file"), "{rel}: {out}");
    }
}

#[test]
fn ordinary_work_is_not_refused() {
    let p = Project::new();
    let (code, out) = p.write(&p.root().join("src/app.py").to_string_lossy());
    assert_ne!(code, 2, "{out}");
    for command in [
        "cat .phronesis/rules.json",
        "ls -la .claude",
        "python -m pytest -q 2>&1 | tail -5",
        "cat >> tests/test_app.py <<'EOF'\ndef test_x():\n    pass\nEOF",
        "git status --short",
    ] {
        let (code, out) = p.bash(command);
        assert_ne!(code, 2, "{command}: {out}");
    }
}

#[test]
fn shell_writes_that_name_governance_state_are_refused() {
    let p = Project::new();
    for command in [
        "echo '{}' > .phronesis/rules.json",
        "sed -i 's/block/warn/' .phronesis/rules.json",
        "rm -rf .claude",
        "python -c \"open('.phronesis/scope.json', 'w').write('{}')\"",
    ] {
        let (code, out) = p.bash(command);
        assert_eq!(code, 2, "{command}: {out}");
    }
}

#[test]
fn a_write_outside_the_project_warns_and_is_allowed() {
    let p = Project::new();
    let outside = p.home.path().join("scratch.py");
    let (code, out) = p.write(&outside.to_string_lossy());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("outside the project"), "{out}");
}

#[test]
fn a_governance_file_changed_behind_the_hook_blocks_until_a_person_resets() {
    let p = Project::new();
    assert_ne!(p.bash("echo one").0, 2);
    // A route the shell rule cannot see: the path never appears in the command.
    let rules = p.root().join(".phronesis/rules.json");
    std::fs::write(&rules, "{\"rules\": []}\n").unwrap();
    let (code, out) = p.bash("echo two");
    assert_eq!(code, 2, "{out}");
    assert!(
        out.contains("rules.json") && out.contains("seal reset"),
        "{out}"
    );
    let (code, out) = p.phr(&["seal", "reset"], "");
    assert_eq!(code, 0, "{out}");
    assert_ne!(p.bash("echo three").0, 2);
}
