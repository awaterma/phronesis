//! Acceptance tests for the git-anchored append-only action log
//! (docs for lane `core`, SPEC git-anchored append-only action log).
//!
//! Fixtures are built the way the binary does: real `git init` repositories
//! in temp dirs, real log appends through the real hook path
//! (`phr-mcp pre-check`, which calls `action_log::append`, which calls
//! `git_log::append` under the file lock).

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use phronesis_mcp::{action_log, git_log};

// ─────────────────────────────────────────────────────────────────────
// Fixture helpers
// ─────────────────────────────────────────────────────────────────────

fn git(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git runs")
}

fn init_git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    assert!(git(dir.path(), &["init", "-q"]).status.success());
    assert!(
        git(dir.path(), &["config", "user.email", "test@test"])
            .status
            .success()
    );
    assert!(
        git(dir.path(), &["config", "user.name", "test"])
            .status
            .success()
    );
    dir
}

/// A governed project root (one harmless rule that never blocks a plain
/// `Edit`, just enough for the hook to evaluate and log) opted into the
/// chain.
fn governed_with_git_log(dir: &Path) {
    let ep = dir.join(".phronesis");
    std::fs::create_dir_all(&ep).unwrap();
    std::fs::write(
        ep.join("rules.json"),
        r#"{"rules":[{
            "id":"harmless","phase":"pre","priority":1,
            "when":[{"file_path_matches":"__never_matches__"}],
            "then":{"log":"noop"}
        }]}"#,
    )
    .unwrap();
    std::fs::write(ep.join("scope.json"), r#"{"version":1,"git_log":true}"#).unwrap();
}

fn log_path(root: &Path) -> std::path::PathBuf {
    action_log::default_path(root)
}

fn read_log_lines(root: &Path) -> Vec<String> {
    std::fs::read_to_string(log_path(root))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Invoke the real `phr-mcp pre-check` hook against `root`: this is the real
/// code path that appends to `log.jsonl` and, when the chain is enabled,
/// chains the append into git.
fn run_pre_check(root: &Path, file_path: &str) -> i32 {
    run_pre_check_max(root, file_path, None)
}

/// As `run_pre_check`, with the log writer's rotation threshold set, so a
/// test can make the real writer rotate.
fn run_pre_check_max(root: &Path, file_path: &str, max_bytes: Option<u64>) -> i32 {
    let payload = format!(
        r#"{{"tool_name":"Edit","tool_input":{{"file_path":"{file_path}","old_string":"a","new_string":"b"}}}}"#
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
        .arg("pre-check")
        .env("PHRONESIS_PROJECT_ROOT", root)
        .envs(max_bytes.map(|m| ("PHRONESIS_LOG_MAX_BYTES", m.to_string())))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pre-check");
    let mut stdin = child.stdin.take().unwrap();
    let _ = stdin.write_all(payload.as_bytes());
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    out.status.code().unwrap_or(-1)
}

fn phr(root: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
        .args(args)
        .env("PHRONESIS_PROJECT_ROOT", root)
        .output()
        .expect("spawn phr-mcp");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn commit_count(root: &Path, reference: &str) -> usize {
    let out = git(root, &["rev-list", "--count", reference]);
    assert!(out.status.success(), "rev-list failed: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

fn raw_message(root: &Path, sha: &str) -> String {
    let out = git(root, &["cat-file", "-p", sha]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    // Body is everything after the first blank line in the raw commit object.
    let idx = text.find("\n\n").expect("commit has a header/body split");
    text[idx + 2..].to_string()
}

// ─────────────────────────────────────────────────────────────────────
// Opt-out: byte-for-byte unchanged behavior
// ─────────────────────────────────────────────────────────────────────

#[test]
fn opted_out_no_ref_is_created_and_verify_is_a_no_op() {
    let dir = init_git_repo();
    // governed, but no scope.json at all => git_log defaults to false.
    let ep = dir.path().join(".phronesis");
    std::fs::create_dir_all(&ep).unwrap();
    std::fs::write(ep.join("rules.json"), r#"{"rules":[]}"#).unwrap();

    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);
    assert!(!git_log::enabled(dir.path()));
    assert!(matches!(
        git_log::ref_name(dir.path()),
        Err(git_log::GitLogError::NoChain)
    ));
    let refs = git(dir.path(), &["for-each-ref"]);
    assert!(refs.stdout.is_empty(), "{refs:?}");

    let report = git_log::verify(dir.path(), &log_path(dir.path())).unwrap();
    assert!(report.not_applicable);
    assert!(report.mismatches.is_empty());
}

// ─────────────────────────────────────────────────────────────────────
// Append: one commit per entry, message format, chain readable
// ─────────────────────────────────────────────────────────────────────

#[test]
fn append_makes_one_commit_per_entry() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());

    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);
    assert_eq!(run_pre_check(dir.path(), "src/b.rs"), 0);
    assert_eq!(run_pre_check(dir.path(), "src/c.rs"), 0);

    let reference = git_log::ref_name(dir.path()).unwrap();
    assert_eq!(commit_count(dir.path(), &reference), 3);

    let chain = git_log::read_chain(dir.path(), &reference).unwrap();
    assert_eq!(chain.len(), 3);
    assert_eq!(chain[0].seq, 1);
    assert_eq!(chain[1].seq, 2);
    assert_eq!(chain[2].seq, 3);

    let lines = read_log_lines(dir.path());
    assert_eq!(lines.len(), 3);
    for (line, commit) in lines.iter().zip(chain.iter()) {
        assert_eq!(line, &commit.entry);
    }
}

#[test]
fn commit_message_matches_the_spec_format() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);

    let reference = git_log::ref_name(dir.path()).unwrap();
    let head = git_log::chain_head(dir.path(), &reference)
        .unwrap()
        .unwrap();
    let message = raw_message(dir.path(), &head);

    let lines = read_log_lines(dir.path());
    assert_eq!(lines.len(), 1);
    let entry_line = &lines[0];
    let expected_sha = {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(entry_line.as_bytes()))
    };

    assert!(message.starts_with("phronesis-log 1\n\n"));
    assert!(message.contains(&format!("\n\n{entry_line}\n\n")));
    assert!(message.contains("Phronesis-Seq: 1\n"));
    assert!(message.contains(&format!("Phronesis-Entry-Sha256: {expected_sha}\n")));
    assert!(message.contains("Phronesis-Head: "));

    let author = git(dir.path(), &["log", "-1", "--format=%an <%ae>", &reference]);
    assert_eq!(
        String::from_utf8_lossy(&author.stdout).trim(),
        "phronesis <phronesis@localhost>"
    );
}

// ─────────────────────────────────────────────────────────────────────
// Concurrency: twenty real processes, one chain, right length, verifies
// ─────────────────────────────────────────────────────────────────────

#[test]
fn twenty_concurrent_processes_produce_one_verifying_chain() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    let root = dir.path().to_path_buf();

    const N: usize = 20;
    let handles: Vec<_> = (0..N)
        .map(|i| {
            let root = root.clone();
            std::thread::spawn(move || run_pre_check(&root, &format!("src/f{i}.rs")))
        })
        .collect();
    for h in handles {
        assert_eq!(h.join().unwrap(), 0);
    }

    let lines = read_log_lines(&root);
    assert_eq!(lines.len(), N, "every process's line landed");

    let reference = git_log::ref_name(&root).unwrap();
    assert_eq!(commit_count(&root, &reference), N);
    let chain = git_log::read_chain(&root, &reference).unwrap();
    assert_eq!(chain.len(), N);
    let seqs: Vec<u64> = chain.iter().map(|c| c.seq).collect();
    assert_eq!(seqs, (1..=N as u64).collect::<Vec<_>>());

    let (code, stdout, _stderr) = phr(&root, &["log", "verify"]);
    assert_eq!(code, 0, "verify stdout: {stdout}");
    assert!(stdout.contains("OK"));
}

// ─────────────────────────────────────────────────────────────────────
// Rotation
// ─────────────────────────────────────────────────────────────────────

#[test]
fn rotation_reports_older_chain_entries_as_not_on_disk_not_as_mismatches() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    let root = dir.path();

    // A one-byte threshold makes the real writer rotate on every append
    // after the first: each entry is the first line of a fresh `log.jsonl`,
    // the previous one moves to `log.jsonl.1`, and anything older is
    // overwritten there.
    for i in 0..5 {
        assert_eq!(run_pre_check_max(root, &format!("src/f{i}.rs"), Some(1)), 0);
    }
    assert_eq!(
        read_log_lines(root).len(),
        1,
        "log.jsonl holds the newest entry"
    );

    let report = git_log::verify(root, &log_path(root)).unwrap();
    assert_eq!(report.not_on_disk, 3, "3 of 5 chain entries rotated off");
    assert!(
        report.mismatches.is_empty(),
        "rotation alone is not a mismatch: {:?}",
        report
            .mismatches
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_line_removed_from_the_rotated_file_is_a_mismatch_not_rotation() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    let root = dir.path();
    for i in 0..3 {
        assert_eq!(run_pre_check_max(root, &format!("src/f{i}.rs"), Some(1)), 0);
    }
    let rotated = {
        let mut p = log_path(root).into_os_string();
        p.push(".1");
        std::path::PathBuf::from(p)
    };
    // The chain says entry 2 is in `log.jsonl.1`; emptying that file is a
    // deletion, whatever the file's presence suggests.
    std::fs::write(&rotated, "").unwrap();
    let report = git_log::verify(root, &log_path(root)).unwrap();
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.to_string().contains("LINE_MISSING")),
        "an emptied rotated file must be reported"
    );
}

#[test]
fn a_hand_made_rotated_file_does_not_explain_missing_lines() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    let root = dir.path();
    for i in 0..5 {
        assert_eq!(run_pre_check(root, &format!("src/f{i}.rs")), 0);
    }
    let lines = read_log_lines(root);
    let rotated = {
        let mut p = log_path(root).into_os_string();
        p.push(".1");
        std::path::PathBuf::from(p)
    };
    // No rotation is recorded in the chain, so all five entries belong in
    // `log.jsonl`; moving three into a hand-made `.1` and dropping two is
    // not a rotation.
    std::fs::write(&rotated, format!("{}\n", lines[2])).unwrap();
    std::fs::write(log_path(root), format!("{}\n", lines[3..].join("\n"))).unwrap();
    let report = git_log::verify(root, &log_path(root)).unwrap();
    assert_eq!(report.not_on_disk, 0);
    assert!(
        !report.mismatches.is_empty(),
        "missing lines must be reported"
    );
}

// ─────────────────────────────────────────────────────────────────────
// Linked work tree gets its own ref
// ─────────────────────────────────────────────────────────────────────

#[test]
fn a_linked_work_tree_gets_its_own_ref() {
    let dir = init_git_repo();
    // A worktree needs at least one commit to attach to.
    std::fs::write(dir.path().join("README.md"), "x").unwrap();
    git(dir.path(), &["add", "README.md"]);
    assert!(
        git(dir.path(), &["commit", "-q", "-m", "init"])
            .status
            .success()
    );

    let wt_parent = tempfile::tempdir().unwrap();
    let wt_path = wt_parent.path().join("wt");
    let add = git(
        dir.path(),
        &[
            "worktree",
            "add",
            "-q",
            wt_path.to_str().unwrap(),
            "-b",
            "wt-branch",
        ],
    );
    assert!(
        add.status.success(),
        "worktree add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    governed_with_git_log(dir.path());
    governed_with_git_log(&wt_path);

    assert_eq!(run_pre_check(dir.path(), "src/main.rs"), 0);
    assert_eq!(run_pre_check(&wt_path, "src/wt.rs"), 0);

    let main_ref = git_log::ref_name(dir.path()).unwrap();
    let wt_ref = git_log::ref_name(&wt_path).unwrap();
    assert!(main_ref.starts_with("refs/heads/phronesis/log-"));
    assert_ne!(wt_ref, main_ref);
    assert!(wt_ref.starts_with("refs/heads/phronesis/log-"));

    // Each ref holds exactly its own work tree's one entry.
    assert_eq!(commit_count(dir.path(), &main_ref), 1);
    assert_eq!(commit_count(&wt_path, &wt_ref), 1);
    // And the other ref is absent/empty for a ref that was never appended
    // to from that work tree's perspective of the *other* ref name.
    assert!(git_log::chain_head(&wt_path, &main_ref).unwrap().is_some());
}

// ─────────────────────────────────────────────────────────────────────
// One test per `verify` mismatch kind
// ─────────────────────────────────────────────────────────────────────

#[test]
fn mismatch_file_missing_when_log_and_rotated_are_both_gone() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);
    std::fs::remove_file(log_path(dir.path())).unwrap();

    let report = git_log::verify(dir.path(), &log_path(dir.path())).unwrap();
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.kind == git_log::MismatchKind::FileMissing)
    );
}

#[test]
fn mismatch_ref_missing_when_the_chain_ref_is_deleted() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);

    let reference = git_log::ref_name(dir.path()).unwrap();
    assert!(
        git(dir.path(), &["update-ref", "-d", &reference])
            .status
            .success()
    );

    // Opt-in is still sticky (the local marker survives ref deletion), so
    // verify still runs and reports the deleted ref.
    let report = git_log::verify(dir.path(), &log_path(dir.path())).unwrap();
    assert!(!report.not_applicable);
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.kind == git_log::MismatchKind::RefMissing)
    );
}

#[test]
fn mismatch_line_changed_when_a_disk_line_is_edited() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);
    assert_eq!(run_pre_check(dir.path(), "src/b.rs"), 0);

    let mut lines = read_log_lines(dir.path());
    lines[0] = lines[0].replace("\"exit\":0", "\"exit\":2");
    std::fs::write(log_path(dir.path()), format!("{}\n", lines.join("\n"))).unwrap();

    let report = git_log::verify(dir.path(), &log_path(dir.path())).unwrap();
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.kind == git_log::MismatchKind::LineChanged && m.seq == Some(1)),
        "{:?}",
        report
            .mismatches
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn mismatch_line_missing_when_a_disk_line_is_removed() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);
    assert_eq!(run_pre_check(dir.path(), "src/b.rs"), 0);
    assert_eq!(run_pre_check(dir.path(), "src/c.rs"), 0);

    let mut lines = read_log_lines(dir.path());
    lines.remove(1); // middle line vanishes, chain still has it
    std::fs::write(log_path(dir.path()), format!("{}\n", lines.join("\n"))).unwrap();

    let report = git_log::verify(dir.path(), &log_path(dir.path())).unwrap();
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.kind == git_log::MismatchKind::LineMissing && m.seq == Some(2)),
        "{:?}",
        report
            .mismatches
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn mismatch_line_extra_when_a_disk_line_is_added() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);

    let mut lines = read_log_lines(dir.path());
    lines.push(r#"{"ts":9,"kind":"hook","event":"forged"}"#.to_string());
    std::fs::write(log_path(dir.path()), format!("{}\n", lines.join("\n"))).unwrap();

    let report = git_log::verify(dir.path(), &log_path(dir.path())).unwrap();
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.kind == git_log::MismatchKind::LineExtra),
        "{:?}",
        report
            .mismatches
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn mismatch_chain_broken_when_a_commit_trailer_disagrees_with_its_body() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);

    let reference = git_log::ref_name(dir.path()).unwrap();
    let head = git_log::chain_head(dir.path(), &reference)
        .unwrap()
        .unwrap();

    // Craft a malformed successor by hand: Phronesis-Entry-Sha256 trailer
    // does not match the entry body.
    let tree_out = {
        let child = Command::new("git")
            .args(["mktree"])
            .current_dir(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let tree = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();
    let message =
        "phronesis-log 2\n\n{\"ts\":2,\"kind\":\"hook\"}\n\nPhronesis-Seq: 2\nPhronesis-Entry-Sha256: deadbeef\nPhronesis-Head: none\n"
            .to_string();
    let mut child = Command::new("git")
        .args(["commit-tree", &tree, "-p", &head])
        .current_dir(dir.path())
        .env("GIT_AUTHOR_NAME", "phronesis")
        .env("GIT_AUTHOR_EMAIL", "phronesis@localhost")
        .env("GIT_AUTHOR_DATE", "@2 +0000")
        .env("GIT_COMMITTER_NAME", "phronesis")
        .env("GIT_COMMITTER_EMAIL", "phronesis@localhost")
        .env("GIT_COMMITTER_DATE", "@2 +0000")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(message.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let new_sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert!(
        git(dir.path(), &["update-ref", &reference, &new_sha, &head])
            .status
            .success()
    );

    let report = git_log::verify(dir.path(), &log_path(dir.path())).unwrap();
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.kind == git_log::MismatchKind::ChainBroken),
        "{:?}",
        report
            .mismatches
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    );
}

// ─────────────────────────────────────────────────────────────────────
// CLI surface
// ─────────────────────────────────────────────────────────────────────

#[test]
fn log_status_reports_not_opted_in_when_no_chain_exists() {
    let dir = init_git_repo();
    let ep = dir.path().join(".phronesis");
    std::fs::create_dir_all(&ep).unwrap();
    std::fs::write(ep.join("rules.json"), r#"{"rules":[]}"#).unwrap();

    let (code, stdout, _) = phr(dir.path(), &["log", "status"]);
    assert_eq!(code, 1);
    assert!(stdout.contains("not opted in"));
}

// ─────────────────────────────────────────────────────────────────────
// Rotation false-accept (review blocking finding #1)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn rotation_with_lines_missing_from_disk_is_detected_not_silently_skipped() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    let root = dir.path();

    for i in 0..3 {
        assert_eq!(run_pre_check(root, &format!("src/f{i}.rs")), 0);
    }
    let lines = read_log_lines(root);
    assert_eq!(lines.len(), 3);
    let rotated = {
        let mut p = log_path(root).into_os_string();
        p.push(".1");
        std::path::PathBuf::from(p)
    };
    // `.1` holds only the oldest entry; `log.jsonl` is emptied — entries 2
    // and 3 are gone from disk entirely, not just rotated off. A naive
    // `chain.len() - disk_lines.len()` shortfall calculation would blindly
    // skip both as "not on disk" instead of reporting the deletion.
    std::fs::write(&rotated, format!("{}\n", lines[0])).unwrap();
    std::fs::write(log_path(root), "").unwrap();

    let report = git_log::verify(root, &log_path(root)).unwrap();
    assert_eq!(
        report.not_on_disk, 0,
        "the oldest line still on disk is entry 1 itself — nothing precedes it"
    );
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.kind == git_log::MismatchKind::LineMissing && m.seq == Some(2)),
        "{:?}",
        report
            .mismatches
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    );
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.kind == git_log::MismatchKind::LineMissing && m.seq == Some(3)),
        "{:?}",
        report
            .mismatches
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn duplicate_identical_lines_then_one_removed_is_line_missing() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    let root = dir.path();

    let line = r#"{"ts":1,"kind":"hook","dup":true}"#;
    git_log::try_append(root, line, 1, true).unwrap();
    git_log::try_append(root, line, 1, false).unwrap();
    std::fs::create_dir_all(log_path(root).parent().unwrap()).unwrap();
    std::fs::write(log_path(root), format!("{line}\n{line}\n")).unwrap();

    let ok = git_log::verify(root, &log_path(root)).unwrap();
    assert!(
        ok.mismatches.is_empty(),
        "two duplicate chain entries matching two duplicate disk lines verify clean: {:?}",
        ok.mismatches
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    );

    // One of the two duplicate lines is removed from disk; the chain still
    // has two entries with that content, so this must be caught.
    std::fs::write(log_path(root), format!("{line}\n")).unwrap();
    let report = git_log::verify(root, &log_path(root)).unwrap();
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.kind == git_log::MismatchKind::LineMissing),
        "{:?}",
        report
            .mismatches
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    );
}

// ─────────────────────────────────────────────────────────────────────
// Chain structure validation (review blocking finding #2)
// ─────────────────────────────────────────────────────────────────────

fn craft_chain_commit(
    root: &Path,
    tree: &str,
    parents: &[&str],
    message: &str,
    unix_secs: u64,
) -> String {
    let date = format!("@{unix_secs} +0000");
    let mut cmd = Command::new("git");
    cmd.arg("commit-tree").arg(tree);
    for p in parents {
        cmd.arg("-p").arg(p);
    }
    cmd.current_dir(root)
        .env("GIT_AUTHOR_NAME", "phronesis")
        .env("GIT_AUTHOR_EMAIL", "phronesis@localhost")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_NAME", "phronesis")
        .env("GIT_COMMITTER_EMAIL", "phronesis@localhost")
        .env("GIT_COMMITTER_DATE", &date)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(message.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn well_formed_message(seq: u64, entry: &str) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "phronesis-log {seq}\n\n{entry}\n\nPhronesis-Seq: {seq}\nPhronesis-Entry-Sha256: {:x}\nPhronesis-Head: none\n",
        Sha256::digest(entry.as_bytes())
    )
}

fn make_empty_tree(root: &Path) -> String {
    let child = Command::new("git")
        .args(["mktree"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn make_tree_with_a_blob(root: &Path) -> String {
    std::fs::write(root.join("x.txt"), "x").unwrap();
    let hash_out = git(root, &["hash-object", "-w", "x.txt"]);
    assert!(hash_out.status.success());
    let blob = String::from_utf8_lossy(&hash_out.stdout).trim().to_string();
    let mut child = Command::new("git")
        .args(["mktree"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("100644 blob {blob}\tx.txt\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn mismatch_chain_broken_when_a_commit_has_more_than_one_parent() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    let root = dir.path();
    assert_eq!(run_pre_check(root, "src/a.rs"), 0);
    let reference = git_log::ref_name(root).unwrap();
    let head = git_log::chain_head(root, &reference).unwrap().unwrap();

    let tree = make_empty_tree(root);
    let extra_parent =
        craft_chain_commit(root, &tree, &[], &well_formed_message(1, r#"{"ts":0}"#), 0);
    let entry = r#"{"ts":2,"kind":"hook"}"#;
    let merge = craft_chain_commit(
        root,
        &tree,
        &[&head, &extra_parent],
        &well_formed_message(2, entry),
        2,
    );
    assert!(
        git(root, &["update-ref", &reference, &merge, &head])
            .status
            .success()
    );

    let report = git_log::verify(root, &log_path(root)).unwrap();
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.kind == git_log::MismatchKind::ChainBroken),
        "{:?}",
        report
            .mismatches
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn mismatch_chain_broken_when_a_commit_tree_is_not_empty() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    let root = dir.path();
    assert_eq!(run_pre_check(root, "src/a.rs"), 0);
    let reference = git_log::ref_name(root).unwrap();
    let head = git_log::chain_head(root, &reference).unwrap().unwrap();

    let tree = make_tree_with_a_blob(root);
    let entry = r#"{"ts":2,"kind":"hook"}"#;
    let bad = craft_chain_commit(root, &tree, &[&head], &well_formed_message(2, entry), 2);
    assert!(
        git(root, &["update-ref", &reference, &bad, &head])
            .status
            .success()
    );

    let report = git_log::verify(root, &log_path(root)).unwrap();
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.kind == git_log::MismatchKind::ChainBroken),
        "{:?}",
        report
            .mismatches
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn mismatch_chain_broken_when_root_commit_seq_is_not_one() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    let root = dir.path();
    // One real append gives the chain its branch name.
    assert_eq!(run_pre_check(root, "src/a.rs"), 0);
    let reference = git_log::ref_name(root).unwrap();
    let tree = make_empty_tree(root);
    let sha = craft_chain_commit(
        root,
        &tree,
        &[],
        &well_formed_message(2, r#"{"ts":1,"kind":"hook"}"#),
        1,
    );
    assert!(
        git(root, &["update-ref", &reference, &sha])
            .status
            .success()
    );

    let report = git_log::verify(root, &log_path(root)).unwrap();
    assert!(
        report
            .mismatches
            .iter()
            .any(|m| m.kind == git_log::MismatchKind::ChainBroken),
        "{:?}",
        report
            .mismatches
            .iter()
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
    );
}

// ─────────────────────────────────────────────────────────────────────
// Sticky opt-in (review blocking finding #4) and status on a broken head
// (review major finding)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn ref_existence_alone_keeps_the_chain_sticky_after_scope_json_opts_out() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    let root = dir.path();
    assert_eq!(run_pre_check(root, "src/a.rs"), 0);

    // Opt out in scope.json; the ref itself is untouched.
    std::fs::write(
        root.join(".phronesis").join("scope.json"),
        r#"{"version":1,"git_log":false}"#,
    )
    .unwrap();

    assert!(
        git_log::enabled(root),
        "the chain ref still exists, so the chain stays sticky-enabled"
    );
    assert_eq!(run_pre_check(root, "src/b.rs"), 0);
    let reference = git_log::ref_name(root).unwrap();
    assert_eq!(
        commit_count(root, &reference),
        2,
        "the append still happened"
    );
}

#[test]
fn deleting_ref_and_opting_out_together_is_an_undetected_local_limit() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    let root = dir.path();
    assert_eq!(run_pre_check(root, "src/a.rs"), 0);

    let reference = git_log::ref_name(root).unwrap();
    assert!(
        git(root, &["update-ref", "-d", &reference])
            .status
            .success()
    );
    std::fs::write(
        root.join(".phronesis").join("scope.json"),
        r#"{"version":1,"git_log":false}"#,
    )
    .unwrap();

    // Stated limit: deleting the ref and opting out at the same time is
    // locally undetectable — `enabled` goes false and plain `verify` has
    // nothing to compare, even though a chain entry was silently dropped.
    assert!(!git_log::enabled(root));
    let report = git_log::verify(root, &log_path(root)).unwrap();
    assert!(report.not_applicable);
    assert!(report.mismatches.is_empty());
}

#[test]
fn log_status_reports_chain_broken_and_exits_1_on_a_malformed_head() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    let root = dir.path();
    assert_eq!(run_pre_check(root, "src/a.rs"), 0);
    let reference = git_log::ref_name(root).unwrap();
    let head = git_log::chain_head(root, &reference).unwrap().unwrap();

    let tree = make_empty_tree(root);
    let bad_message = "phronesis-log 2\n\n{\"ts\":2}\n\nPhronesis-Seq: 2\nPhronesis-Entry-Sha256: deadbeef\nPhronesis-Head: none\n";
    let sha = craft_chain_commit(root, &tree, &[&head], bad_message, 2);
    assert!(
        git(root, &["update-ref", &reference, &sha, &head])
            .status
            .success()
    );

    let (code, stdout, _) = phr(root, &["log", "status"]);
    assert_eq!(code, 1, "stdout={stdout}");
    assert!(
        stdout.to_lowercase().contains("broken") || stdout.to_lowercase().contains("malformed"),
        "stdout={stdout}"
    );
}

#[test]
fn log_status_reports_ref_head_and_seq_when_opted_in() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);

    let (code, stdout, _) = phr(dir.path(), &["log", "status"]);
    assert_eq!(code, 0, "stdout: {stdout}");
    assert!(stdout.contains("ref: refs/heads/phronesis/log-"));
    assert!(stdout.contains("seq: 1"));
    assert!(stdout.contains("opted in: true"));
}
