//! Hooks fired from a directory no phronesis project governs must leave no
//! trace. Before this was enforced, the lifecycle writers created
//! `<cwd>/.phronesis/journey/` from any ungoverned cwd, and those stray dirs
//! then stopped the project-root walk and ungoverned their whole subtree.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

fn run(cwd: &Path, args: &[&str], stdin: &str) -> std::process::Output {
    run_with_override(cwd, args, stdin, None)
}

fn run_with_override(
    cwd: &Path,
    args: &[&str],
    stdin: &str,
    project_root_override: Option<&Path>,
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_phr-mcp"));
    cmd.args(args)
        .current_dir(cwd)
        .env_remove("PHRONESIS_CAPTURE_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match project_root_override {
        Some(root) => {
            cmd.env("PHRONESIS_PROJECT_ROOT", root);
        }
        None => {
            cmd.env_remove("PHRONESIS_PROJECT_ROOT");
        }
    }
    let mut child = cmd.spawn().expect("spawn phr-mcp");
    let mut pipe = child.stdin.take().expect("stdin");
    // A hook that exits before reading stdin closes the pipe; that is fine.
    let _ = pipe.write_all(stdin.as_bytes());
    drop(pipe);
    child.wait_with_output().expect("wait phr-mcp")
}

/// Every `.phronesis` directory at or below `dir`.
fn phronesis_dirs(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == ".phronesis") {
                    found.push(path.clone());
                }
                stack.push(path);
            }
        }
    }
    found
}

const EDIT: &str = r#"{"session_id":"s1","tool_name":"Edit","tool_use_id":"t1","tool_input":{"file_path":"src/lib.rs","old_string":"a","new_string":"b"}}"#;
const BASH: &str = r#"{"session_id":"s1","tool_name":"Bash","tool_use_id":"t2","tool_input":{"command":"git commit -m x"},"tool_response":{"exit_code":0}}"#;
const GEMINI_AGENT: &str =
    r#"{"session_id":"s1","tool_name":"invoke_agent","tool_input":{"agent_name":"helper"}}"#;

fn claude(event: &str, extra: &str) -> String {
    format!(
        r#"{{"hook_event_name":"{event}","session_id":"s1","prompt":"hello","agent_id":"a1","agent_type":"Explore"{extra}}}"#
    )
}

fn codex(event: &str) -> String {
    format!(
        r#"{{"hook_event_name":"{event}","session_id":"s1","turn_id":"u1","prompt":"hello","source":"startup","tool_name":"Bash","tool_use_id":"t3","tool_input":{{"command":"echo hi"}}}}"#
    )
}

#[test]
fn hooks_in_an_ungoverned_directory_create_no_phronesis_dir() {
    let tmp = tempfile::tempdir().expect("tmp");
    let cwd = tmp.path().join("project/src");
    std::fs::create_dir_all(&cwd).expect("mkdir");

    let session_start = claude("SessionStart", r#","source":"startup""#);
    let prompt = claude("UserPromptSubmit", "");
    let sub_start = claude("SubagentStart", "");
    let sub_stop = claude("SubagentStop", "");
    let stop = claude("Stop", "");
    let session_end = claude("SessionEnd", "");
    let codex_events: Vec<(String, String)> = [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "SubagentStart",
        "SubagentStop",
        "Stop",
        "Interrupt",
        "SessionEnd",
    ]
    .iter()
    .map(|e| (e.to_string(), codex(e)))
    .collect();

    let mut calls: Vec<(Vec<&str>, &str)> = vec![
        (vec!["pre-check"], EDIT),
        (vec!["post-check"], EDIT),
        (vec!["pre-check"], BASH),
        (vec!["post-check"], BASH),
        (vec!["pre-check"], GEMINI_AGENT),
        (vec!["post-check"], GEMINI_AGENT),
        (vec!["claude-hook", "SessionStart"], &session_start),
        (vec!["claude-hook", "UserPromptSubmit"], &prompt),
        (vec!["claude-hook", "BeforeAgent"], &prompt),
        (vec!["claude-hook", "SubagentStart"], &sub_start),
        (vec!["claude-hook", "SubagentStop"], &sub_stop),
        (vec!["claude-hook", "Stop"], &stop),
        (vec!["claude-hook", "AfterAgent"], &stop),
        (vec!["claude-hook", "SessionEnd"], &session_end),
        (vec!["claude-hook", "PreToolUse"], EDIT),
        (vec!["claude-hook", "PostToolUse"], EDIT),
        (vec!["session-context"], "{}"),
        (vec!["interaction-context"], "{}"),
    ];
    for (event, payload) in &codex_events {
        calls.push((vec!["codex-hook", event.as_str()], payload.as_str()));
    }

    for (args, payload) in calls {
        let out = run(&cwd, &args, payload);
        let stray = phronesis_dirs(tmp.path());
        assert!(
            stray.is_empty(),
            "`phr-mcp {}` in an ungoverned dir created {stray:?} (exit {:?}, stderr: {})",
            args.join(" "),
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn ungoverned_hooks_keep_their_exit_and_output_contract() {
    let tmp = tempfile::tempdir().expect("tmp");
    // Ungoverned pre/post-check allow.
    assert_eq!(run(tmp.path(), &["pre-check"], EDIT).status.code(), Some(0));
    assert_eq!(
        run(tmp.path(), &["post-check"], EDIT).status.code(),
        Some(0)
    );
    // The lifecycle adapters still print exactly one JSON object and exit 0.
    for args in [
        ["claude-hook", "UserPromptSubmit"],
        ["codex-hook", "UserPromptSubmit"],
    ] {
        let out = run(tmp.path(), &args, &claude("UserPromptSubmit", ""));
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        serde_json::from_str::<serde_json::Value>(stdout.trim())
            .unwrap_or_else(|e| panic!("{args:?} stdout is not one JSON object ({e}): {stdout}"));
    }
}

/// `kalpa start` / `unit start` in an ungoverned directory used to create
/// `.phronesis/{journey,log.jsonl}` — the stray shape — and report success
/// though no hook would ever record against it. They now refuse.
#[test]
fn kalpa_and_unit_start_refuse_in_an_ungoverned_directory() {
    let tmp = tempfile::tempdir().expect("tmp");
    for args in [&["kalpa", "start", "k1"][..], &["unit", "start", "u1"][..]] {
        let out = run(tmp.path(), args, "");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "`phr-mcp {}` must fail in an ungoverned dir: {stderr}",
            args.join(" ")
        );
        assert!(
            stderr.contains("phr-mcp init"),
            "`phr-mcp {}` must point at `phr-mcp init`: {stderr}",
            args.join(" ")
        );
        let stray = phronesis_dirs(tmp.path());
        assert!(
            stray.is_empty(),
            "`phr-mcp {}` created {stray:?}",
            args.join(" ")
        );
    }
}

#[test]
fn submit_suggestion_refuses_in_an_ungoverned_directory() {
    let tmp = tempfile::tempdir().expect("tmp");
    let params: phronesis_mcp::server_params::SubmitSuggestionParams =
        serde_json::from_value(serde_json::json!({"subject": "s1", "summary": "x"}))
            .expect("params");
    let err = phronesis_mcp::server::EpistemeMcp::submit_suggestion_report(tmp.path(), &params)
        .expect_err("ungoverned submit_suggestion must refuse");
    assert!(err.to_string().contains("phr-mcp init"), "{err}");
    assert!(phronesis_dirs(tmp.path()).is_empty());
}

#[cfg(unix)]
mod unreadable_governance_probe {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    struct RestorePermissions {
        path: PathBuf,
        mode: u32,
    }

    impl Drop for RestorePermissions {
        fn drop(&mut self) {
            let _ =
                std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode));
        }
    }

    /// Lock `dir` with `0o000` and confirm the OS enforces permission denied on
    /// `probe_target`. Returns `None` when running as root (mode bits bypassed).
    fn lock_dir(dir: &Path, probe_target: &Path) -> Option<RestorePermissions> {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o000)).expect("chmod 000");
        let guard = RestorePermissions {
            path: dir.to_path_buf(),
            mode: 0o755,
        };
        let denied = std::fs::metadata(probe_target)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
        if !denied {
            eprintln!(
                "skipping real-fs permission assertion: OS did not enforce chmod 000 on {}",
                dir.display()
            );
            return None;
        }
        Some(guard)
    }

    #[test]
    fn unreadable_phronesis_dir_fails_closed_across_hooks() {
        let tmp = tempfile::tempdir().expect("tmp");
        let phr = tmp.path().join(".phronesis");
        std::fs::create_dir_all(&phr).expect("mkdir .phronesis");
        let rules = phr.join("rules.json");
        std::fs::write(&rules, r#"{"rules":[]}"#).expect("write rules");

        let Some(_guard) = lock_dir(&phr, &rules) else {
            return;
        };

        let pre = run(tmp.path(), &["pre-check"], EDIT);
        let pre_err = String::from_utf8_lossy(&pre.stderr);
        assert_eq!(
            pre.status.code(),
            Some(2),
            "pre-check must block: {pre_err}"
        );
        assert!(
            pre_err.contains("phronesis: BLOCKED"),
            "pre-check stderr must report BLOCKED: {pre_err}"
        );

        let post = run(tmp.path(), &["post-check"], EDIT);
        let post_err = String::from_utf8_lossy(&post.stderr);
        assert_eq!(
            post.status.code(),
            Some(1),
            "post-check must warn: {post_err}"
        );
        assert!(
            post_err.contains("phronesis: WARNING"),
            "post-check stderr must report WARNING: {post_err}"
        );

        let codex_pre = run(
            tmp.path(),
            &["codex-hook", "PreToolUse"],
            &codex("PreToolUse"),
        );
        assert_eq!(codex_pre.status.code(), Some(0));
        let pre_json: serde_json::Value =
            serde_json::from_slice(&codex_pre.stdout).expect("codex PreToolUse JSON");
        assert_eq!(
            pre_json["hookSpecificOutput"]["permissionDecision"], "deny",
            "codex PreToolUse must deny: {pre_json}"
        );

        let codex_post = run(
            tmp.path(),
            &["codex-hook", "PostToolUse"],
            &codex("PostToolUse"),
        );
        assert_eq!(codex_post.status.code(), Some(0));
        let post_json: serde_json::Value =
            serde_json::from_slice(&codex_post.stdout).expect("codex PostToolUse JSON");
        assert!(
            post_json["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .is_some_and(|s| s.contains("phronesis:")),
            "codex PostToolUse must surface warning: {post_json}"
        );

        let codex_start = run(
            tmp.path(),
            &["codex-hook", "SessionStart"],
            &codex("SessionStart"),
        );
        assert_eq!(codex_start.status.code(), Some(0));
        let start_json: serde_json::Value =
            serde_json::from_slice(&codex_start.stdout).expect("codex SessionStart JSON");
        assert_eq!(start_json, serde_json::json!({}));
    }

    #[test]
    fn unreadable_nearer_project_is_not_masked_by_governed_parent() {
        let tmp = tempfile::tempdir().expect("tmp");
        let parent_phr = tmp.path().join(".phronesis");
        std::fs::create_dir_all(&parent_phr).expect("mkdir parent .phronesis");
        std::fs::write(parent_phr.join("rules.json"), r#"{"rules":[]}"#).expect("parent rules");

        let child = tmp.path().join("nested");
        let child_phr = child.join(".phronesis");
        std::fs::create_dir_all(&child_phr).expect("mkdir child .phronesis");
        let child_rules = child_phr.join("rules.json");
        std::fs::write(&child_rules, r#"{"rules":[]}"#).expect("child rules");

        let Some(_guard) = lock_dir(&child_phr, &child_rules) else {
            return;
        };

        let pre = run(&child, &["pre-check"], EDIT);
        let err = String::from_utf8_lossy(&pre.stderr);
        assert_eq!(
            pre.status.code(),
            Some(2),
            "unreadable nearer project must fail closed instead of inheriting parent: {err}"
        );
        assert!(
            err.contains("nested"),
            "stderr should name nearer dir: {err}"
        );
    }

    #[test]
    fn sibling_worktree_with_unreadable_main_checkout_fails_closed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let main_repo = tmp.path().join("main");
        let main_phr = main_repo.join(".phronesis");
        std::fs::create_dir_all(&main_phr).expect("mkdir main .phronesis");
        let main_rules = main_phr.join("rules.json");
        std::fs::write(&main_rules, r#"{"rules":[]}"#).expect("main rules");
        std::fs::create_dir_all(main_repo.join(".git/worktrees/wt")).expect("mkdir gitdir");

        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(&wt).expect("mkdir wt");
        std::fs::write(wt.join(".git"), "gitdir: ../main/.git/worktrees/wt\n")
            .expect("write .git pointer");

        let Some(_guard) = lock_dir(&main_phr, &main_rules) else {
            return;
        };

        let pre = run(&wt, &["pre-check"], EDIT);
        let err = String::from_utf8_lossy(&pre.stderr);
        assert_eq!(
            pre.status.code(),
            Some(2),
            "sibling worktree with unreadable main checkout must fail closed: {err}"
        );
        assert!(
            err.contains("main"),
            "stderr should name main checkout: {err}"
        );
    }

    #[test]
    fn project_root_override_probes_only_overridden_directory() {
        let tmp = tempfile::tempdir().expect("tmp");
        let parent_phr = tmp.path().join(".phronesis");
        std::fs::create_dir_all(&parent_phr).expect("mkdir parent .phronesis");
        let parent_rules = parent_phr.join("rules.json");
        std::fs::write(&parent_rules, r#"{"rules":[]}"#).expect("parent rules");

        let ungoverned = tmp.path().join("ungoverned");
        std::fs::create_dir_all(&ungoverned).expect("mkdir ungoverned");

        let Some(_guard) = lock_dir(&parent_phr, &parent_rules) else {
            return;
        };

        // Without override, unreadable ancestor blocks.
        let blocked = run(&ungoverned, &["pre-check"], EDIT);
        assert_eq!(blocked.status.code(), Some(2));

        // Explicit PHRONESIS_PROJECT_ROOT to the ungoverned dir does not walk ancestors.
        let escaped = run_with_override(&ungoverned, &["pre-check"], EDIT, Some(&ungoverned));
        assert_eq!(
            escaped.status.code(),
            Some(0),
            "explicit ungoverned PHRONESIS_PROJECT_ROOT must pass: {}",
            String::from_utf8_lossy(&escaped.stderr)
        );

        // Explicit PHRONESIS_PROJECT_ROOT to the dir whose own `.phronesis/` is unreadable blocks.
        let direct = run_with_override(&ungoverned, &["pre-check"], EDIT, Some(tmp.path()));
        assert_eq!(
            direct.status.code(),
            Some(2),
            "explicit PHRONESIS_PROJECT_ROOT with unreadable .phronesis must block: {}",
            String::from_utf8_lossy(&direct.stderr)
        );
    }
}
