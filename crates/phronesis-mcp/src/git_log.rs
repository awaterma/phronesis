//! Git-anchored append-only action log (the "git log" chain).
//!
//! `.phronesis/log.jsonl` is a plain file the agent's own user can edit. This
//! module gives every append in it a parallel commit on a git ref, so the
//! append history also lives in git's content-addressed object store and
//! moves with the repository. See the spec this module implements for the
//! full design and its stated limits.
//!
//! Opt-in via `"git_log": true` in `.phronesis/scope.json`
//! ([`crate::change_set::Scope::git_log`]); once a chain ref exists for a
//! project it stays in force even if `scope.json` stops asking (the same
//! sticky rule as [`crate::seal`]).
//!
//! Public surface for the remote lane (`src/git_log_remote.rs`): [`ref_name`]
//! (the ref name a project's chain uses), [`chain_head`] (the current head
//! commit of a ref), and [`read_chain`] (the whole chain, oldest first,
//! parsed and validated).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use sha2::{Digest, Sha256};

/// Bound on compare-and-swap retries for one append. The action-log file
/// lock already serializes appenders within one process tree, so contention
/// here is an exotic-race safety net, not the primary mechanism.
const MAX_CAS_RETRIES: u32 = 20;

/// The well-known empty-tree object id for each of git's two object
/// formats. Used instead of shelling out to `git mktree` on every append —
/// the empty tree's id is a deterministic function of the hash algorithm
/// alone, never of repository content.
const EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const EMPTY_TREE_SHA256: &str = "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

/// Every chain branch is this prefix followed by the 16-hex chain id.
const REF_PREFIX: &str = "refs/heads/phronesis/log-";

/// File in the work tree's git dir holding its random identifier. Git never
/// copies it to another clone, which is what keeps two clones' chains apart.
const TREE_ID_FILE: &str = "phronesis-log-id";

/// One kind of difference `verify` can find between `log.jsonl` (plus its
/// rotated predecessor) and the chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MismatchKind {
    /// Neither `log.jsonl` nor `log.jsonl.1` exists, but the chain has
    /// entries.
    FileMissing,
    /// The chain is sticky-enabled (or opted in) but its ref does not
    /// resolve to a commit.
    RefMissing,
    /// A line on disk differs in content from the chain entry at that
    /// position.
    LineChanged,
    /// The chain has an entry with no corresponding line on disk.
    LineMissing,
    /// A line on disk has no corresponding chain entry.
    LineExtra,
    /// A commit's trailers do not match its own body, or its sequence
    /// number is out of order.
    ChainBroken,
}

impl MismatchKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            MismatchKind::FileMissing => "FILE_MISSING",
            MismatchKind::RefMissing => "REF_MISSING",
            MismatchKind::LineChanged => "LINE_CHANGED",
            MismatchKind::LineMissing => "LINE_MISSING",
            MismatchKind::LineExtra => "LINE_EXTRA",
            MismatchKind::ChainBroken => "CHAIN_BROKEN",
        }
    }
}

/// One finding from `verify`.
#[derive(Debug, Clone)]
pub struct Mismatch {
    pub kind: MismatchKind,
    /// The chain sequence number this finding is about, when there is one
    /// (`FILE_MISSING`/`REF_MISSING` have none).
    pub seq: Option<u64>,
    pub detail: String,
}

impl std::fmt::Display for Mismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let seq = self
            .seq
            .map(|s| s.to_string())
            .unwrap_or_else(|| "-".to_string());
        write!(
            f,
            "MISMATCH {} seq={} {}",
            self.kind.as_str(),
            seq,
            self.detail
        )
    }
}

/// One parsed, structurally-validated commit in the chain.
#[derive(Debug, Clone)]
pub struct ChainCommit {
    pub sha: String,
    pub parent: Option<String>,
    pub seq: u64,
    /// The appended JSON line, without its trailing newline.
    pub entry: String,
    pub entry_sha256: String,
    /// `git rev-parse HEAD` at append time, or `None` for "none".
    pub head: Option<String>,
    /// Whether this commit's `Phronesis-Rotated` trailer marks it as the
    /// chain entry for the first line of a freshly-rotated `log.jsonl`.
    pub rotated: bool,
}

fn is_empty_tree(tree: &str) -> bool {
    tree == EMPTY_TREE_SHA1 || tree == EMPTY_TREE_SHA256
}

#[derive(Debug, Clone)]
pub enum GitLogError {
    NotAGitWorkTree,
    /// No entry was ever chained here (or the id file is gone), so this
    /// project has no branch name yet.
    NoChain,
    Git(String),
    Io(String),
    CasExhausted,
    Broken {
        sha: String,
        reason: String,
    },
}

impl std::fmt::Display for GitLogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitLogError::NotAGitWorkTree => write!(f, "not inside a git work tree"),
            GitLogError::NoChain => write!(
                f,
                "no chain has been started here ({TREE_ID_FILE} is absent from the git dir)"
            ),
            GitLogError::Git(e) => write!(f, "git error: {e}"),
            GitLogError::Io(e) => write!(f, "io error: {e}"),
            GitLogError::CasExhausted => {
                write!(
                    f,
                    "update-ref compare-and-swap did not land in {MAX_CAS_RETRIES} tries"
                )
            }
            GitLogError::Broken { sha, reason } => {
                write!(f, "chain commit {sha} is malformed: {reason}")
            }
        }
    }
}

impl std::error::Error for GitLogError {}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_hex(data: &str) -> String {
    hex(&Sha256::digest(data.as_bytes()))
}

/// Build a `git` invocation rooted at `root` that ignores `refs/replace/*`.
/// Every git subprocess this module (and [`crate::git_log_remote`]) spawns
/// goes through this, so a `git replace` object can never stand in for the
/// real commit it replaces when the chain is read, written, or compared —
/// `GIT_NO_REPLACE_OBJECTS=1` disables replace-object lookup entirely for
/// the child process, the same way `--no-replace-objects` would for a
/// single invocation.
pub(crate) fn git_command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root).env("GIT_NO_REPLACE_OBJECTS", "1");
    cmd
}

fn run_git(root: &Path, args: &[&str]) -> Result<String, GitLogError> {
    let out = git_command(root)
        .args(args)
        .output()
        .map_err(|e| GitLogError::Io(e.to_string()))?;
    if !out.status.success() {
        return Err(GitLogError::Git(format!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn run_git_raw(root: &Path, args: &[&str]) -> Result<Vec<u8>, GitLogError> {
    let out = git_command(root)
        .args(args)
        .output()
        .map_err(|e| GitLogError::Io(e.to_string()))?;
    if !out.status.success() {
        return Err(GitLogError::Git(format!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

/// Whether `root` is inside a git work tree at all.
fn in_git_work_tree(root: &Path) -> bool {
    git_command(root)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .is_ok_and(|out| {
            out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true"
        })
}

/// Whether `scope.json` asks for the chain right now. An unreadable or
/// invalid scope file does not; pre-check fails closed on it separately.
fn requested(root: &Path) -> bool {
    matches!(crate::change_set::load_scope(root), Ok(Some(scope)) if scope.git_log())
}

/// Where a project sits in its repository.
struct GitLayout {
    /// This work tree's own git dir (for a linked one, `.git/worktrees/<name>`).
    git_dir: PathBuf,
    /// The repository's shared git dir, where branches live.
    common_dir: PathBuf,
    /// The project root relative to the top of the work tree, `/`-separated;
    /// empty when they are the same directory.
    prefix: String,
}

/// Find a project's git dirs without spawning git: the nearest `.git` at or
/// above `root` (a directory for the main work tree, or a `gitdir: <path>`
/// file for a linked one), then the common dir its `commondir` names. `None`
/// when `root` is not inside a git work tree.
fn discover_layout(root: &Path) -> Option<GitLayout> {
    let canon_root = std::fs::canonicalize(root).ok()?;
    let mut dir = canon_root.clone();
    loop {
        let candidate = dir.join(".git");
        let git_dir = if candidate.is_dir() {
            candidate
        } else if candidate.is_file() {
            let text = std::fs::read_to_string(&candidate).ok()?;
            // `join` keeps an absolute path as it is.
            dir.join(text.trim().strip_prefix("gitdir:")?.trim())
        } else if dir.pop() {
            continue;
        } else {
            return None;
        };
        let git_dir = std::fs::canonicalize(&git_dir).unwrap_or(git_dir);
        let common_dir = match std::fs::read_to_string(git_dir.join("commondir")) {
            Ok(rel) => {
                let common = git_dir.join(rel.trim());
                std::fs::canonicalize(&common).unwrap_or(common)
            }
            Err(_) => git_dir.clone(),
        };
        let prefix = canon_root
            .strip_prefix(&dir)
            .ok()?
            .to_string_lossy()
            .replace('\\', "/");
        return Some(GitLayout {
            git_dir,
            common_dir,
            prefix,
        });
    }
}

/// The work tree's identifier, or `None` when there is none yet.
fn read_tree_id(git_dir: &Path) -> Result<Option<String>, GitLogError> {
    let path = git_dir.join(TREE_ID_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(GitLogError::Io(format!("{}: {e}", path.display()))),
    };
    let id = text.trim();
    if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(Some(id.to_string()))
    } else {
        Err(GitLogError::Io(format!(
            "{} does not hold a chain id",
            path.display()
        )))
    }
}

/// A fresh identifier. It has to be unique, not secret: the operating
/// system seeds each `RandomState`.
fn new_tree_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = Sha256::new();
    for _ in 0..4 {
        let word = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        hasher.update(word.to_le_bytes());
    }
    hasher.update(std::process::id().to_le_bytes());
    if let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        hasher.update(now.as_nanos().to_le_bytes());
    }
    hex(&hasher.finalize())
}

/// The work tree's identifier, created on first use. The file appears whole
/// or not at all, and the first of several concurrent writers wins, so two
/// projects in one work tree always agree on it.
fn ensure_tree_id(git_dir: &Path) -> Result<String, GitLogError> {
    if let Some(id) = read_tree_id(git_dir)? {
        return Ok(id);
    }
    let io = |e: std::io::Error| GitLogError::Io(format!("cannot create {TREE_ID_FILE}: {e}"));
    let mut file = tempfile::NamedTempFile::new_in(git_dir).map_err(io)?;
    writeln!(file, "{}", new_tree_id()).map_err(io)?;
    #[cfg(unix)]
    {
        // Readable by everyone who can read the repository, like its refs.
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o644))
            .map_err(io)?;
    }
    if let Err(e) = file.persist_noclobber(git_dir.join(TREE_ID_FILE))
        && e.error.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(io(e.error));
    }
    read_tree_id(git_dir)?.ok_or(GitLogError::NoChain)
}

/// The branch for the project at `prefix` in the work tree called `tree_id`.
fn reference_for(tree_id: &str, prefix: &str) -> String {
    let digest = sha256_hex(&format!("{tree_id}\n{prefix}"));
    format!("{REF_PREFIX}{}", &digest[..16])
}

/// Whether a ref name is present on disk — a loose ref file, or an entry in
/// `packed-refs` — without spawning git.
fn ref_exists_on_disk(common_dir: &Path, reference: &str) -> bool {
    if common_dir.join(reference).is_file() {
        return true;
    }
    let Ok(packed) = std::fs::read_to_string(common_dir.join("packed-refs")) else {
        return false;
    };
    packed.lines().any(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
            return false;
        }
        line.split_once(' ')
            .is_some_and(|(_, name)| name == reference)
    })
}

/// Whether this project's chain ref exists right now, decided entirely
/// from the filesystem (no git subprocess).
fn ref_exists_no_subprocess(root: &Path) -> bool {
    let Some(layout) = discover_layout(root) else {
        return false;
    };
    match read_tree_id(&layout.git_dir) {
        Ok(Some(id)) => ref_exists_on_disk(&layout.common_dir, &reference_for(&id, &layout.prefix)),
        _ => false,
    }
}

/// Whether the chain is in force for `root`: `scope.json` asks for it, or
/// its chain ref already exists (the sticky rule — matches
/// [`crate::seal::enabled`]). Ref existence is decided straight from the
/// filesystem, so an opted-out project that has never used this feature
/// never spawns a subprocess to find that out.
pub fn enabled(root: &Path) -> bool {
    requested(root) || ref_exists_no_subprocess(root)
}

/// The ref name this project's chain uses: `refs/heads/phronesis/log-<id>`.
/// `<id>` is the first 16 hex characters of the SHA-256 of the work tree's
/// random identifier (a file in its git dir, [`TREE_ID_FILE`]) and the
/// project's path inside the work tree. So every clone, every linked work
/// tree and every project in a subdirectory has a chain of its own, as each
/// has a `log.jsonl` of its own, and all of them can push to one remote.
///
/// The ref lives under `refs/heads/*` so a remote configured with
/// `receive.denyNonFastForwards`/`receive.denyDeletes` actually protects it
/// — those checks apply only to `refs/heads/*`, not to arbitrary refs. The
/// chain commit's tree is always the empty tree, so nothing ever checks this
/// branch out or lets it become `HEAD`.
///
/// Read-only. `Err` when `root` is not inside a git work tree
/// ([`GitLogError::NotAGitWorkTree`]) or nothing was ever chained there
/// ([`GitLogError::NoChain`]).
pub fn ref_name(root: &Path) -> Result<String, GitLogError> {
    if !in_git_work_tree(root) {
        return Err(GitLogError::NotAGitWorkTree);
    }
    let layout = discover_layout(root).ok_or(GitLogError::NotAGitWorkTree)?;
    let id = read_tree_id(&layout.git_dir)?.ok_or(GitLogError::NoChain)?;
    Ok(reference_for(&id, &layout.prefix))
}

/// The current head commit of `reference`, or `None` when it does not
/// resolve (no chain yet, or a deleted ref).
pub fn chain_head(root: &Path, reference: &str) -> Result<Option<String>, GitLogError> {
    let out = git_command(root)
        .args(["rev-parse", "--verify", "--quiet", reference])
        .output()
        .map_err(|e| GitLogError::Io(e.to_string()))?;
    if !out.status.success() {
        return Ok(None);
    }
    Ok(Some(
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
    ))
}

/// One `git cat-file --batch` process, asked for commits one at a time, so
/// reading a chain costs one subprocess however long it is. Parents are
/// followed from the raw commit objects, never through `git rev-list`, which
/// would let `.git/info/grafts` or a shallow boundary hide entries.
struct CommitReader {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl CommitReader {
    fn open(root: &Path) -> Result<Self, GitLogError> {
        let io = |e: std::io::Error| GitLogError::Io(e.to_string());
        let mut child = git_command(root)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(io)?;
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    /// The raw content of commit `sha`.
    fn read(&mut self, sha: &str) -> Result<Vec<u8>, GitLogError> {
        let io = |e: std::io::Error| GitLogError::Io(format!("git cat-file --batch: {e}"));
        let stdin = self.stdin.as_mut().expect("open until drop");
        writeln!(stdin, "{sha}").map_err(io)?;
        stdin.flush().map_err(io)?;
        let mut header = String::new();
        self.stdout.read_line(&mut header).map_err(io)?;
        // `<sha> commit <size>`, or `<sha> missing`.
        let fields: Vec<&str> = header.split_whitespace().collect();
        let [_, "commit", size] = fields[..] else {
            return Err(GitLogError::Git(format!(
                "cannot read chain commit {sha}: {}",
                header.trim()
            )));
        };
        let size: usize = size
            .parse()
            .map_err(|_| GitLogError::Git(format!("unexpected reply: {}", header.trim())))?;
        let mut content = vec![0; size + 1]; // content, then one newline
        self.stdout.read_exact(&mut content).map_err(io)?;
        content.pop();
        Ok(content)
    }
}

impl Drop for CommitReader {
    fn drop(&mut self) {
        drop(self.stdin.take()); // end of input: git exits
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Split a raw commit object into parents, tree and message, without
/// validating trailers against the body (that's [`parse_commit`]'s job).
fn split_commit(raw: &[u8]) -> (Vec<String>, String, String) {
    let text = String::from_utf8_lossy(raw);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut parents = Vec::new();
    let mut tree = String::new();
    let mut i = 0;
    while i < lines.len() && !lines[i].is_empty() {
        if let Some(p) = lines[i].strip_prefix("parent ") {
            parents.push(p.to_string());
        } else if let Some(t) = lines[i].strip_prefix("tree ") {
            tree = t.to_string();
        }
        i += 1;
    }
    i += 1; // skip the blank line separating headers from the message
    let message = lines.get(i..).unwrap_or_default().join("\n");
    (parents, tree, message)
}

/// Parse and structurally validate one chain commit: the header line's seq
/// matches the `Phronesis-Seq` trailer, the entry's SHA-256 matches the
/// `Phronesis-Entry-Sha256` trailer, the commit has at most one parent, its
/// tree is the empty tree, and a parentless (root) commit has seq 1. A
/// non-root commit's parent is, by construction, the previous commit this
/// chain was walked from in [`read_chain`] — there is no separate "declared
/// parent" to compare it against.
fn parse_commit(sha: &str, raw: &[u8]) -> Result<ChainCommit, GitLogError> {
    let (parents, tree, message) = split_commit(raw);
    let message = message.trim_end_matches('\n');
    let parts: Vec<&str> = message.splitn(3, "\n\n").collect();
    let broken = |reason: &str| GitLogError::Broken {
        sha: sha.to_string(),
        reason: reason.to_string(),
    };
    if parents.len() > 1 {
        return Err(broken("commit has more than one parent"));
    }
    if !is_empty_tree(&tree) {
        return Err(broken("commit tree is not the empty tree"));
    }
    let [header, entry, trailers] = parts[..] else {
        return Err(broken("expected three \\n\\n-separated parts"));
    };
    let header_seq: u64 = header
        .strip_prefix("phronesis-log ")
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| broken("header line is not \"phronesis-log <seq>\""))?;
    let mut trailer_seq = None;
    let mut trailer_sha = None;
    let mut trailer_head = None;
    let mut trailer_rotated = None;
    for line in trailers.lines() {
        if let Some(v) = line.strip_prefix("Phronesis-Seq: ") {
            trailer_seq = v.parse::<u64>().ok();
        } else if let Some(v) = line.strip_prefix("Phronesis-Entry-Sha256: ") {
            trailer_sha = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("Phronesis-Head: ") {
            trailer_head = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("Phronesis-Rotated: ") {
            trailer_rotated = v.parse::<u64>().ok();
        }
    }
    let trailer_seq =
        trailer_seq.ok_or_else(|| broken("missing or invalid Phronesis-Seq trailer"))?;
    let trailer_sha =
        trailer_sha.ok_or_else(|| broken("missing Phronesis-Entry-Sha256 trailer"))?;
    let trailer_head = trailer_head.ok_or_else(|| broken("missing Phronesis-Head trailer"))?;
    if header_seq != trailer_seq {
        return Err(broken("header seq and Phronesis-Seq trailer disagree"));
    }
    if sha256_hex(entry) != trailer_sha {
        return Err(broken(
            "Phronesis-Entry-Sha256 trailer does not match the entry body",
        ));
    }
    if let Some(r) = trailer_rotated
        && r != header_seq
    {
        return Err(broken(
            "Phronesis-Rotated trailer does not match this commit's own seq",
        ));
    }
    let parent = parents.into_iter().next();
    if parent.is_none() && header_seq != 1 {
        return Err(broken("root commit (no parent) has seq != 1"));
    }
    Ok(ChainCommit {
        sha: sha.to_string(),
        parent,
        seq: header_seq,
        rotated: trailer_rotated.is_some(),
        entry: entry.to_string(),
        entry_sha256: trailer_sha,
        head: (trailer_head != "none").then_some(trailer_head),
    })
}

/// Read and validate the single commit `sha`.
fn load_commit(root: &Path, sha: &str) -> Result<ChainCommit, GitLogError> {
    parse_commit(sha, &run_git_raw(root, &["cat-file", "commit", sha])?)
}

/// The whole chain for `reference`, oldest first, parsed and structurally
/// validated. A commit that fails validation is still returned (its `seq`
/// is best-effort, inferred from the previous valid commit) so the caller
/// can report exactly where the chain broke; `Err` is reserved for the ref
/// not resolving at all or `git` itself failing to run.
pub fn read_chain(root: &Path, reference: &str) -> Result<Vec<ChainCommit>, GitLogError> {
    let Some(head) = chain_head(root, reference)? else {
        return Ok(Vec::new());
    };
    let mut reader = CommitReader::open(root)?;
    let mut newest_first = Vec::new();
    let mut cur = Some(head);
    while let Some(sha) = cur {
        let raw = reader.read(&sha)?;
        cur = split_commit(&raw).0.into_iter().next();
        let parsed = parse_commit(&sha, &raw);
        newest_first.push((sha, parsed));
    }
    let mut out = Vec::with_capacity(newest_first.len());
    for (sha, parsed) in newest_first.into_iter().rev() {
        match parsed {
            Ok(commit) => out.push(commit),
            Err(_) => {
                let seq = out.last().map(|c: &ChainCommit| c.seq + 1).unwrap_or(1);
                out.push(ChainCommit {
                    sha,
                    parent: None,
                    seq,
                    entry: String::new(),
                    entry_sha256: String::new(),
                    head: None,
                    rotated: false,
                });
            }
        }
    }
    Ok(out)
}

fn is_hex_sha(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The well-known empty-tree id for this repository's hash algorithm,
/// inferred for free from a sha whose length we already have on hand
/// (`HEAD`, an existing chain head, …) wherever one is available — no
/// subprocess needed. Falls back to asking git directly only in the one
/// case nothing has told us the hash length yet: the chain's very first
/// entry in a repository that also has no commits at all.
fn empty_tree_for(root: &Path, known_sha_len: Option<usize>) -> Result<&'static str, GitLogError> {
    match known_sha_len {
        Some(64) => Ok(EMPTY_TREE_SHA256),
        Some(_) => Ok(EMPTY_TREE_SHA1),
        None => {
            let fmt = run_git(root, &["rev-parse", "--show-object-format"]).unwrap_or_default();
            Ok(if fmt.trim() == "sha256" {
                EMPTY_TREE_SHA256
            } else {
                EMPTY_TREE_SHA1
            })
        }
    }
}

/// `HEAD` and `reference`'s head, in one subprocess that also confirms
/// `root` is a work tree. Best effort: git stops at the first name that does
/// not resolve, so in a repository without commits the chain head reads as
/// `None` and the caller's compare-and-swap retry looks it up on its own.
fn probe(root: &Path, reference: &str) -> Result<(Option<String>, Option<String>), GitLogError> {
    let out = git_command(root)
        .args(["rev-parse", "--is-inside-work-tree", "HEAD", reference])
        .output()
        .map_err(|e| GitLogError::Io(e.to_string()))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = stdout.lines();
    if lines.next() != Some("true") {
        return Err(GitLogError::NotAGitWorkTree);
    }
    let head = lines.next().filter(|s| is_hex_sha(s)).map(str::to_string);
    let chain_head = lines.next().filter(|s| is_hex_sha(s)).map(str::to_string);
    Ok((head, chain_head))
}

fn commit_tree(
    root: &Path,
    tree: &str,
    parent: Option<&str>,
    message: &str,
    unix_secs: u64,
) -> Result<String, GitLogError> {
    let date = format!("@{unix_secs} +0000");
    let mut cmd = git_command(root);
    cmd.arg("commit-tree").arg(tree);
    if let Some(p) = parent {
        cmd.arg("-p").arg(p);
    }
    cmd.env("GIT_AUTHOR_NAME", "phronesis")
        .env("GIT_AUTHOR_EMAIL", "phronesis@localhost")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_NAME", "phronesis")
        .env("GIT_COMMITTER_EMAIL", "phronesis@localhost")
        .env("GIT_COMMITTER_DATE", &date)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| GitLogError::Io(e.to_string()))?;
    {
        let mut stdin = child.stdin.take().expect("piped stdin");
        stdin
            .write_all(message.as_bytes())
            .map_err(|e| GitLogError::Io(e.to_string()))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| GitLogError::Io(e.to_string()))?;
    if !out.status.success() {
        return Err(GitLogError::Git(format!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn update_ref_cas(root: &Path, reference: &str, new: &str, old: Option<&str>) -> bool {
    let old_value = old.unwrap_or("");
    git_command(root)
        .args(["update-ref", reference, new, old_value])
        .output()
        .is_ok_and(|out| out.status.success())
}

/// `rotated` marks this commit as the chain entry for the first line
/// written to a freshly-rotated `log.jsonl` (the old file having just been
/// renamed to `log.jsonl.1`). The trailer records this commit's own seq, so
/// `verify` can tell exactly which chain entries the rotated predecessor and
/// the current file are each expected to hold — rather than inferring the
/// split from disk content, which a hand-crafted `log.jsonl.1` can fake.
fn build_message(seq: u64, line: &str, head: &str, rotated: bool) -> String {
    let mut trailers = format!(
        "Phronesis-Seq: {seq}\nPhronesis-Entry-Sha256: {}\nPhronesis-Head: {head}\n",
        sha256_hex(line)
    );
    if rotated {
        trailers.push_str(&format!("Phronesis-Rotated: {seq}\n"));
    }
    format!("phronesis-log {seq}\n\n{line}\n\n{trailers}")
}

/// Append one entry to the chain: `git commit-tree` on the empty tree, then
/// `git update-ref` as a compare-and-swap, retried a bounded number of times
/// if the ref moved underneath it. `line` is the JSON line as written to
/// `log.jsonl`, without its trailing newline. Must be called while the
/// caller still holds `.phronesis/log.jsonl`'s file lock, so file order and
/// chain order agree across concurrent processes.
///
/// The hot (no CAS contention) path costs 4 subprocesses: one combined probe
/// for work-tree/HEAD/chain-head, one
/// `cat-file` to read the old head's seq, one `commit-tree`, and one
/// `update-ref`. The empty tree never costs a subprocess once either HEAD or
/// a prior chain entry exists to infer the hash algorithm's length from.
pub fn try_append(
    root: &Path,
    line: &str,
    unix_secs: u64,
    rotated: bool,
) -> Result<(), GitLogError> {
    let layout = discover_layout(root).ok_or(GitLogError::NotAGitWorkTree)?;
    let reference = reference_for(&ensure_tree_id(&layout.git_dir)?, &layout.prefix);
    let (head, first_old_head) = probe(root, &reference)?;
    let hash_len = head.as_deref().or(first_old_head.as_deref()).map(str::len);
    let tree = empty_tree_for(root, hash_len)?;
    let project_head = head.unwrap_or_else(|| "none".to_string());

    let mut next_old_head = Some(first_old_head);
    for _ in 0..MAX_CAS_RETRIES {
        let old_head = match next_old_head.take() {
            Some(h) => h,
            None => chain_head(root, &reference)?,
        };
        let seq = match &old_head {
            Some(sha) => match load_commit(root, sha) {
                Ok(c) => c.seq + 1,
                Err(_) => read_chain(root, &reference)?
                    .last()
                    .map(|c| c.seq + 1)
                    .unwrap_or(1),
            },
            None => 1,
        };
        let message = build_message(seq, line, &project_head, rotated);
        let new_sha = commit_tree(root, tree, old_head.as_deref(), &message, unix_secs)?;
        if update_ref_cas(root, &reference, &new_sha, old_head.as_deref()) {
            return Ok(());
        }
        // Lost the race (or an external writer moved the ref): re-read and
        // retry with a fresh parent/seq.
    }
    Err(GitLogError::CasExhausted)
}

/// Best-effort append for the action-log hook path: never panics, never
/// blocks the caller on a chain problem. A failure is logged to stderr and
/// left for the next `verify` to report; the file line this accompanies is
/// never at risk because it is already written before this is called.
pub fn append(root: &Path, line: &str, unix_secs: u64, rotated: bool) {
    if !enabled(root) {
        return;
    }
    if let Err(e) = try_append(root, line, unix_secs, rotated) {
        eprintln!("phronesis: WARNING — git log chain append failed: {e}");
    }
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut buf = path.as_os_str().to_owned();
    buf.push(".1");
    PathBuf::from(buf)
}

/// Lines currently on disk across `log.jsonl.1` then `log.jsonl`, oldest
/// first; whether either file exists at all; and whether a rotated
/// predecessor exists (the only situation in which a shortfall between the
/// chain and the disk is attributable to rotation rather than a deletion).
fn on_disk_lines(log_path: &Path) -> (bool, Vec<String>, Vec<String>) {
    let read = |p: &Path| -> Vec<String> {
        std::fs::read_to_string(p)
            .map(|c| c.lines().map(str::to_string).collect())
            .unwrap_or_default()
    };
    let rotated = rotated_path(log_path);
    let exists = rotated.exists() || log_path.exists();
    (exists, read(&rotated), read(log_path))
}

/// Compare the chain's tail against `disk`, aligning on content hash with a
/// bounded lookahead so a single inserted/removed/changed line is reported
/// precisely rather than cascading into every later entry.
fn diff_tail(tail: &[ChainCommit], disk: &[String]) -> Vec<Mismatch> {
    const LOOKAHEAD: usize = 2000;
    let mut out = Vec::new();
    let mut ci = 0usize;
    let mut di = 0usize;
    while ci < tail.len() && di < disk.len() {
        let disk_hash = sha256_hex(&disk[di]);
        if disk_hash == tail[ci].entry_sha256 {
            ci += 1;
            di += 1;
            continue;
        }
        let ahead = (ci + 1)..tail.len().min(ci + 1 + LOOKAHEAD);
        if let Some(k) = ahead.clone().find(|&k| tail[k].entry_sha256 == disk_hash) {
            for commit in &tail[ci..k] {
                out.push(Mismatch {
                    kind: MismatchKind::LineMissing,
                    seq: Some(commit.seq),
                    detail: "chain has this entry, the file does not".to_string(),
                });
            }
            ci = k;
            continue;
        }
        let dahead = (di + 1)..disk.len().min(di + 1 + LOOKAHEAD);
        if let Some(k) = dahead
            .clone()
            .find(|&k| sha256_hex(&disk[k]) == tail[ci].entry_sha256)
        {
            for line in &disk[di..k] {
                out.push(Mismatch {
                    kind: MismatchKind::LineExtra,
                    seq: None,
                    detail: format!("the file has a line the chain does not: {line:.80}"),
                });
            }
            di = k;
            continue;
        }
        out.push(Mismatch {
            kind: MismatchKind::LineChanged,
            seq: Some(tail[ci].seq),
            detail: "the file's line at this position does not match the chain entry".to_string(),
        });
        ci += 1;
        di += 1;
    }
    while ci < tail.len() {
        out.push(Mismatch {
            kind: MismatchKind::LineMissing,
            seq: Some(tail[ci].seq),
            detail: "chain has this entry, the file does not".to_string(),
        });
        ci += 1;
    }
    while di < disk.len() {
        out.push(Mismatch {
            kind: MismatchKind::LineExtra,
            seq: None,
            detail: format!("the file has a line the chain does not: {:.80}", disk[di]),
        });
        di += 1;
    }
    out
}

/// Report of one `verify` run.
pub struct VerifyReport {
    pub mismatches: Vec<Mismatch>,
    pub not_on_disk: usize,
    /// True when the chain is not in force here at all (not opted in, never
    /// used) — nothing to verify, not a failure.
    pub not_applicable: bool,
}

/// Compare `log.jsonl` (and its rotated predecessor) against the chain.
pub fn verify(root: &Path, log_path: &Path) -> Result<VerifyReport, GitLogError> {
    if !enabled(root) {
        return Ok(VerifyReport {
            mismatches: Vec::new(),
            not_on_disk: 0,
            not_applicable: true,
        });
    }
    let reference = match ref_name(root) {
        Ok(reference) => reference,
        Err(e @ GitLogError::NoChain) => {
            return Ok(VerifyReport {
                mismatches: vec![Mismatch {
                    kind: MismatchKind::RefMissing,
                    seq: None,
                    detail: e.to_string(),
                }],
                not_on_disk: 0,
                not_applicable: false,
            });
        }
        Err(e) => return Err(e),
    };
    let head = chain_head(root, &reference)?;
    let (file_exists, rotated_lines, current_lines) = on_disk_lines(log_path);
    let Some(_head) = head else {
        return Ok(VerifyReport {
            mismatches: vec![Mismatch {
                kind: MismatchKind::RefMissing,
                seq: None,
                detail: format!("ref {reference} does not resolve"),
            }],
            not_on_disk: 0,
            not_applicable: false,
        });
    };
    let chain = read_chain(root, &reference)?;
    let mut mismatches = Vec::new();
    let mut prev_seq: Option<u64> = None;
    for commit in &chain {
        if commit.entry_sha256.is_empty() {
            mismatches.push(Mismatch {
                kind: MismatchKind::ChainBroken,
                seq: Some(commit.seq),
                detail: format!("commit {} is malformed", commit.sha),
            });
        } else if let Some(prev) = prev_seq
            && commit.seq != prev + 1
        {
            mismatches.push(Mismatch {
                kind: MismatchKind::ChainBroken,
                seq: Some(commit.seq),
                detail: format!("sequence out of order after {prev}"),
            });
        }
        prev_seq = Some(commit.seq);
    }

    if !file_exists && !chain.is_empty() {
        mismatches.push(Mismatch {
            kind: MismatchKind::FileMissing,
            seq: None,
            detail: "neither log.jsonl nor log.jsonl.1 exists".to_string(),
        });
        return Ok(VerifyReport {
            mismatches,
            not_on_disk: chain.len(),
            not_applicable: false,
        });
    }

    // Which entries each file must hold is read from the chain, never
    // inferred from what is on disk. A commit carrying `Phronesis-Rotated`
    // is the first line of a fresh `log.jsonl`. So `log.jsonl` holds the
    // entries from the latest such commit to the head; `log.jsonl.1` holds
    // the entries from the one before it up to there; anything older was
    // overwritten by a later rotation and is "not on disk". With no such
    // commit the whole chain must be in `log.jsonl`, and a `log.jsonl.1`
    // (empty or hand-made) explains nothing.
    let starts: Vec<usize> = chain
        .iter()
        .enumerate()
        .filter(|(_, c)| c.rotated)
        .map(|(i, _)| i)
        .collect();
    let (not_on_disk, previous_expected) = match starts.len() {
        0 => (0, false),
        1 => (0, starts[0] > 0),
        n => (starts[n - 2], true),
    };
    let mut disk_lines = if previous_expected {
        rotated_lines
    } else {
        Vec::new()
    };
    disk_lines.extend(current_lines);
    let tail = &chain[not_on_disk.min(chain.len())..];
    mismatches.extend(diff_tail(tail, &disk_lines));

    Ok(VerifyReport {
        mismatches,
        not_on_disk,
        not_applicable: false,
    })
}

/// `phr-mcp log status`: prints ref name, head commit, seq, and whether
/// opted in. Returns the process exit code. A head that fails structural
/// validation prints the problem and exits 1, rather than silently showing
/// `seq: 0` as if there were no chain.
pub fn status(root: &Path) -> Result<i32, GitLogError> {
    if !in_git_work_tree(root) {
        println!("not inside a git work tree");
        return Ok(1);
    }
    let opted_in = requested(root);
    let reference = match ref_name(root) {
        Ok(reference) => Some(reference),
        Err(GitLogError::NoChain) => None,
        Err(e) => return Err(e),
    };
    let head = match &reference {
        Some(reference) => chain_head(root, reference)?,
        None => None,
    };
    if head.is_none() && !opted_in && !ref_exists_no_subprocess(root) {
        println!("no chain and not opted in (set \"git_log\": true in .phronesis/scope.json)");
        return Ok(1);
    }
    println!("ref: {}", reference.as_deref().unwrap_or("none"));
    match &head {
        Some(sha) => println!("head: {sha}"),
        None => println!("head: none"),
    }
    match &head {
        Some(sha) => match load_commit(root, sha) {
            Ok(c) => {
                println!("seq: {}", c.seq);
                println!("opted in: {opted_in}");
                Ok(0)
            }
            Err(e) => {
                println!("chain broken: {e}");
                Ok(1)
            }
        },
        None => {
            println!("seq: 0");
            println!("opted in: {opted_in}");
            Ok(0)
        }
    }
}

/// `phr-mcp log verify`: prints one `MISMATCH <kind> seq=<n> …` line per
/// finding and a summary line. Returns the process exit code (0 clean, 1 any
/// difference).
pub fn run_verify(root: &Path, log_path: &Path) -> Result<i32, GitLogError> {
    let report = verify(root, log_path)?;
    if report.not_applicable {
        println!("git log chain not enabled here");
        println!("OK");
        return Ok(0);
    }
    for m in &report.mismatches {
        println!("{m}");
    }
    if report.not_on_disk > 0 {
        println!("not on disk: {}", report.not_on_disk);
    }
    if report.mismatches.is_empty() {
        println!("OK");
        Ok(0)
    } else {
        println!("{} mismatch(es)", report.mismatches.len());
        Ok(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        );
        Command::new("git")
            .args(["config", "user.email", "test@test"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "test"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        dir
    }

    #[test]
    fn the_branch_is_named_on_first_append_and_then_stays() {
        let dir = init_repo();
        assert!(matches!(ref_name(dir.path()), Err(GitLogError::NoChain)));
        try_append(dir.path(), "{}", 1, true).unwrap();
        let first = ref_name(dir.path()).unwrap();
        assert!(first.starts_with(REF_PREFIX), "{first}");
        try_append(dir.path(), "{}", 2, false).unwrap();
        assert_eq!(ref_name(dir.path()).unwrap(), first);
    }

    #[test]
    fn a_damaged_id_file_is_an_error_not_a_new_chain() {
        let dir = init_repo();
        std::fs::write(dir.path().join(".git").join(TREE_ID_FILE), "nonsense").unwrap();
        assert!(matches!(
            try_append(dir.path(), "{}", 1, true),
            Err(GitLogError::Io(_))
        ));
    }

    #[test]
    fn append_then_read_chain_round_trips() {
        let dir = init_repo();
        try_append(dir.path(), r#"{"ts":1,"kind":"hook"}"#, 1, true).unwrap();
        try_append(dir.path(), r#"{"ts":2,"kind":"hook"}"#, 2, false).unwrap();
        let reference = ref_name(dir.path()).unwrap();
        let chain = read_chain(dir.path(), &reference).unwrap();
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0].seq, 1);
        assert_eq!(chain[1].seq, 2);
        assert_eq!(chain[1].entry, r#"{"ts":2,"kind":"hook"}"#);
    }

    #[test]
    fn verify_reports_ok_when_file_matches_chain() {
        let dir = init_repo();
        let log_path = dir.path().join(".phronesis").join("log.jsonl");
        std::fs::create_dir_all(log_path.parent().unwrap()).unwrap();
        let line = r#"{"ts":1,"kind":"hook"}"#;
        try_append(dir.path(), line, 1, true).unwrap();
        std::fs::write(&log_path, format!("{line}\n")).unwrap();
        let report = verify(dir.path(), &log_path).unwrap();
        assert!(report.mismatches.is_empty());
    }
}
