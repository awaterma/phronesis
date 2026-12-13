//! Remote operations for the git-anchored append-only action log chain
//! (the "remote" lane of the git-log spec): `push` and `verify --remote`.
//!
//! `push` never forces and uses the same ref name on the remote as
//! locally, so a remote configured with `receive.denyNonFastForwards` and
//! `receive.denyDeletes` is the enforcement point — this module only
//! ever asks for a plain (non-force) update and passes git's own
//! acceptance or refusal message on verbatim.
//!
//! `verify --remote` fetches the remote ref into a local tracking ref
//! under `refs/phronesis/remote/<remote>/...` and compares it against the
//! local chain with `git merge-base --is-ancestor`, never by rewriting
//! the local chain ref itself.

use std::path::Path;
use std::process::Command;

use crate::git_log::{self, GitLogError};

/// Outcome of one `verify --remote` comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteVerifyOutcome {
    /// Local and remote chain heads are the same commit.
    Equal,
    /// The remote's head is an ancestor of the local head (local has more).
    Ahead,
    /// Neither head is an ancestor of the other.
    Diverged,
    /// The local head is an ancestor of the remote's head (local has less —
    /// rolled back).
    Behind,
    /// The remote has no chain for this work tree's ref at all.
    NoRemoteChain,
}

impl RemoteVerifyOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            RemoteVerifyOutcome::Equal => "EQUAL",
            RemoteVerifyOutcome::Ahead => "AHEAD",
            RemoteVerifyOutcome::Diverged => "DIVERGED",
            RemoteVerifyOutcome::Behind => "BEHIND",
            RemoteVerifyOutcome::NoRemoteChain => "NO_REMOTE_CHAIN",
        }
    }
}

/// Result of one `push` attempt: git's own message is always carried,
/// whichever way it came out — `push` never forces, so the only way this
/// is `Refused` is the remote itself declining the (non-force) update.
#[derive(Debug, Clone)]
pub enum PushResult {
    /// Pushed, or already up to date. `git`'s own message (may be empty).
    Accepted(String),
    /// The remote refused the update. `git`'s own refusal message.
    Refused(String),
}

#[derive(Debug, Clone)]
pub enum GitLogRemoteError {
    Chain(GitLogError),
    Io(String),
    /// The remote itself could not be consulted: unreachable, unknown, or
    /// access denied. Distinct from [`RemoteVerifyOutcome::NoRemoteChain`],
    /// which means the remote answered and simply has no chain for this
    /// ref. Carries git's own message.
    RemoteError(String),
}

impl std::fmt::Display for GitLogRemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitLogRemoteError::Chain(e) => write!(f, "{e}"),
            GitLogRemoteError::Io(e) => write!(f, "io error: {e}"),
            GitLogRemoteError::RemoteError(e) => write!(f, "remote error: {e}"),
        }
    }
}

impl std::error::Error for GitLogRemoteError {}

impl From<GitLogError> for GitLogRemoteError {
    fn from(e: GitLogError) -> Self {
        GitLogRemoteError::Chain(e)
    }
}

/// Push this work tree's chain ref to `remote`, under the same ref name.
/// Never forces: a refspec of the shape `<ref>:<ref>` with no leading `+`
/// and no `--force`/`-f` flag.
pub fn push(root: &Path, remote: &str) -> Result<PushResult, GitLogRemoteError> {
    let reference = git_log::ref_name(root)?;
    let refspec = format!("{reference}:{reference}");
    let out = Command::new("git")
        .args(["push", remote, &refspec])
        .current_dir(root)
        .output()
        .map_err(|e| GitLogRemoteError::Io(e.to_string()))?;
    let message = combined_output_message(&out.stdout, &out.stderr);
    if out.status.success() {
        Ok(PushResult::Accepted(message))
    } else {
        Ok(PushResult::Refused(message))
    }
}

/// Git prints useful status and refusal messages on either stream
/// (typically stderr, but not always) — combine both rather than reading
/// only one.
fn combined_output_message(stdout: &[u8], stderr: &[u8]) -> String {
    let so = String::from_utf8_lossy(stdout).trim().to_string();
    let se = String::from_utf8_lossy(stderr).trim().to_string();
    match (so.is_empty(), se.is_empty()) {
        (true, true) => String::new(),
        (true, false) => se,
        (false, true) => so,
        (false, false) => format!("{so}\n{se}"),
    }
}

/// The local tracking ref `verify --remote` fetches the remote's chain
/// into: `refs/phronesis/remote/<remote>/...` mirroring the rest of
/// `reference` (`log` or `log-wt/<id>`).
fn remote_tracking_ref(reference: &str, remote: &str) -> String {
    let rest = reference
        .strip_prefix("refs/phronesis/")
        .unwrap_or(reference);
    format!("refs/phronesis/remote/{remote}/{rest}")
}

fn is_ancestor(root: &Path, maybe_ancestor: &str, descendant: &str) -> bool {
    Command::new("git")
        .args(["merge-base", "--is-ancestor", maybe_ancestor, descendant])
        .current_dir(root)
        .status()
        .is_ok_and(|s| s.success())
}

/// Compare the local chain against `remote`'s copy of the same ref.
///
/// Never trusts whatever the local tracking ref (`refs/phronesis/remote/…`)
/// already held before this call — including one a local actor pre-poisoned
/// to make a rollback look safe. `git ls-remote` is asked what the remote
/// has *right now*; that reported sha is then fetched (filling the local
/// object store) and the tracking ref is force-set to exactly that sha
/// before it is ever read, so a stale or forged prior value cannot survive
/// this call either way it could have been wrong.
///
/// A remote that cannot be reached or does not exist is reported as
/// [`GitLogRemoteError::RemoteError`], distinct from
/// [`RemoteVerifyOutcome::NoRemoteChain`] (the remote answered; it simply
/// has no chain for this ref).
pub fn verify_remote(root: &Path, remote: &str) -> Result<RemoteVerifyOutcome, GitLogRemoteError> {
    let reference = git_log::ref_name(root)?;
    let tracking = remote_tracking_ref(&reference, remote);

    let ls = Command::new("git")
        .args(["ls-remote", remote, &reference])
        .current_dir(root)
        .output()
        .map_err(|e| GitLogRemoteError::Io(e.to_string()))?;
    if !ls.status.success() {
        return Err(GitLogRemoteError::RemoteError(combined_output_message(
            &ls.stdout, &ls.stderr,
        )));
    }
    let ls_stdout = String::from_utf8_lossy(&ls.stdout).into_owned();
    let remote_sha = ls_stdout.split_whitespace().next().map(str::to_string);

    let Some(remote_sha) = remote_sha else {
        // The remote answered and has no chain for this ref. Scrub any
        // stale local tracking ref so nothing downstream can ever read it.
        let _ = Command::new("git")
            .args(["update-ref", "-d", &tracking])
            .current_dir(root)
            .output();
        return Ok(RemoteVerifyOutcome::NoRemoteChain);
    };

    // Fetch exactly the object ls-remote just reported — never a bare
    // refspec trusted on its own — then force the tracking ref onto it so
    // whatever the tracking ref held before this call cannot matter.
    let refspec = format!("+{reference}:{tracking}");
    let fetch = Command::new("git")
        .args(["fetch", remote, &refspec])
        .current_dir(root)
        .output()
        .map_err(|e| GitLogRemoteError::Io(e.to_string()))?;
    if !fetch.status.success() {
        return Err(GitLogRemoteError::RemoteError(combined_output_message(
            &fetch.stdout,
            &fetch.stderr,
        )));
    }
    let force = Command::new("git")
        .args(["update-ref", &tracking, &remote_sha])
        .current_dir(root)
        .output()
        .map_err(|e| GitLogRemoteError::Io(e.to_string()))?;
    if !force.status.success() {
        return Err(GitLogRemoteError::RemoteError(combined_output_message(
            &force.stdout,
            &force.stderr,
        )));
    }

    let remote_head = remote_sha;
    let local_head = match git_log::chain_head(root, &reference)? {
        Some(sha) => sha,
        // No local chain at all, but the remote has one: trivially behind.
        None => return Ok(RemoteVerifyOutcome::Behind),
    };

    if local_head == remote_head {
        return Ok(RemoteVerifyOutcome::Equal);
    }
    if is_ancestor(root, &remote_head, &local_head) {
        return Ok(RemoteVerifyOutcome::Ahead);
    }
    if is_ancestor(root, &local_head, &remote_head) {
        return Ok(RemoteVerifyOutcome::Behind);
    }
    Ok(RemoteVerifyOutcome::Diverged)
}

/// `phr-mcp log push <remote>`: prints git's own message and a summary
/// line. Returns the process exit code (0 pushed/up to date, 1 refused or
/// failed).
pub fn run_push(root: &Path, remote: &str) -> Result<i32, GitLogRemoteError> {
    match push(root, remote)? {
        PushResult::Accepted(message) => {
            if !message.is_empty() {
                println!("{message}");
            }
            println!("OK");
            Ok(0)
        }
        PushResult::Refused(message) => {
            println!("PUSH_REFUSED: {message}");
            Ok(1)
        }
    }
}

/// `phr-mcp log verify --remote <remote>`: prints the outcome and a
/// summary line. Returns the process exit code (0 equal/ahead, 1
/// diverged/behind/no remote chain, 2 the remote itself could not be
/// reached).
///
/// Runs regardless of whether the chain is enabled *locally* right now: a
/// project that opted out (or lost its ref) after pushing still has a
/// remote chain to compare against, and the comparison must still surface
/// that the local side fell behind.
pub fn run_verify_remote(root: &Path, remote: &str) -> Result<i32, GitLogRemoteError> {
    match verify_remote(root, remote) {
        Ok(outcome) => {
            println!("{}", outcome.as_str());
            match outcome {
                RemoteVerifyOutcome::Equal | RemoteVerifyOutcome::Ahead => {
                    println!("OK");
                    Ok(0)
                }
                RemoteVerifyOutcome::Diverged
                | RemoteVerifyOutcome::Behind
                | RemoteVerifyOutcome::NoRemoteChain => Ok(1),
            }
        }
        Err(GitLogRemoteError::RemoteError(message)) => {
            println!("REMOTE_ERROR: {message}");
            Ok(2)
        }
        Err(e) => Err(e),
    }
}
