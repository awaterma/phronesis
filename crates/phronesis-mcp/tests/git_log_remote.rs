//! Acceptance tests for the remote lane of the git-anchored append-only
//! action log (SPEC git-anchored append-only action log, "remote" lane).
//!
//! Fixtures are real `git init`/`git init --bare` repositories in temp
//! dirs. Appends go through the real `phr-mcp pre-check` hook path (same
//! as `tests/git_log.rs`); CLI cases (`log push`, `log verify --remote`)
//! drive the real built binary.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use phronesis_mcp::git_log;

// ─────────────────────────────────────────────────────────────────────
// Fixture helpers (duplicated from tests/git_log.rs — that file is core
// lane's and must not be edited by this lane)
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

fn init_bare_remote() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    assert!(git(dir.path(), &["init", "--bare", "-q"]).status.success());
    assert!(
        git(
            dir.path(),
            &["config", "receive.denyNonFastForwards", "true"]
        )
        .status
        .success()
    );
    assert!(
        git(dir.path(), &["config", "receive.denyDeletes", "true"])
            .status
            .success()
    );
    dir
}

fn add_remote(dir: &Path, name: &str, remote_path: &Path) {
    let out = git(dir, &["remote", "add", name, remote_path.to_str().unwrap()]);
    assert!(out.status.success(), "remote add failed: {out:?}");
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

fn run_pre_check(root: &Path, file_path: &str) -> i32 {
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

// ─────────────────────────────────────────────────────────────────────
// Crafting an independent, structurally-valid chain history by hand (to
// simulate a rebuilt or rolled-back chain without going through the real
// append path)
// ─────────────────────────────────────────────────────────────────────

fn empty_tree(root: &Path) -> String {
    let child = Command::new("git")
        .args(["mktree"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn entry_sha256(entry: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(entry.as_bytes()))
}

#[allow(clippy::too_many_arguments)]
fn craft_commit(
    root: &Path,
    tree: &str,
    parent: Option<&str>,
    seq: u64,
    entry: &str,
    unix_secs: u64,
) -> String {
    let message = format!(
        "phronesis-log {seq}\n\n{entry}\n\nPhronesis-Seq: {seq}\nPhronesis-Entry-Sha256: {}\nPhronesis-Head: none\n",
        entry_sha256(entry)
    );
    let date = format!("@{unix_secs} +0000");
    let mut cmd = Command::new("git");
    cmd.arg("commit-tree").arg(tree);
    if let Some(p) = parent {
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

fn force_set_ref(root: &Path, reference: &str, sha: &str) {
    assert!(
        git(root, &["update-ref", reference, sha]).status.success(),
        "update-ref failed"
    );
}

// ─────────────────────────────────────────────────────────────────────
// push, append, push again
// ─────────────────────────────────────────────────────────────────────

#[test]
fn push_then_append_then_push_again_lands_on_the_remote() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);

    let remote = init_bare_remote();
    add_remote(dir.path(), "origin", remote.path());

    let (code, stdout, stderr) = phr(dir.path(), &["log", "push", "origin"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    assert_eq!(run_pre_check(dir.path(), "src/b.rs"), 0);

    let (code2, stdout2, stderr2) = phr(dir.path(), &["log", "push", "origin"]);
    assert_eq!(code2, 0, "stdout={stdout2} stderr={stderr2}");

    let reference = git_log::ref_name(dir.path()).unwrap();
    let local_head = git_log::chain_head(dir.path(), &reference)
        .unwrap()
        .unwrap();
    let remote_rev = git(remote.path(), &["rev-parse", &reference]);
    assert!(remote_rev.status.success());
    let remote_head = String::from_utf8_lossy(&remote_rev.stdout)
        .trim()
        .to_string();
    assert_eq!(
        local_head, remote_head,
        "remote ref matches local after two pushes"
    );

    let (vcode, vstdout, _) = phr(dir.path(), &["log", "verify", "--remote", "origin"]);
    assert_eq!(vcode, 0, "stdout={vstdout}");
    assert!(vstdout.contains("EQUAL"), "stdout={vstdout}");
}

// ─────────────────────────────────────────────────────────────────────
// Same ref name on the remote (no renaming)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn push_uses_the_same_ref_name_on_the_remote() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);

    let remote = init_bare_remote();
    add_remote(dir.path(), "origin", remote.path());
    let (code, stdout, stderr) = phr(dir.path(), &["log", "push", "origin"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    let reference = git_log::ref_name(dir.path()).unwrap();
    assert!(reference.starts_with("refs/heads/phronesis/log-"));
    let out = git(remote.path(), &["show-ref", "--verify", &reference]);
    assert!(
        out.status.success(),
        "remote has no {reference}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// ─────────────────────────────────────────────────────────────────────
// A rebuilt chain is refused by the remote and reported DIVERGED
// ─────────────────────────────────────────────────────────────────────

#[test]
fn rebuilt_chain_is_refused_by_the_remote_and_reported_diverged() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);
    assert_eq!(run_pre_check(dir.path(), "src/b.rs"), 0);

    let remote = init_bare_remote();
    add_remote(dir.path(), "origin", remote.path());
    let (code, stdout, stderr) = phr(dir.path(), &["log", "push", "origin"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    let reference = git_log::ref_name(dir.path()).unwrap();

    // Rebuild the chain from scratch: a fresh, independent two-commit
    // history with the same seqs but different content/timestamps, so
    // none of its commits share an object with the pushed history.
    let tree = empty_tree(dir.path());
    let root1 = craft_commit(
        dir.path(),
        &tree,
        None,
        1,
        r#"{"ts":100,"kind":"hook","rebuilt":true,"n":1}"#,
        9_000_001,
    );
    let root2 = craft_commit(
        dir.path(),
        &tree,
        Some(&root1),
        2,
        r#"{"ts":101,"kind":"hook","rebuilt":true,"n":2}"#,
        9_000_002,
    );
    force_set_ref(dir.path(), &reference, &root2);

    // The remote refuses a non-fast-forward update.
    let (push_code, push_stdout, _push_stderr) = phr(dir.path(), &["log", "push", "origin"]);
    assert_eq!(push_code, 1, "stdout={push_stdout}");
    assert!(
        push_stdout.to_lowercase().contains("rejected")
            || push_stdout.to_lowercase().contains("fast-forward")
            || push_stdout.to_lowercase().contains("non-fast-forward"),
        "expected git's refusal message to be passed on, got: {push_stdout}"
    );

    let (vcode, vstdout, _) = phr(dir.path(), &["log", "verify", "--remote", "origin"]);
    assert_eq!(vcode, 1, "stdout={vstdout}");
    assert!(vstdout.contains("DIVERGED"), "stdout={vstdout}");
}

// ─────────────────────────────────────────────────────────────────────
// A rolled-back chain is reported BEHIND
// ─────────────────────────────────────────────────────────────────────

#[test]
fn rolled_back_chain_is_reported_behind() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);
    assert_eq!(run_pre_check(dir.path(), "src/b.rs"), 0);

    let remote = init_bare_remote();
    add_remote(dir.path(), "origin", remote.path());
    let (code, stdout, stderr) = phr(dir.path(), &["log", "push", "origin"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    let reference = git_log::ref_name(dir.path()).unwrap();
    let head = git_log::chain_head(dir.path(), &reference)
        .unwrap()
        .unwrap();
    let chain = git_log::read_chain(dir.path(), &reference).unwrap();
    assert_eq!(chain.len(), 2);
    let parent_sha = chain[0].sha.clone();
    assert_ne!(parent_sha, head);

    // Roll the local chain ref back to its own earlier state, without
    // pushing — the remote still has both entries.
    force_set_ref(dir.path(), &reference, &parent_sha);

    let (vcode, vstdout, _) = phr(dir.path(), &["log", "verify", "--remote", "origin"]);
    assert_eq!(vcode, 1, "stdout={vstdout}");
    assert!(vstdout.contains("BEHIND"), "stdout={vstdout}");
}

// ─────────────────────────────────────────────────────────────────────
// No chain on the remote at all
// ─────────────────────────────────────────────────────────────────────

#[test]
fn no_chain_on_the_remote_is_reported_no_remote_chain() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);

    let remote = init_bare_remote();
    add_remote(dir.path(), "origin", remote.path());
    // Deliberately never pushed.

    let (vcode, vstdout, _) = phr(dir.path(), &["log", "verify", "--remote", "origin"]);
    assert_eq!(vcode, 1, "stdout={vstdout}");
    assert!(vstdout.contains("NO_REMOTE_CHAIN"), "stdout={vstdout}");
}

// ─────────────────────────────────────────────────────────────────────
// A linked work tree pushes its own ref
// ─────────────────────────────────────────────────────────────────────

#[test]
fn a_linked_work_tree_pushes_its_own_ref() {
    let dir = init_git_repo();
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
    assert_eq!(run_pre_check(&wt_path, "src/wt.rs"), 0);

    let remote = init_bare_remote();
    // Remotes are stored in the shared common git dir config, so adding
    // one from the main work tree makes it visible from the linked one.
    add_remote(dir.path(), "origin", remote.path());

    let (code, stdout, stderr) = phr(&wt_path, &["log", "push", "origin"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    let wt_ref = git_log::ref_name(&wt_path).unwrap();
    assert!(wt_ref.starts_with("refs/heads/phronesis/log-"));
    let out = git(remote.path(), &["show-ref", "--verify", &wt_ref]);
    assert!(
        out.status.success(),
        "remote missing the work tree's own ref {wt_ref}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The main work tree never appended, so it has no chain to push.
    assert!(matches!(
        git_log::ref_name(dir.path()),
        Err(git_log::GitLogError::NoChain)
    ));
    let pushed = git(remote.path(), &["for-each-ref", "refs/heads/phronesis/"]);
    assert_eq!(String::from_utf8_lossy(&pushed.stdout).lines().count(), 1);
}

// ─────────────────────────────────────────────────────────────────────
// Remote trust (review blocking finding #3): never trust a pre-existing
// tracking ref; a remote that can't be reached is REMOTE_ERROR, not
// NO_REMOTE_CHAIN.
// ─────────────────────────────────────────────────────────────────────

#[test]
fn verify_remote_reports_remote_error_and_exit_2_when_the_remote_is_unknown() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);
    // No remote named "origin" configured at all.
    let (code, stdout, _stderr) = phr(dir.path(), &["log", "verify", "--remote", "origin"]);
    assert_eq!(code, 2, "stdout={stdout}");
    assert!(stdout.contains("REMOTE_ERROR"), "stdout={stdout}");
}

#[test]
fn a_pre_poisoned_tracking_ref_does_not_change_the_verify_remote_answer() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);
    assert_eq!(run_pre_check(dir.path(), "src/b.rs"), 0);

    let remote = init_bare_remote();
    add_remote(dir.path(), "origin", remote.path());
    let (code, stdout, stderr) = phr(dir.path(), &["log", "push", "origin"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    let reference = git_log::ref_name(dir.path()).unwrap();
    let chain = git_log::read_chain(dir.path(), &reference).unwrap();
    assert_eq!(chain.len(), 2);
    let parent_sha = chain[0].sha.clone();

    // Roll the local chain back without pushing — the remote still has
    // both entries, so local is genuinely behind.
    force_set_ref(dir.path(), &reference, &parent_sha);

    // Pre-poison the tracking ref a naive "trust the tracking ref"
    // implementation would read, pointing it at the rolled-back local head
    // so the comparison would see EQUAL instead of BEHIND if the fetch
    // step were skipped or the stale value were trusted.
    let tracking = "refs/phronesis/remote/origin/log";
    force_set_ref(dir.path(), tracking, &parent_sha);

    let (vcode, vstdout, _) = phr(dir.path(), &["log", "verify", "--remote", "origin"]);
    assert_eq!(vcode, 1, "stdout={vstdout}");
    assert!(vstdout.contains("BEHIND"), "stdout={vstdout}");
}

// ─────────────────────────────────────────────────────────────────────
// `verify --remote` runs even when the chain is not enabled locally
// (review blocking finding #4)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn deleting_ref_and_opting_out_after_a_push_is_still_reported_behind_by_verify_remote() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);

    let remote = init_bare_remote();
    add_remote(dir.path(), "origin", remote.path());
    let (code, stdout, stderr) = phr(dir.path(), &["log", "push", "origin"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    let reference = git_log::ref_name(dir.path()).unwrap();
    assert!(
        git(dir.path(), &["update-ref", "-d", &reference])
            .status
            .success()
    );
    std::fs::write(
        dir.path().join(".phronesis").join("scope.json"),
        r#"{"version":1,"git_log":false}"#,
    )
    .unwrap();

    // Locally this combination is invisible (opted out, ref gone — see
    // `deleting_ref_and_opting_out_together_is_an_undetected_local_limit`
    // in tests/git_log.rs), but the remote still has the chain:
    // `verify --remote` must run regardless of local opt-in and report the
    // local side as behind.
    let (vcode, vstdout, _) = phr(dir.path(), &["log", "verify", "--remote", "origin"]);
    assert_eq!(vcode, 1, "stdout={vstdout}");
    assert!(vstdout.contains("BEHIND"), "stdout={vstdout}");
}

// ─────────────────────────────────────────────────────────────────────
// push passes on stdout as well as stderr (review major finding)
// ─────────────────────────────────────────────────────────────────────

#[test]
fn push_refusal_message_is_passed_on_even_when_git_writes_it_to_stdout() {
    // `git push` always writes its refusal summary to stderr in practice,
    // but the contract (and the fix) is "combine both streams" — this
    // pins that the combined message is non-empty and carries the
    // refusal, independent of which stream it happened to land on.
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);
    assert_eq!(run_pre_check(dir.path(), "src/b.rs"), 0);

    let remote = init_bare_remote();
    add_remote(dir.path(), "origin", remote.path());
    let (code, stdout, stderr) = phr(dir.path(), &["log", "push", "origin"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    let reference = git_log::ref_name(dir.path()).unwrap();
    let tree = empty_tree(dir.path());
    let root1 = craft_commit(
        dir.path(),
        &tree,
        None,
        1,
        r#"{"ts":100,"kind":"hook","rebuilt":true}"#,
        9_000_001,
    );
    force_set_ref(dir.path(), &reference, &root1);

    let (push_code, push_stdout, _) = phr(dir.path(), &["log", "push", "origin"]);
    assert_eq!(push_code, 1);
    assert!(
        !push_stdout.trim().is_empty() && push_stdout.starts_with("PUSH_REFUSED:"),
        "stdout={push_stdout}"
    );
}

// ─────────────────────────────────────────────────────────────────────
// Stated limit: a remote that allows forced updates gives no protection
// ─────────────────────────────────────────────────────────────────────

#[test]
fn a_remote_allowing_force_updates_gives_no_protection() {
    let dir = init_git_repo();
    governed_with_git_log(dir.path());
    assert_eq!(run_pre_check(dir.path(), "src/a.rs"), 0);

    // A bare remote with no denyNonFastForwards configured.
    let remote = tempfile::tempdir().unwrap();
    assert!(
        git(remote.path(), &["init", "--bare", "-q"])
            .status
            .success()
    );
    add_remote(dir.path(), "origin", remote.path());
    let (code, stdout, stderr) = phr(dir.path(), &["log", "push", "origin"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    let reference = git_log::ref_name(dir.path()).unwrap();
    let tree = empty_tree(dir.path());
    let forced = craft_commit(
        dir.path(),
        &tree,
        None,
        1,
        r#"{"ts":1,"kind":"hook","forced":true}"#,
        9_000_000,
    );
    // Push a rewritten, non-descendant chain directly with git (not
    // through `phr-mcp log push`, which never forces) to demonstrate the
    // stated limit: a permissive remote accepts it.
    force_set_ref(dir.path(), &reference, &forced);
    let force_push = git(
        dir.path(),
        &[
            "push",
            "--force",
            "origin",
            &format!("{reference}:{reference}"),
        ],
    );
    assert!(
        force_push.status.success(),
        "a permissive remote should accept the forced push: {}",
        String::from_utf8_lossy(&force_push.stderr)
    );
}
