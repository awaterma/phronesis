//! Codex writes some patches with full paths. One that names a file inside
//! the project is judged exactly like its relative form; anything that leaves
//! the project is refused, with a message about the path.
#![cfg(unix)]

use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

struct Project {
    _dir: tempfile::TempDir,
    root: PathBuf,
    outside: PathBuf,
}

fn project() -> Project {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (root, outside) = (base.join("app"), base.join("outside"));
    std::fs::create_dir_all(root.join(".phronesis")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("src/a.rs"), "old\n").unwrap();
    std::fs::write(
        root.join(".phronesis/rules.json"),
        json!({"rules": [{
            "id": "no-secret", "phase": "pre", "priority": 1,
            "when": [{"file_path_matches": "src"}, {"new_content_contains": "SECRET"}],
            "then": {"block": "no secrets in src"}
        }, {
            "id": "in-src", "phase": "pre", "priority": 1,
            "when": [{"file_path": "src/new.rs"}],
            "then": {"warn": "saw src/new.rs"}
        }, {
            "id": "protected", "phase": "pre", "priority": 1,
            "when": [{"path_protected": ["?file"]}],
            "then": {"block": "protected: ?file"}
        }, {
            "id": "scope", "phase": "pre", "priority": 1,
            "when": [{"path_outside_scope": ["?file"]}],
            "then": {"block": "outside scope: ?file"}
        }]})
        .to_string(),
    )
    .unwrap();
    Project {
        _dir: dir,
        root,
        outside,
    }
}

/// The hook's answer: whether it denied the call, and everything it said.
fn hook(root: &Path, event: &str, patch: &str) -> (bool, String) {
    let payload = json!({
        "session_id": "s", "turn_id": "t", "tool_use_id": "u",
        "hook_event_name": event, "tool_name": "apply_patch",
        "tool_input": {"command": format!("*** Begin Patch\n{patch}*** End Patch\n")},
        "tool_response": {},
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
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (
        text.contains("\"deny\""),
        text + &String::from_utf8_lossy(&out.stderr),
    )
}

fn add(path: impl AsRef<Path>, text: &str) -> String {
    format!("*** Add File: {}\n+{text}\n", path.as_ref().display())
}

fn pre(root: &Path, patch: &str) -> (bool, String) {
    hook(root, "PreToolUse", patch)
}

#[test]
fn a_full_path_inside_the_project_gets_the_same_answer_as_a_relative_one() {
    let p = project();
    for (rel, text) in [("src/new.rs", "fine"), ("src/new.rs", "SECRET")] {
        let relative = pre(&p.root, &add(rel, text));
        let full = pre(&p.root, &add(p.root.join(rel), text));
        assert_eq!(relative, full);
        assert_eq!(full.0, text == "SECRET", "{}", full.1);
        assert!(full.1.contains("saw src/new.rs"), "{}", full.1);
    }
    let update = |path: &Path| {
        format!(
            "*** Update File: {}\n*** Move to: {}\n@@\n-old\n+new\n",
            path.join("src/a.rs").display(),
            path.join("src/new.rs").display()
        )
    };
    let (denied, said) = pre(&p.root, &update(&p.root));
    assert!(!denied, "{said}");
    assert!(said.contains("saw src/new.rs"), "{said}");
}

#[test]
fn a_full_path_through_another_name_for_the_project_is_inside() {
    let p = project();
    let alias = p.outside.join("alias");
    symlink(&p.root, &alias).unwrap();
    let (denied, said) = pre(&p.root, &add(alias.join("src/new.rs"), "fine"));
    assert!(!denied, "{said}");
    assert!(said.contains("saw src/new.rs"), "{said}");
    let deep = p.outside.join("deep");
    symlink(p.root.join("src"), &deep).unwrap();
    let (denied, said) = pre(&p.root, &add(deep.join("new.rs"), "SECRET"));
    assert!(denied);
    assert!(said.contains("no secrets in src"), "{said}");
}

#[test]
fn protected_files_and_scope_see_the_relative_path() {
    let p = project();
    std::fs::write(
        p.root.join(".phronesis/scope.json"),
        json!({"version": 1, "write_scope": ["src/**"], "protected": ["src/a.rs"]}).to_string(),
    )
    .unwrap();
    for (rel, expected) in [
        ("src/a.rs", "protected: src/a.rs"),
        ("notes.txt", "outside scope: notes.txt"),
    ] {
        let relative = pre(&p.root, &add(rel, "x"));
        let full = pre(&p.root, &add(p.root.join(rel), "x"));
        assert!(
            relative.0 && relative.1.contains(expected),
            "{}",
            relative.1
        );
        assert_eq!(relative, full);
    }
}

#[test]
fn a_path_that_leaves_the_project_is_refused_as_a_path() {
    let p = project();
    symlink(&p.outside, p.root.join("link")).unwrap();
    symlink(p.outside.join("nothing-yet"), p.root.join("dangling")).unwrap();
    let sibling = PathBuf::from(format!("{}-other", p.root.display()));
    std::fs::create_dir_all(&sibling).unwrap();
    for path in [
        p.outside.join("x.rs"),
        sibling.join("x.rs"),
        p.root.join("../outside/x.rs"),
        p.root.join("src/../src/new.rs"),
        "../outside/x.rs".into(),
        // The file does not exist yet, but the directory leads outside.
        "link/x.rs".into(),
        "link/deeper/x.rs".into(),
        p.root.join("link/x.rs"),
        "dangling".into(),
        p.root.join("dangling"),
    ] {
        let (denied, said) = pre(&p.root, &add(&path, "x"));
        assert!(denied, "{} was let through", path.display());
        assert!(said.contains("patch path refused"), "{said}");
        assert!(said.contains("not a project rule"), "{said}");
    }
    // One bad file refuses the whole patch.
    let mixed = add("src/new.rs", "x") + &add(p.outside.join("x.rs"), "x");
    assert!(pre(&p.root, &mixed).0);
}

#[test]
fn the_log_and_journal_record_the_relative_path() {
    let p = project();
    let patch = add(p.root.join("src/new.rs"), "fine");
    pre(&p.root, &patch);
    std::fs::write(p.root.join("src/new.rs"), "fine\n").unwrap();
    hook(&p.root, "PostToolUse", &patch);
    let read = |rel: &str| -> Vec<Value> {
        std::fs::read_to_string(p.root.join(rel))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    let log = read(".phronesis/log.jsonl");
    let files: Vec<&Value> = log.iter().filter_map(|e| e.get("file")).collect();
    assert!(!files.is_empty());
    assert!(files.iter().all(|f| **f == "src/new.rs"), "{files:?}");
    let journal = std::fs::read_to_string(p.root.join(".phronesis/journey/events.jsonl")).unwrap();
    assert!(journal.contains("\"src/new.rs\""), "{journal}");
    assert!(!journal.contains(p.root.to_str().unwrap()), "{journal}");
}
