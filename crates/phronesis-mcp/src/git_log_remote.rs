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
}

impl std::fmt::Display for GitLogRemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitLogRemoteError::Chain(e) => write!(f, "{e}"),
            GitLogRemoteError::Io(e) => write!(f, "io error: {e}"),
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
    let message = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        Ok(PushResult::Accepted(message))
    } else {
        Ok(PushResult::Refused(message))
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
/// Fetches the remote ref into a local tracking ref first (this never
/// touches the chain ref itself, so it cannot be mistaken for the chain
/// moving).
pub fn verify_remote(root: &Path, remote: &str) -> Result<RemoteVerifyOutcome, GitLogRemoteError> {
    let reference = git_log::ref_name(root)?;
    let tracking = remote_tracking_ref(&reference, remote);
    // `+` because this is our own read-only cache of the remote's state,
    // not the protected chain ref — always reflect what is on the remote
    // right now, never refuse a non-fast-forward update to it locally.
    let refspec = format!("+{reference}:{tracking}");
    let fetch = Command::new("git")
        .args(["fetch", remote, &refspec])
        .current_dir(root)
        .output()
        .map_err(|e| GitLogRemoteError::Io(e.to_string()))?;
    if !fetch.status.success() {
        // Most commonly "couldn't find remote ref ..." — the remote has
        // no chain for this work tree yet.
        return Ok(RemoteVerifyOutcome::NoRemoteChain);
    }

    let remote_head = match git_log::chain_head(root, &tracking)? {
        Some(sha) => sha,
        None => return Ok(RemoteVerifyOutcome::NoRemoteChain),
    };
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
/// diverged/behind/no remote chain).
pub fn run_verify_remote(root: &Path, remote: &str) -> Result<i32, GitLogRemoteError> {
    if !git_log::enabled(root) {
        println!("git log chain not enabled here");
        println!("OK");
        return Ok(0);
    }
    let outcome = verify_remote(root, remote)?;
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
