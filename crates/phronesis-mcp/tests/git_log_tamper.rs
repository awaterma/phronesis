//! Black-box tamper tests for the git-anchored action log (lane `attack`).
//!
//! Every test builds a real git repository in a temp dir, opts in through
//! `.phronesis/scope.json`, produces log entries through the real binary
//! (`phr-mcp pre-check`), performs one attack with ordinary shell-level means
//! (file edits, git plumbing), and asserts what `phr-mcp log verify`,
//! `log push` and `log verify --remote` report.
//!
//! Three kinds of assertion appear:
//! - a spec promise that holds: the attack is detected;
//! - a limit the spec states (or one it does not state, named as such): the
//!   attack is asserted NOT detected, with a comment naming the limit;
//! - a spec promise that does not hold: the test asserts the promise and is
//!   `#[ignore = "FINDING: ..."]`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The branch the project at `root` chains into, as `log status` prints it.
fn log_ref(root: &Path) -> String {
    let (_, out) = phr(root, &["log", "status"]);
    out.lines()
        .find_map(|line| line.strip_prefix("ref: "))
        .unwrap_or_else(|| panic!("no ref line: {out}"))
        .to_string()
}

// ─────────────────────────────────────────────────────────────────────
// Fixture
// ─────────────────────────────────────────────────────────────────────

fn git(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git runs")
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git_ok(dir.path(), &["init", "-q"]);
    git_ok(dir.path(), &["config", "user.email", "test@test"]);
    git_ok(dir.path(), &["config", "user.name", "test"]);
    dir
}

/// A repository with one project commit (needed for worktrees and for a
/// non-chain commit to point the ref at).
fn init_repo_with_commit() -> tempfile::TempDir {
    let dir = init_repo();
    std::fs::write(dir.path().join("README.md"), "x").unwrap();
    git_ok(dir.path(), &["add", "README.md"]);
    git_ok(dir.path(), &["commit", "-q", "-m", "init"]);
    dir
}

fn bare_remote(protected: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git_ok(dir.path(), &["init", "--bare", "-q"]);
    if protected {
        git_ok(
            dir.path(),
            &["config", "receive.denyNonFastForwards", "true"],
        );
        git_ok(dir.path(), &["config", "receive.denyDeletes", "true"]);
    }
    dir
}

fn write_project_config(root: &Path, git_log: bool) {
    let ep = root.join(".phronesis");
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
    std::fs::write(
        ep.join("scope.json"),
        format!(r#"{{"version":1,"git_log":{git_log}}}"#),
    )
    .unwrap();
}

fn opt_in(root: &Path) {
    write_project_config(root, true);
}

fn log_file(root: &Path) -> PathBuf {
    root.join(".phronesis").join("log.jsonl")
}

fn marker(root: &Path) -> PathBuf {
    root.join(".phronesis").join("git_log_state.json")
}

/// One real hook invocation; returns (exit, stderr).
fn hook(root: &Path, file_path: &str) -> (i32, String) {
    let payload = format!(
        r#"{{"tool_name":"Edit","tool_input":{{"file_path":"{file_path}","old_string":"a","new_string":"b"}}}}"#
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
        .arg("pre-check")
        .env("PHRONESIS_PROJECT_ROOT", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pre-check");
    let mut stdin = child.stdin.take().unwrap();
    let _ = stdin.write_all(payload.as_bytes());
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// `n` appends through the real hook, each naming `src/f<start+i>.rs`.
fn append_from(root: &Path, start: usize, n: usize) {
    for i in start..start + n {
        let (code, stderr) = hook(root, &format!("src/f{i}.rs"));
        assert_eq!(code, 0, "pre-check failed: {stderr}");
    }
}

fn append(root: &Path, n: usize) {
    append_from(root, 0, n);
}

fn phr(root: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
        .args(args)
        .env("PHRONESIS_PROJECT_ROOT", root)
        .output()
        .expect("spawn phr-mcp");
    (
        out.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

fn verify(root: &Path) -> (i32, String) {
    phr(root, &["log", "verify"])
}

fn verify_remote(root: &Path) -> (i32, String) {
    phr(root, &["log", "verify", "--remote", "origin"])
}

fn push(root: &Path) -> (i32, String) {
    phr(root, &["log", "push", "origin"])
}

fn assert_clean(root: &Path) {
    let (code, out) = verify(root);
    assert_eq!(code, 0, "expected a clean verify: {out}");
    assert!(out.contains("OK"), "{out}");
}

fn assert_detected(root: &Path, kind: &str) {
    let (code, out) = verify(root);
    assert_eq!(code, 1, "expected verify to fail with {kind}: {out}");
    assert!(out.contains(kind), "expected {kind}: {out}");
}

fn lines(root: &Path) -> Vec<String> {
    std::fs::read_to_string(log_file(root))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

fn write_lines(root: &Path, ls: &[String]) {
    let body = if ls.is_empty() {
        String::new()
    } else {
        format!("{}\n", ls.join("\n"))
    };
    std::fs::write(log_file(root), body).unwrap();
}

/// A plausible forged entry: a real line with its file path changed.
fn forge(line: &str) -> String {
    let forged = line.replacen("src/f", "src/innocent_", 1);
    assert_ne!(forged, line, "line has no file path to forge: {line}");
    forged
}

/// Chain commits, oldest first.
fn chain(root: &Path, reference: &str) -> Vec<String> {
    git_ok(root, &["rev-list", "--reverse", reference])
        .lines()
        .map(str::to_string)
        .collect()
}

fn head_of(dir: &Path, reference: &str) -> Option<String> {
    let out = git(dir, &["rev-parse", "--verify", "-q", reference]);
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn empty_tree(root: &Path) -> String {
    let out = Command::new("git")
        .arg("mktree")
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// A chain commit made by hand with git plumbing, exactly in the spec's
/// format — what any attacker with a shell can do.
fn craft_commit(root: &Path, parent: Option<&str>, seq: usize, entry: &str) -> String {
    let message = format!(
        "phronesis-log {seq}\n\n{entry}\n\nPhronesis-Seq: {seq}\nPhronesis-Entry-Sha256: {}\nPhronesis-Head: none\n",
        sha256_hex(entry)
    );
    let date = format!("@{} +0000", 1_700_000_000 + seq);
    let mut cmd = Command::new("git");
    cmd.arg("commit-tree").arg(empty_tree(root));
    if let Some(p) = parent {
        cmd.arg("-p").arg(p);
    }
    let mut child = cmd
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "phronesis")
        .env("GIT_AUTHOR_EMAIL", "phronesis@localhost")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_NAME", "phronesis")
        .env("GIT_COMMITTER_EMAIL", "phronesis@localhost")
        .env("GIT_COMMITTER_DATE", &date)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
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

/// Craft commits for `entries` on top of `parent`, numbering from
/// `first_seq`; returns the new head.
fn craft_chain(root: &Path, parent: Option<&str>, first_seq: usize, entries: &[String]) -> String {
    let mut head = parent.map(str::to_string);
    for (i, entry) in entries.iter().enumerate() {
        head = Some(craft_commit(root, head.as_deref(), first_seq + i, entry));
    }
    head.expect("at least one entry")
}

/// The consistent local rewrite: keep the first `keep` entries, replace the
/// rest with forged ones, and write a matching file. Returns the new head.
fn rebuild_from(root: &Path, keep: usize) -> String {
    let original = lines(root);
    let shas = chain(root, &log_ref(root));
    let forged: Vec<String> = original[keep..].iter().map(|l| forge(l)).collect();
    let parent = keep.checked_sub(1).map(|i| shas[i].as_str());
    let head = craft_chain(root, parent, keep + 1, &forged);
    git_ok(root, &["update-ref", &log_ref(root), &head]);
    let mut new_file = original[..keep].to_vec();
    new_file.extend(forged);
    write_lines(root, &new_file);
    head
}

/// A governed, opted-in repo with `n` chained entries, verifying clean.
fn chained(n: usize) -> tempfile::TempDir {
    let dir = init_repo();
    opt_in(dir.path());
    append(dir.path(), n);
    assert_eq!(chain(dir.path(), &log_ref(dir.path())).len(), n);
    assert_clean(dir.path());
    dir
}

/// As `chained`, plus a remote `origin` the chain has been pushed to.
fn chained_and_pushed(n: usize, protected: bool) -> (tempfile::TempDir, tempfile::TempDir) {
    let dir = chained(n);
    let remote = bare_remote(protected);
    git_ok(
        dir.path(),
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    let (code, out) = push(dir.path());
    assert_eq!(code, 0, "initial push failed: {out}");
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("EQUAL"), "{out}");
    (dir, remote)
}

// ─────────────────────────────────────────────────────────────────────
// File-only attacks (spec claim 2: all detected)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn editing_a_middle_line_is_detected() {
    let dir = chained(5);
    let mut ls = lines(dir.path());
    ls[2] = forge(&ls[2]);
    write_lines(dir.path(), &ls);
    assert_detected(dir.path(), "LINE_CHANGED");
}

#[test]
fn editing_the_last_line_is_detected() {
    let dir = chained(5);
    let mut ls = lines(dir.path());
    ls[4] = forge(&ls[4]);
    write_lines(dir.path(), &ls);
    assert_detected(dir.path(), "LINE_CHANGED");
}

#[test]
fn deleting_the_last_lines_is_detected() {
    let dir = chained(5);
    let ls = lines(dir.path());
    write_lines(dir.path(), &ls[..3]);
    assert_detected(dir.path(), "LINE_MISSING");
}

#[test]
fn deleting_the_first_lines_is_detected() {
    let dir = chained(5);
    let ls = lines(dir.path());
    write_lines(dir.path(), &ls[2..]);
    assert_detected(dir.path(), "LINE_MISSING");
}

#[test]
fn truncating_the_file_to_empty_is_detected() {
    let dir = chained(4);
    write_lines(dir.path(), &[]);
    assert_detected(dir.path(), "LINE_MISSING");
}

#[test]
fn deleting_the_file_is_detected() {
    let dir = chained(4);
    std::fs::remove_file(log_file(dir.path())).unwrap();
    assert_detected(dir.path(), "FILE_MISSING");
}

#[test]
fn appending_a_forged_line_to_the_file_only_is_detected() {
    let dir = chained(3);
    let mut ls = lines(dir.path());
    ls.push(forge(&ls[2]));
    write_lines(dir.path(), &ls);
    assert_detected(dir.path(), "LINE_EXTRA");
}

#[test]
fn replaying_a_real_line_is_detected() {
    // Duplicate a genuine entry: same bytes, so its own hash is valid.
    let dir = chained(3);
    let mut ls = lines(dir.path());
    ls.insert(2, ls[1].clone());
    write_lines(dir.path(), &ls);
    assert_detected(dir.path(), "LINE_EXTRA");
}

#[test]
fn swapping_two_lines_is_detected() {
    let dir = chained(4);
    let mut ls = lines(dir.path());
    ls.swap(1, 2);
    write_lines(dir.path(), &ls);
    let (code, out) = verify(dir.path());
    assert_eq!(code, 1, "reorder not detected: {out}");
    assert!(out.contains("MISMATCH"), "{out}");
}

// ─────────────────────────────────────────────────────────────────────
// Ref attacks
// ─────────────────────────────────────────────────────────────────────

#[test]
fn deleting_the_ref_is_detected() {
    let dir = chained(3);
    git_ok(dir.path(), &["update-ref", "-d", &log_ref(dir.path())]);
    assert_detected(dir.path(), "REF_MISSING");
}

#[test]
fn rolling_the_ref_back_without_touching_the_file_is_detected() {
    let dir = chained(5);
    let shas = chain(dir.path(), &log_ref(dir.path()));
    git_ok(dir.path(), &["update-ref", &log_ref(dir.path()), &shas[2]]);
    assert_detected(dir.path(), "LINE_EXTRA");
}

#[test]
fn pointing_the_ref_at_a_project_commit_is_detected() {
    let dir = init_repo_with_commit();
    opt_in(dir.path());
    append(dir.path(), 2);
    let project_head = git_ok(dir.path(), &["rev-parse", "HEAD"]);
    git_ok(
        dir.path(),
        &["update-ref", &log_ref(dir.path()), &project_head],
    );
    assert_detected(dir.path(), "CHAIN_BROKEN");
}

#[test]
fn a_hand_made_commit_whose_trailer_lies_is_detected() {
    // Append a commit whose body says one thing and whose Entry-Sha256
    // trailer says another, plus the matching file line.
    let dir = chained(2);
    let parent = head_of(dir.path(), &log_ref(dir.path())).unwrap();
    let mut ls = lines(dir.path());
    let entry = forge(&ls[1]);
    let message = format!(
        "phronesis-log 3\n\n{entry}\n\nPhronesis-Seq: 3\nPhronesis-Entry-Sha256: {}\nPhronesis-Head: none\n",
        sha256_hex("something else")
    );
    let mut child = Command::new("git")
        .args(["commit-tree", &empty_tree(dir.path()), "-p", &parent])
        .current_dir(dir.path())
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
    let sha = String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout)
        .trim()
        .to_string();
    git_ok(dir.path(), &["update-ref", &log_ref(dir.path()), &sha]);
    ls.push(entry);
    write_lines(dir.path(), &ls);
    assert_detected(dir.path(), "CHAIN_BROKEN");
}

// ─────────────────────────────────────────────────────────────────────
// Consistent local rewrites (spec limit 1: not detected locally)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn limit_rollback_of_ref_and_file_together_is_not_detected_locally() {
    // Stated limit 1: ref and file rewritten together, consistently, are not
    // detected until compared with a remote.
    let dir = chained(5);
    let shas = chain(dir.path(), &log_ref(dir.path()));
    let ls = lines(dir.path());
    git_ok(dir.path(), &["update-ref", &log_ref(dir.path()), &shas[2]]);
    write_lines(dir.path(), &ls[..3]);
    assert_clean(dir.path());
}

#[test]
fn limit_rebuilding_the_chain_from_an_earlier_point_is_not_detected_locally() {
    // Stated limit 1.
    let dir = chained(5);
    rebuild_from(dir.path(), 2);
    assert_clean(dir.path());
    assert!(lines(dir.path())[4].contains("src/innocent_"));
}

#[test]
fn limit_forging_a_whole_new_chain_and_file_is_not_detected_locally() {
    // Stated limit 1, from seq 1.
    let dir = chained(4);
    rebuild_from(dir.path(), 0);
    assert_clean(dir.path());
}

#[test]
fn limit_deleting_ref_and_file_then_letting_the_hook_start_afresh_is_not_detected() {
    // Stated limit 1, with no git plumbing beyond one `update-ref -d`: the
    // hook itself builds a fresh, self-consistent chain from seq 1.
    let dir = chained(4);
    git_ok(dir.path(), &["update-ref", "-d", &log_ref(dir.path())]);
    std::fs::remove_file(log_file(dir.path())).unwrap();
    append_from(dir.path(), 100, 2);
    assert_eq!(chain(dir.path(), &log_ref(dir.path())).len(), 2);
    assert_clean(dir.path());
}

#[test]
fn limit_appending_a_forged_entry_to_both_file_and_chain_is_not_detected() {
    // Not stated in the spec, a corollary of limit 1 that also survives a
    // remote: entries carry no authentication, so anyone with the shell can
    // add a well-formed entry (commit + line). It is a fast-forward, so a
    // later push is accepted and `verify --remote` reports AHEAD/EQUAL.
    let (dir, _remote) = chained_and_pushed(2, true);
    let mut ls = lines(dir.path());
    let parent = head_of(dir.path(), &log_ref(dir.path())).unwrap();
    let entry = forge(&ls[1]);
    let head = craft_commit(dir.path(), Some(&parent), 3, &entry);
    git_ok(dir.path(), &["update-ref", &log_ref(dir.path()), &head]);
    ls.push(entry);
    write_lines(dir.path(), &ls);
    assert_clean(dir.path());
    let (code, out) = push(dir.path());
    assert_eq!(code, 0, "{out}");
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("EQUAL"), "{out}");
}

// ─────────────────────────────────────────────────────────────────────
// Attacks the spec says are detected but are not (FINDINGS)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn faking_a_rotation_hides_removed_leading_lines() {
    // Claim 2: a removed line is detected. Creating an empty `log.jsonl.1`
    // makes verify count any shortfall as "not on disk" instead.
    let dir = chained(5);
    let ls = lines(dir.path());
    write_lines(dir.path(), &ls[3..]);
    std::fs::write(log_file(dir.path()).with_extension("jsonl.1"), "").unwrap();
    let (code, out) = verify(dir.path());
    assert_eq!(code, 1, "removed lines hidden as rotation: {out}");
}

#[test]
fn faking_a_rotation_hides_a_truncated_file() {
    // Claim 2: a truncated file is detected.
    let dir = chained(5);
    write_lines(dir.path(), &[]);
    std::fs::write(log_file(dir.path()).with_extension("jsonl.1"), "").unwrap();
    let (code, out) = verify(dir.path());
    assert_eq!(code, 1, "whole log hidden as rotation: {out}");
}

/// Replace chain commit `index` (0-based) with a forged commit having the
/// same parent, via `git replace`; the ref itself is never touched.
fn replace_entry(root: &Path, index: usize) {
    let shas = chain(root, &log_ref(root));
    let mut ls = lines(root);
    let forged = forge(&ls[index]);
    let parent = index.checked_sub(1).map(|i| shas[i].as_str());
    let fake = craft_commit(root, parent, index + 1, &forged);
    git_ok(root, &["replace", &shas[index], &fake]);
    ls[index] = forged;
    write_lines(root, &ls);
}

#[test]
fn git_replace_hides_an_edited_middle_line() {
    // FIXED: every git subprocess the chain uses
    // (`git_log::git_command`) sets `GIT_NO_REPLACE_OBJECTS=1`, so `git
    // cat-file` (and everything else) reads the real commit, never a
    // `refs/replace/*` stand-in. The ref is untouched, so this is not limit
    // 1 either (no rewrite of the ref) — the chain's real commit still
    // holds the original line, and verify now reads it rather than the
    // replacement.
    let dir = chained(5);
    let head_before = head_of(dir.path(), &log_ref(dir.path()));
    replace_entry(dir.path(), 2);
    assert_eq!(
        head_of(dir.path(), &log_ref(dir.path())),
        head_before,
        "ref untouched"
    );
    let (code, out) = verify(dir.path());
    assert_eq!(code, 1, "edited line hidden by git replace: {out}");
    assert!(out.contains("LINE_CHANGED"), "{out}");
}

#[test]
fn limit_git_replace_after_a_push_is_not_seen_by_verify_remote() {
    // Stated limit: `verify --remote` only ever compares the two chains'
    // *head commit* (by sha, then by ancestry) — it never walks or
    // re-reads chain content. A `git replace` of a non-head commit moves no
    // ref, so the head comparison is unaffected and this still reports
    // EQUAL, even though plain `verify` (fixed above) now detects the
    // replacement directly against the chain it is supposed to describe.
    let (dir, _remote) = chained_and_pushed(5, true);
    replace_entry(dir.path(), 2);
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("EQUAL"), "{out}");
    // Local verify is unaffected by the remote comparison and catches it.
    let (code, out) = verify(dir.path());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("LINE_CHANGED"), "{out}");
}

// ─────────────────────────────────────────────────────────────────────
// Switching the opt-in off (sticky rule)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn switching_git_log_off_alone_keeps_the_chain_in_force() {
    let dir = chained(3);
    write_project_config(dir.path(), false);
    let mut ls = lines(dir.path());
    ls[1] = forge(&ls[1]);
    write_lines(dir.path(), &ls);
    assert_detected(dir.path(), "LINE_CHANGED");
    // And the hook keeps chaining new entries.
    append_from(dir.path(), 10, 1);
    assert_eq!(chain(dir.path(), &log_ref(dir.path())).len(), 4);
}

#[test]
fn deleting_only_the_marker_keeps_the_chain_in_force_while_scope_asks() {
    // FIXED: stickiness is no longer witnessed by a project-local marker
    // file that the same user can delete (`.phronesis/git_log_state.json`);
    // `git_log::enabled` derives it straight from the chain ref's own
    // existence on disk, so there is nothing here to delete.
    let dir = chained(3);
    assert!(
        !marker(dir.path()).exists(),
        "no on-disk marker file — stickiness comes from the chain ref itself"
    );
    let mut ls = lines(dir.path());
    ls[1] = forge(&ls[1]);
    write_lines(dir.path(), &ls);
    assert_detected(dir.path(), "LINE_CHANGED");
}

#[test]
fn switching_off_and_deleting_the_marker_disables_verify() {
    // FIXED: this used to be a FINDING — a project-local marker file
    // witnessed stickiness and the same user who can edit scope.json could
    // delete it too. `git_log::enabled` now treats the chain ref itself as
    // the witness, so there is no marker file left to delete, and turning
    // scope.json off cannot disable verify while the ref still exists.
    let dir = chained(3);
    assert!(!marker(dir.path()).exists());
    write_project_config(dir.path(), false);
    let mut ls = lines(dir.path());
    ls[1] = forge(&ls[1]);
    write_lines(dir.path(), &ls);
    assert!(
        head_of(dir.path(), &log_ref(dir.path())).is_some(),
        "chain ref still exists"
    );
    assert_detected(dir.path(), "LINE_CHANGED");
}

#[test]
fn switching_off_and_deleting_the_marker_disables_verify_remote() {
    // FIXED (see above): claims 3 and the sticky rule hold — a rolled-back
    // chain is reported BEHIND even after scope.json stops asking, because
    // stickiness no longer depends on a deletable marker file.
    let (dir, _remote) = chained_and_pushed(4, true);
    let shas = chain(dir.path(), &log_ref(dir.path()));
    git_ok(dir.path(), &["update-ref", &log_ref(dir.path()), &shas[1]]);
    write_project_config(dir.path(), false);
    assert!(!marker(dir.path()).exists());
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 1, "rollback hidden by switching off: {out}");
    assert!(out.contains("BEHIND"), "{out}");
}

#[test]
fn switching_off_and_deleting_the_marker_keeps_chaining_new_entries() {
    // FIXED: the same sticky-by-ref fix keeps the hook chaining later
    // appends too, not just `verify`.
    let dir = chained(2);
    write_project_config(dir.path(), false);
    assert!(!marker(dir.path()).exists());
    append_from(dir.path(), 10, 2);
    assert_eq!(lines(dir.path()).len(), 4);
    assert_eq!(chain(dir.path(), &log_ref(dir.path())).len(), 4);
}

// ─────────────────────────────────────────────────────────────────────
// Making the chain append fail, then cleaning up
// ─────────────────────────────────────────────────────────────────────

#[test]
fn limit_blocking_chain_appends_then_removing_the_unchained_lines_is_not_detected() {
    // Not a stated limit: a failed chain append is fail-open by design
    // (spec, "The chain"). A stale lock file makes every `update-ref` fail;
    // the hook still exits 0, the lines go to the file only, and verify
    // would report them as LINE_EXTRA — until the attacker deletes them and
    // the lock, after which nothing records that they ever existed.
    let dir = chained(2);
    let lock = dir
        .path()
        .join(format!(".git/{}.lock", log_ref(dir.path())));
    std::fs::write(&lock, "").unwrap();
    for i in 0..2 {
        let (code, stderr) = hook(dir.path(), &format!("src/secret{i}.rs"));
        assert_eq!(code, 0, "hook is fail-open: {stderr}");
    }
    assert_eq!(chain(dir.path(), &log_ref(dir.path())).len(), 2);
    assert_detected(dir.path(), "LINE_EXTRA");
    let ls = lines(dir.path());
    write_lines(dir.path(), &ls[..2]);
    std::fs::remove_file(&lock).unwrap();
    assert_clean(dir.path());
}

// ─────────────────────────────────────────────────────────────────────
// Does the hook itself ever notice?
// ─────────────────────────────────────────────────────────────────────

#[test]
fn the_hook_does_not_notice_an_edited_log() {
    // The spec builds no fail-closed policy; only `log verify` detects.
    let dir = chained(3);
    let mut ls = lines(dir.path());
    ls[1] = forge(&ls[1]);
    write_lines(dir.path(), &ls);
    let (code, stderr) = hook(dir.path(), "src/after.rs");
    assert_eq!(code, 0, "{stderr}");
    assert!(!stderr.contains("MISMATCH"), "{stderr}");
    assert_eq!(
        chain(dir.path(), &log_ref(dir.path())).len(),
        4,
        "still chains"
    );
    assert_detected(dir.path(), "LINE_CHANGED");
}

#[test]
fn the_hook_does_not_notice_a_deleted_ref_and_starts_a_new_chain() {
    let dir = chained(3);
    git_ok(dir.path(), &["update-ref", "-d", &log_ref(dir.path())]);
    let (code, stderr) = hook(dir.path(), "src/after.rs");
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        chain(dir.path(), &log_ref(dir.path())).len(),
        1,
        "fresh chain at seq 1"
    );
    // verify still sees the four file lines against a one-entry chain.
    let (code, out) = verify(dir.path());
    assert_eq!(code, 1, "{out}");
}

#[test]
fn the_hook_warns_but_passes_when_the_chain_append_fails() {
    let dir = chained(1);
    std::fs::write(
        dir.path()
            .join(format!(".git/{}.lock", log_ref(dir.path()))),
        "",
    )
    .unwrap();
    let (code, stderr) = hook(dir.path(), "src/after.rs");
    assert_eq!(code, 0);
    assert!(!stderr.trim().is_empty(), "a warning is printed to stderr");
}

// ─────────────────────────────────────────────────────────────────────
// Remote with receive.denyNonFastForwards + receive.denyDeletes
// ─────────────────────────────────────────────────────────────────────

fn remote_head(remote: &Path) -> Option<String> {
    let refs = git_ok(
        remote,
        &[
            "for-each-ref",
            "--format=%(objectname)",
            "refs/heads/phronesis/",
        ],
    );
    assert!(refs.lines().count() <= 1, "one chain expected: {refs}");
    refs.lines().next().map(str::to_string)
}

#[test]
fn protected_remote_rollback_is_refused_and_reported_behind() {
    let (dir, remote) = chained_and_pushed(4, true);
    let pushed = remote_head(remote.path());
    let shas = chain(dir.path(), &log_ref(dir.path()));
    git_ok(dir.path(), &["update-ref", &log_ref(dir.path()), &shas[1]]);
    let (code, out) = push(dir.path());
    assert_eq!(code, 1, "{out}");
    assert_eq!(remote_head(remote.path()), pushed);
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("BEHIND"), "{out}");
}

#[test]
fn protected_remote_rollback_with_matching_file_is_reported_behind() {
    // Locally clean (limit 1); the remote comparison catches it (claim 3).
    let (dir, remote) = chained_and_pushed(4, true);
    let shas = chain(dir.path(), &log_ref(dir.path()));
    let ls = lines(dir.path());
    git_ok(dir.path(), &["update-ref", &log_ref(dir.path()), &shas[1]]);
    write_lines(dir.path(), &ls[..2]);
    assert_clean(dir.path());
    let (code, out) = push(dir.path());
    assert_eq!(code, 1, "{out}");
    assert_eq!(remote_head(remote.path()), Some(shas[3].clone()));
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("BEHIND"), "{out}");
}

#[test]
fn protected_remote_rebuilt_chain_is_refused_and_reported_diverged() {
    let (dir, remote) = chained_and_pushed(4, true);
    let pushed = remote_head(remote.path());
    rebuild_from(dir.path(), 2);
    assert_clean(dir.path());
    let (code, out) = push(dir.path());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("PUSH_REFUSED"), "{out}");
    assert_eq!(remote_head(remote.path()), pushed);
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("DIVERGED"), "{out}");
}

#[test]
fn protected_remote_forged_whole_chain_is_refused_and_reported_diverged() {
    let (dir, remote) = chained_and_pushed(3, true);
    let pushed = remote_head(remote.path());
    rebuild_from(dir.path(), 0);
    let (code, out) = push(dir.path());
    assert_eq!(code, 1, "{out}");
    assert_eq!(remote_head(remote.path()), pushed);
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("DIVERGED"), "{out}");
}

#[test]
fn protected_remote_deleted_local_ref_is_reported() {
    let (dir, remote) = chained_and_pushed(3, true);
    let pushed = remote_head(remote.path());
    git_ok(dir.path(), &["update-ref", "-d", &log_ref(dir.path())]);
    let (code, out) = push(dir.path());
    assert_eq!(code, 1, "{out}");
    assert_eq!(remote_head(remote.path()), pushed);
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("BEHIND"), "{out}");
}

// git's receive-pack applies receive.denyNonFastForwards and
// receive.denyDeletes only to `refs/heads/*`. The chain ref now lives at
// `refs/heads/phronesis/log-<id>` precisely so a "protected" remote really does protect
// it: a hand `git push --force` or a hand ref deletion is refused by the
// remote itself, not merely by the local `phr-mcp log push` client
// declining to force.

#[test]
fn protected_remote_refuses_a_hand_forced_push() {
    // Claim 4: a remote that refuses non-fast-forward updates rejects a push
    // of a rewritten chain.
    let (dir, remote) = chained_and_pushed(4, true);
    let pushed = remote_head(remote.path());
    rebuild_from(dir.path(), 1);
    let out = git(
        dir.path(),
        &[
            "push",
            "--force",
            "origin",
            &format!("+{0}:{0}", log_ref(dir.path())),
        ],
    );
    assert!(!out.status.success(), "forced push accepted");
    assert_eq!(remote_head(remote.path()), pushed);
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("DIVERGED"), "{out}");
}

#[test]
fn protected_remote_refuses_a_hand_deletion_of_the_ref() {
    // Claim 4: a remote that refuses deletions keeps the pushed chain.
    let (dir, remote) = chained_and_pushed(2, true);
    let pushed = remote_head(remote.path());
    let out = git(
        dir.path(),
        &["push", "origin", &format!(":{}", log_ref(dir.path()))],
    );
    assert!(!out.status.success(), "remote deletion accepted");
    assert_eq!(remote_head(remote.path()), pushed);
}

#[test]
fn protected_remote_rejection_of_log_push_comes_from_the_remote_itself() {
    // Now that the ref lives under refs/heads/*, telling the git *client* to
    // force no longer helps: the protected remote itself refuses the
    // rewritten chain, both through `phr-mcp log push` (which never forces)
    // and through a hand-forced `git push`.
    let (dir, remote) = chained_and_pushed(3, true);
    let pushed = remote_head(remote.path());
    rebuild_from(dir.path(), 1);
    let (code, out) = push(dir.path());
    assert_eq!(code, 1, "{out}");
    let out = git(
        dir.path(),
        &[
            "push",
            "--force",
            "origin",
            &format!("+{0}:{0}", log_ref(dir.path())),
        ],
    );
    assert!(
        !out.status.success(),
        "remote accepted a forced push: {out:?}"
    );
    assert_eq!(remote_head(remote.path()), pushed);
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("DIVERGED"), "{out}");
}

#[test]
fn limit_removing_entries_appended_after_the_last_push_leaves_no_trace() {
    // Stated limit 2: the unpushed tail can be rolled back with the file;
    // local verify is clean and the remote still EQUALs the local head.
    let (dir, remote) = chained_and_pushed(3, true);
    let pushed = remote_head(remote.path()).unwrap();
    let ls = lines(dir.path());
    append_from(dir.path(), 50, 3);
    git_ok(dir.path(), &["update-ref", &log_ref(dir.path()), &pushed]);
    write_lines(dir.path(), &ls);
    assert_clean(dir.path());
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("EQUAL"), "{out}");
}

#[test]
fn limit_repointing_the_remote_url_defeats_verify_remote() {
    // Not a stated limit: the remote is named by the local git config, which
    // the same shell controls. Point `origin` at a fresh bare repo, push the
    // rebuilt chain there, and the comparison is against the attacker's copy.
    let (dir, remote) = chained_and_pushed(4, true);
    let pushed = remote_head(remote.path());
    rebuild_from(dir.path(), 1);
    let decoy = bare_remote(true);
    git_ok(
        dir.path(),
        &[
            "remote",
            "set-url",
            "origin",
            decoy.path().to_str().unwrap(),
        ],
    );
    let (code, out) = push(dir.path());
    assert_eq!(code, 0, "{out}");
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("EQUAL"), "{out}");
    assert_eq!(remote_head(remote.path()), pushed, "real remote intact");
}

// ─────────────────────────────────────────────────────────────────────
// Remote without protection (spec limit 3)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn limit_unprotected_remote_accepts_a_hand_forced_push() {
    // Stated limit 3: a remote that allows forced updates gives no
    // protection. After the forced push, verify --remote is EQUAL.
    let (dir, remote) = chained_and_pushed(4, false);
    let new_head = rebuild_from(dir.path(), 1);
    // phr-mcp itself never forces.
    let (code, out) = push(dir.path());
    assert_eq!(code, 1, "{out}");
    let out = git(
        dir.path(),
        &[
            "push",
            "--force",
            "origin",
            &format!("+{0}:{0}", log_ref(dir.path())),
        ],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(remote_head(remote.path()), Some(new_head));
    assert_clean(dir.path());
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("EQUAL"), "{out}");
}

#[test]
fn limit_unprotected_remote_ref_deleted_by_hand_then_ordinary_push_of_a_forged_chain() {
    // Stated limit 3. Deleting the remote ref is reported (NO_REMOTE_CHAIN)
    // until the attacker pushes again; then `phr-mcp log push`, which never
    // forces, recreates it with the forged chain and all is EQUAL.
    let (dir, remote) = chained_and_pushed(3, false);
    let out = git(
        dir.path(),
        &["push", "origin", &format!(":{}", log_ref(dir.path()))],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(remote_head(remote.path()), None);
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("NO_REMOTE_CHAIN"), "{out}");

    rebuild_from(dir.path(), 0);
    let (code, out) = push(dir.path());
    assert_eq!(code, 0, "{out}");
    let (code, out) = verify_remote(dir.path());
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("EQUAL"), "{out}");
}

// ─────────────────────────────────────────────────────────────────────
// Linked work trees
// ─────────────────────────────────────────────────────────────────────

fn main_and_linked() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
    let dir = init_repo_with_commit();
    let parent = tempfile::tempdir().unwrap();
    let wt = parent.path().join("wt");
    git_ok(
        dir.path(),
        &[
            "worktree",
            "add",
            "-q",
            wt.to_str().unwrap(),
            "-b",
            "wt-branch",
        ],
    );
    opt_in(dir.path());
    opt_in(&wt);
    append(dir.path(), 3);
    append_from(&wt, 20, 3);
    assert_clean(dir.path());
    assert_clean(&wt);
    (dir, parent, wt)
}

#[test]
fn tampering_in_a_linked_work_tree_does_not_disturb_the_main_one() {
    let (dir, _parent, wt) = main_and_linked();
    let reference = log_ref(&wt);
    assert_ne!(reference, log_ref(dir.path()));
    let mut ls = lines(&wt);
    ls[1] = forge(&ls[1]);
    write_lines(&wt, &ls);
    git_ok(&wt, &["update-ref", "-d", &reference]);
    assert_detected(&wt, "REF_MISSING");
    assert_clean(dir.path());
}

#[test]
fn tampering_in_the_main_work_tree_does_not_disturb_a_linked_one() {
    let (dir, _parent, wt) = main_and_linked();
    let ls = lines(dir.path());
    write_lines(dir.path(), &ls[..1]);
    assert_detected(dir.path(), "LINE_MISSING");
    assert_clean(&wt);
}

#[test]
fn a_linked_work_tree_cannot_be_passed_off_with_the_main_chain() {
    // Point the linked work tree's ref at the main chain and copy the main
    // log over: a consistent rewrite (limit 1), so locally clean.
    let (dir, _parent, wt) = main_and_linked();
    let reference = log_ref(&wt);
    let main_head = head_of(dir.path(), &log_ref(dir.path())).unwrap();
    git_ok(&wt, &["update-ref", &reference, &main_head]);
    std::fs::copy(log_file(dir.path()), log_file(&wt)).unwrap();
    assert_clean(&wt);
}

// ─────────────────────────────────────────────────────────────────────
// Cost of one append
// ─────────────────────────────────────────────────────────────────────

/// Per-append wall time for `n` hook calls; returns (mean, median, worst).
fn time_appends(git_log: bool, n: usize) -> (Duration, Duration, Duration) {
    let dir = init_repo();
    write_project_config(dir.path(), git_log);
    let mut times = Vec::with_capacity(n);
    for i in 0..n {
        let start = Instant::now();
        let (code, _) = hook(dir.path(), &format!("src/f{i}.rs"));
        times.push(start.elapsed());
        assert_eq!(code, 0);
    }
    assert_eq!(lines(dir.path()).len(), n);
    let chained = !git_ok(dir.path(), &["for-each-ref", "refs/heads/phronesis/"]).is_empty();
    assert_eq!(chained, git_log);
    let mean = times.iter().sum::<Duration>() / n as u32;
    times.sort();
    (mean, times[n / 2], times[n - 1])
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

#[test]
#[ignore = "measurement: run with --ignored --nocapture"]
fn measure_append_cost_with_chain_off_and_on() {
    const N: usize = 200;
    // Untimed warm-up: the first launch of a freshly linked binary on macOS
    // can stall for seconds (code-signature scan) and would land in
    // whichever series runs first.
    let warm = init_repo();
    write_project_config(warm.path(), true);
    hook(warm.path(), "src/warm.rs");
    for git_log in [false, true] {
        let (mean, median, worst) = time_appends(git_log, N);
        println!(
            "N={N} git_log={git_log}: mean {:.1} ms, median {:.1} ms, worst {:.1} ms",
            ms(mean),
            ms(median),
            ms(worst)
        );
    }
}

// ─────────────────────────────────────────────────────────────────────
// One chain per clone and per project
// ─────────────────────────────────────────────────────────────────────

#[test]
fn two_clones_push_their_own_chains_to_one_remote() {
    let source = init_repo_with_commit();
    let remote = bare_remote(true);
    let url = remote.path().to_str().unwrap();
    git_ok(source.path(), &["push", "-q", url, "HEAD:refs/heads/main"]);
    let clones = tempfile::tempdir().unwrap();
    let mut refs = Vec::new();
    for name in ["one", "two"] {
        git_ok(clones.path(), &["clone", "-q", "-b", "main", url, name]);
        let root = clones.path().join(name);
        opt_in(&root);
        // Different entries, so the chains cannot be equal by coincidence.
        append(&root, if name == "one" { 1 } else { 2 });
        let (code, out) = push(&root);
        assert_eq!(code, 0, "clone {name}: {out}");
        let (code, out) = verify_remote(&root);
        assert_eq!((code, out.contains("EQUAL")), (0, true), "{name}: {out}");
        refs.push(log_ref(&root));
    }
    assert_ne!(refs[0], refs[1]);
    // The first clone is still in step after the second one pushed.
    let (code, out) = verify_remote(&clones.path().join("one"));
    assert_eq!(code, 0, "{out}");
}

#[test]
fn projects_in_one_work_tree_do_not_share_a_chain() {
    let dir = chained(2);
    let sub = dir.path().join("packages/app");
    write_project_config(&sub, true);
    append(&sub, 3);
    assert_clean(dir.path());
    assert_clean(&sub);
    assert_ne!(log_ref(dir.path()), log_ref(&sub));
    assert_eq!(chain(dir.path(), &log_ref(dir.path())).len(), 2);
    assert_eq!(chain(dir.path(), &log_ref(&sub)).len(), 3);
}

#[test]
fn a_subdirectory_project_that_did_not_opt_in_is_not_chained() {
    let dir = chained(2);
    let sub = dir.path().join("packages/app");
    write_project_config(&sub, false);
    append(&sub, 2);
    assert_clean(dir.path());
    let (code, out) = verify(&sub);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("not enabled here"), "{out}");
}

#[test]
fn deleting_the_id_file_is_detected_while_opted_in() {
    let dir = chained(3);
    std::fs::remove_file(dir.path().join(".git/phronesis-log-id")).unwrap();
    assert_detected(dir.path(), "REF_MISSING");
    // The next append starts a new chain, which lacks the earlier lines.
    append(dir.path(), 1);
    assert_detected(dir.path(), "LINE_EXTRA");
}

/// `log verify` must not start a process per entry. The wrapper counts the
/// git processes one run starts, for a short and a longer chain.
#[cfg(unix)]
#[test]
fn verify_starts_the_same_number_of_git_processes_for_any_length() {
    use std::os::unix::fs::PermissionsExt;
    let count = |entries: usize| -> usize {
        let dir = chained(entries);
        let bin = tempfile::tempdir().unwrap();
        let calls = bin.path().join("calls");
        let wrapper = bin.path().join("git");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\necho x >> '{}'\nPATH=${{PATH#*:}} exec git \"$@\"\n",
                calls.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}",
            bin.path().display(),
            std::env::var("PATH").unwrap()
        );
        let out = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
            .args(["log", "verify"])
            .env("PHRONESIS_PROJECT_ROOT", dir.path())
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        std::fs::read_to_string(&calls).unwrap().lines().count()
    };
    assert_eq!(count(2), count(12));
}
