//! Diff-anchored governance (docs/specs/SPEC-diff-anchored-governance.md).
//!
//! A hook sees what a tool call says. This module adds what the working tree
//! shows, so a change is judged however it was made — a shell redirect, a
//! path assembled at run time, a helper script. It is opt-in: nothing here
//! runs unless the project declares `.phronesis/scope.json`.
//!
//! Facts asserted at pre-check:
//!
//! | Fact | When |
//! |---|---|
//! | `path_outside_project(raw)` | a file tool's path resolves outside the project |
//! | `path_outside_scope(rel)` / `path_protected(rel)` | a file tool's path, normalized and with symlinks resolved, is outside `write_scope` / inside `protected` |
//! | `changed_path(rel, kind)` | at a HEAD-moving shell call: every changed, added or deleted path against HEAD, untracked files included |
//! | `change_under(dir, kind)` | the same, once per ancestor directory of each changed path (`tests/unit`, `tests`) |
//! | `change_outside_scope(rel)` / `change_protected(rel)` | the same, for each changed path |
//! | `change_unreadable(rel)` | a changed file too large or not UTF-8 to judge |
//! | `change_imports(rel, module)` | at a HEAD-moving call: a changed Python file imports `module` and its `HEAD` version did not, read from the syntax tree (`crate::syntax::python_imports`) |
//! | `change_dynamic_load(rel, what)` | the same, for a use of the import machinery the change adds (`module:importlib`, `name:exec`) |
//! | `change_untested` | no matching passing run, or the proposed commit identity cannot be established |
//! | `change_untested_because(why)` | with every `change_untested`: a sentence saying what is missing and what to do next |
//! | `change_commit_form_unsupported(reason)` | changed tree with a command outside the supported literal commit forms (also asserts `change_untested` for existing policies) |
//! | `last_test_partial` | the last passing run did not match the declared `test_suite` |
//!
//! Predicate providers also run once per changed file at that moment, with
//! `event.tool_name == "ChangeSet"`, so the facts they derive from content
//! cover shell writes too.
//!
//! A recognised test run has a matching allowed pre/post observation of
//! HEAD, index tree, changed working-tree bytes and modes, and governance
//! digests. Old post-only receipts are historical, not strict acceptance
//! evidence. A staged commit cannot borrow evidence from a divergent
//! working tree. With `"pin_governance": true`, the governance files' digests
//! are pinned at the first hook call and later changes made outside
//! Phronesis block every call until a human resolves them.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::LazyLock;

use fs2::FileExt;
use globset::{Glob, GlobSet, GlobSetBuilder};
use phr::{Fact, ReteNetwork};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const SCOPE_FILE: &str = "scope.json";
const STATE_FILE: &str = "change-set.json";
/// Changed files larger than this are reported as `change_unreadable`.
const MAX_JUDGED_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeFile {
    version: u32,
    #[serde(default)]
    write_scope: Vec<String>,
    #[serde(default)]
    protected: Vec<String>,
    #[serde(default)]
    test_suite: Option<String>,
    #[serde(default)]
    pin_governance: bool,
    #[serde(default)]
    seal_state: bool,
    #[serde(default)]
    git_log: bool,
}

/// A project's declared scope.
pub struct Scope {
    write_scope: GlobSet,
    has_write_scope: bool,
    protected: GlobSet,
    test_suite: Option<regex::Regex>,
    pin_governance: bool,
    seal_state: bool,
    git_log: bool,
}

impl Scope {
    /// Whether runtime state is sealed (`crate::seal`).
    pub fn seal_state(&self) -> bool {
        self.seal_state
    }

    /// Whether every action-log append should also be chained into git
    /// (`crate::git_log`, docs/reference/GIT-LOG.md).
    pub fn git_log(&self) -> bool {
        self.git_log
    }

    fn outside(&self, rel: &str) -> bool {
        self.has_write_scope && !self.write_scope.is_match(rel)
    }

    fn protected(&self, rel: &str) -> bool {
        self.protected.is_match(rel)
    }

    fn is_suite(&self, command: &str) -> bool {
        self.test_suite
            .as_ref()
            .is_none_or(|re| re.is_match(command.trim()))
    }
}

fn globs(patterns: &[String]) -> Result<GlobSet, String> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(Glob::new(pattern).map_err(|e| format!("bad glob {pattern:?}: {e}"))?);
    }
    builder.build().map_err(|e| e.to_string())
}

/// `.phronesis/scope.json`, when the project declares one. A file that exists
/// but cannot be read or parsed is an error, so callers fail closed.
pub fn load_scope(root: &Path) -> Result<Option<Scope>, String> {
    let path = root.join(".phronesis").join(SCOPE_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let file: ScopeFile =
        serde_json::from_str(&text).map_err(|e| format!("invalid {}: {e}", path.display()))?;
    if file.version != 1 {
        return Err(format!(
            "{}: unsupported version {}",
            path.display(),
            file.version
        ));
    }
    let test_suite = file
        .test_suite
        .as_deref()
        .map(regex::Regex::new)
        .transpose()
        .map_err(|e| format!("{}: test_suite: {e}", path.display()))?;
    Ok(Some(Scope {
        has_write_scope: !file.write_scope.is_empty(),
        write_scope: globs(&file.write_scope)?,
        protected: globs(&file.protected)?,
        test_suite,
        pin_governance: file.pin_governance,
        seal_state: file.seal_state,
        git_log: file.git_log,
    }))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    governance: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_test: Option<TestRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    test_attempts: Option<TestAttempts>,
    /// Why the newest test run left no receipt. Read only to explain a
    /// refusal; it never counts as evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    no_receipt: Option<NoReceipt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum NoReceipt {
    /// Started, and no end was seen: interrupted, or still running.
    Unfinished,
    /// Ended, and its output showed neither a pass nor a failure.
    NoResult,
    /// The files or the index were different when it ended.
    Moved,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TestAttempts {
    next_seq: u64,
    latest_required: u64,
    pending: BTreeMap<String, PendingTest>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PendingTest {
    seq: u64,
    fingerprint: String,
    // More than one unmatched pre with the same key is ambiguous, even if
    // their current snapshots happen to match. Do not credit either result.
    remaining: u32,
    before: Option<TestSnapshot>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TestSnapshot {
    tree: String,
    git_identity: GitIdentity,
    governance: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct TestRun {
    tree: String,
    // Old receipts are retained as historical state, but cannot satisfy a
    // new commit check without the additional Git identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    git_identity: Option<GitIdentity>,
    command: String,
    passed: bool,
    suite: bool,
    // The former post-only receipts are historical, not promotion evidence.
    #[serde(default)]
    pre_bound: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    governance_identity: Option<BTreeMap<String, String>>,
}

fn state_path(root: &Path) -> PathBuf {
    root.join(".phronesis").join(STATE_FILE)
}

fn load_state(root: &Path) -> State {
    std::fs::read_to_string(state_path(root))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_state(root: &Path, state: &State) -> std::io::Result<()> {
    let path = state_path(root);
    if state.governance.is_none()
        && state.last_test.is_none()
        && state.test_attempts.is_none()
        && state.no_receipt.is_none()
    {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(state).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, text)?;
    let result = std::fs::rename(&tmp, &path);
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

#[derive(Debug, thiserror::Error)]
pub enum ReceiptStateError {
    #[error("change-set state lock: {0}")]
    Lock(#[source] std::io::Error),
    #[error("change-set state write: {0}")]
    Write(#[source] std::io::Error),
    #[error("test receipt scope: {0}")]
    Scope(String),
    #[error("too many unresolved test receipts; review the active calls and reset the seal")]
    TooManyPending,
}

/// Every change-set read/modify/write transaction holds the same lock, even
/// without optional runtime sealing. Readers see a whole state via rename.
fn update_state<T>(
    root: &Path,
    f: impl FnOnce(&mut State) -> (bool, T),
) -> Result<T, ReceiptStateError> {
    let lock_path = root.join(".phronesis/change-set.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
        .map_err(ReceiptStateError::Lock)?;
    lock.lock_exclusive().map_err(ReceiptStateError::Lock)?;
    let mut state = load_state(root);
    let (changed, value) = f(&mut state);
    if changed {
        save_state(root, &state).map_err(ReceiptStateError::Write)?;
    }
    Ok(value)
}

fn sha_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Paths reported by Git, while retaining the distinction between index
/// and working-tree changes. The path facts remain a conservative union of
/// both (with untracked files), not a candidate-specific graph.
#[derive(Default)]
struct GitChanges {
    // Git porcelain paths are repository-relative, not relative to the
    // project that configured this hook. Keep both coordinate systems.
    top: PathBuf,
    project_prefix: String,
    paths: Vec<(&'static str, String)>,
    staged: bool,
    worktree_dirty: bool,
    // Known generated, *untracked* hook state is not promoted by an
    // ordinary index commit, but a stage-all command would add it.
    runtime_untracked: bool,
}

impl GitChanges {
    fn in_project<'a>(&self, repo_rel: &'a str) -> Option<&'a str> {
        if self.project_prefix.is_empty() {
            Some(repo_rel)
        } else {
            repo_rel
                .strip_prefix(&self.project_prefix)?
                .strip_prefix('/')
        }
    }

    fn scope_path(&self, repo_rel: &str) -> String {
        if let Some(rel) = self.in_project(repo_rel) {
            return rel.to_owned();
        }
        let up = "../".repeat(self.project_prefix.split('/').count());
        format!("{up}{repo_rel}")
    }
}

pub(crate) fn git_output(root: &Path, args: &[&str]) -> Option<Output> {
    Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .ok()
        .filter(|out| out.status.success())
}

/// A small explicit list of generated hook outputs. An unknown path is a
/// regular change even inside .phronesis; all tracked files (including
/// runtime history and authored governance inputs) remain in the identity.
fn untracked_runtime(rel: &str) -> bool {
    if matches!(
        rel,
        ".phronesis/change-set.json"
            | ".phronesis/change-set.json.tmp"
            | ".phronesis/change-set.lock"
            | ".phronesis/log.jsonl"
            | ".phronesis/log.jsonl.1"
            | ".phronesis/graph.jsonl"
            | ".phronesis/graph.jsonl.tmp"
            | ".phronesis/graph.index"
            | ".phronesis/graph.index.tmp"
            | ".phronesis/graph.resolution.json"
            | ".phronesis/graph.resolution.json.tmp"
            | ".phronesis/bindings.json"
            | ".phronesis/bindings.json.tmp"
            | ".phronesis/bindings.json.bak"
            | ".phronesis/java-declarations.json"
            | ".phronesis/journey/events.jsonl"
            | ".phronesis/journey/events.jsonl.tmp"
            | ".phronesis/journey/events.lock"
            | ".phronesis/journey/session"
            | ".phronesis/journey/session.lock"
            | ".phronesis/journey/host"
            | ".phronesis/journey/seq"
            | ".phronesis/journey/agents"
            | ".phronesis/journey/agents.lock"
            | ".phronesis/journey/inflight"
            | ".phronesis/journey/inflight.lock"
            | ".phronesis/journey/turn"
            | ".phronesis/journey/turn.lock"
            | ".phronesis/journey/kalpa"
            | ".phronesis/journey/kalpa.lock"
            | ".phronesis/outcomes/current"
    ) {
        return true;
    }
    // Lifecycle session/host atomic replacements have a PID in their
    // temporary names. Do not exempt arbitrary directory descendants.
    [".phronesis/journey/session.", ".phronesis/journey/host."]
        .into_iter()
        .any(|prefix| {
            rel.strip_prefix(prefix)
                .and_then(|suffix| suffix.strip_suffix(".tmp"))
                .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
        })
}

fn git_changes(root: &Path) -> Option<GitChanges> {
    let out = git_output(root, &["rev-parse", "--show-toplevel"])?;
    let top = PathBuf::from(std::str::from_utf8(&out.stdout).ok()?.strip_suffix('\n')?)
        .canonicalize()
        .ok()?;
    let project = root.canonicalize().ok()?;
    let project_prefix = project
        .strip_prefix(&top)
        .ok()?
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?
        .join("/");
    let out = git_output(
        &top,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=none",
        ],
    )?;
    let mut changes = GitChanges {
        top,
        project_prefix,
        ..GitChanges::default()
    };
    for entry in out.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        if entry.len() < 4 || entry[2] != b' ' {
            return None;
        }
        let code = &entry[..2];
        // A lossy path is not safe evidence: it could alias a different file.
        let rel = std::str::from_utf8(&entry[3..]).ok()?.to_owned();
        if code == b"??" && changes.in_project(&rel).is_some_and(untracked_runtime) {
            changes.runtime_untracked = true;
            continue;
        }
        if code == b"??" {
            changes.worktree_dirty = true;
        } else {
            changes.staged |= code[0] != b' ';
            changes.worktree_dirty |= code[1] != b' ';
        }
        let kind = if code == b"??" || code.contains(&b'A') {
            "added"
        } else if code.contains(&b'D') {
            "deleted"
        } else {
            "modified"
        };
        changes.paths.push((kind, rel));
    }
    changes.paths.sort_by(|a, b| a.1.cmp(&b.1));
    Some(changes)
}

/// The governance files a pin covers, with their content digests.
fn governance_files(root: &Path) -> BTreeMap<String, String> {
    let mut rels: Vec<String> = [
        ".phronesis/rules.json",
        ".phronesis/loader.json",
        ".phronesis/scope.json",
        ".phronesis/journey.json",
        ".phronesis/toolchains.json",
        ".phronesis/confidence.json",
        ".claude/settings.json",
        ".claude/settings.local.json",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Ok(entries) = std::fs::read_dir(root.join(".phronesis/predicates")) {
        for entry in entries.flatten() {
            rels.push(format!(
                ".phronesis/predicates/{}",
                entry.file_name().to_string_lossy()
            ));
        }
    }
    rels.into_iter()
        .map(|rel| {
            let digest = std::fs::read(root.join(&rel))
                .map(|b| sha_hex(&b))
                .unwrap_or_else(|_| "absent".to_string());
            (rel, digest)
        })
        .collect()
}

/// Read actual bytes and Git-relevant file type/mode, without following a
/// symlink as if it were the file it points to. An unreadable/directory path
/// (including a changed submodule) has no supported content identity.
fn worktree_file(path: &Path) -> Option<(&'static str, Vec<u8>)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path).ok()?;
        Some(("120000", target.as_os_str().as_encoded_bytes().to_vec()))
    } else if meta.is_file() {
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o100 != 0 {
                "100755"
            } else {
                "100644"
            }
        };
        #[cfg(not(unix))]
        let mode = "regular"; // Git's index OID still includes executable mode.
        Some((mode, std::fs::read(path).ok()?))
    } else {
        None
    }
}

fn is_absent(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Digest changed working-tree paths, kinds, file modes and raw bytes. This
/// is also retained for the legacy explicit stage-all workflow; unlike the
/// index OID, it is not an exact Git tree identifier.
fn tree_digest(root: &Path, changes: &[(&'static str, String)]) -> Option<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"phronesis-worktree-v2\0");
    for (kind, rel) in changes {
        let path = root.join(rel);
        hasher.update(rel.as_bytes());
        hasher.update([0]);
        hasher.update(kind.as_bytes());
        hasher.update([0]);
        if *kind == "deleted" {
            if !is_absent(&path) {
                return None;
            }
        } else {
            let (mode, bytes) = worktree_file(&path)?;
            hasher.update(mode.as_bytes());
            hasher.update([0]);
            hasher.update(Sha256::digest(&bytes));
        }
    }
    Some(format!("{:x}", hasher.finalize()))
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct GitIdentity {
    base_commit: String,
    index_tree: String,
}

fn git_oid(root: &Path, args: &[&str]) -> Option<String> {
    let out = git_output(root, args)?;
    let oid = std::str::from_utf8(&out.stdout).ok()?.trim();
    (matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| oid.to_owned())
}

/// Skip-worktree/assume-unchanged entries can hide divergence from status.
/// Do not treat such an index as a verified representation of the worktree.
fn index_visible(root: &Path) -> bool {
    git_output(root, &["ls-files", "-v", "-z"]).is_some_and(|out| {
        out.stdout
            .split(|b| *b == 0)
            .all(|entry| entry.is_empty() || entry.starts_with(b"H "))
    })
}

fn receipt_identity(_root: &Path, changes: &GitChanges) -> Option<(String, GitIdentity)> {
    let root = changes.top.as_path();
    if !index_visible(root) {
        return None;
    }
    let identity = GitIdentity {
        base_commit: git_oid(root, &["rev-parse", "--verify", "HEAD^{commit}"])?,
        index_tree: git_oid(root, &["write-tree"])?,
    };
    Some((tree_digest(root, &changes.paths)?, identity))
}

/// Object IDs Git would give these working-tree files with no filter applied.
/// One process serves every path, so no name may hold a line break or start
/// with a quote. `None` when any file cannot be hashed.
fn raw_blob_oids(top: &Path, rels: &[&str]) -> Option<Vec<String>> {
    if rels.is_empty() {
        return Some(Vec::new());
    }
    let mut child = Command::new("git")
        .args(["hash-object", "--no-filters", "--stdin-paths"])
        .current_dir(top)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let input = rels.join("\n") + "\n";
    // Write from another thread: Git answers while it still reads, and a
    // full pipe on both sides would deadlock.
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()).is_ok());
    let out = child.wait_with_output().ok()?;
    if !writer.join().unwrap_or(false) || !out.status.success() {
        return None;
    }
    let oids: Vec<String> = std::str::from_utf8(&out.stdout)
        .ok()?
        .lines()
        .map(str::to_owned)
        .collect();
    (oids.len() == rels.len()).then_some(oids)
}

/// In addition to Git's status result, compare each changed staged entry's
/// raw blob and mode with the actual worktree. This refuses, for example,
/// a clean-filtered file whose observed bytes differ from the index.
///
/// The index is listed once and regular files are hashed in one process, so
/// a large staged change does not start Git once per file.
fn staged_paths_match(changes: &GitChanges) -> bool {
    let top = changes.top.as_path();
    let Some(listing) = git_output(top, &["ls-files", "--stage", "-z"]) else {
        return false;
    };
    let mut index: HashMap<&[u8], (&str, &str)> = HashMap::new();
    for entry in listing.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
            return false;
        };
        let Ok(fields) = std::str::from_utf8(&entry[..tab]) else {
            return false;
        };
        let mut fields = fields.split_ascii_whitespace();
        // A stage other than 0 is an unresolved merge.
        let (Some(mode), Some(oid), Some("0"), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return false;
        };
        index.insert(&entry[tab + 1..], (mode, oid));
    }
    let mut regular = Vec::new();
    let mut expected = Vec::new();
    for (kind, rel) in &changes.paths {
        let path = top.join(rel);
        let entry = index.get(rel.as_bytes());
        if *kind == "deleted" {
            if entry.is_some() || !is_absent(&path) {
                return false;
            }
            continue;
        }
        let (Some((index_mode, oid)), Some((mode, bytes))) = (entry, worktree_file(&path)) else {
            return false;
        };
        let mode_matches = mode == *index_mode
            || (mode == "regular" && matches!(*index_mode, "100644" | "100755"));
        if !mode_matches {
            return false;
        }
        if mode == "120000" || rel.contains(['\n', '\r']) || rel.starts_with('"') {
            // hash-object would follow a link, and its line-delimited input
            // cannot spell such a name. Compare these few one at a time.
            if git_output(top, &["cat-file", "blob", oid]).is_none_or(|out| out.stdout != bytes) {
                return false;
            }
        } else {
            regular.push(rel.as_str());
            expected.push(*oid);
        }
    }
    raw_blob_oids(top, &regular).is_some_and(|actual| actual == expected)
}

/// Legacy stage-all takes raw observed paths and will normalize them only
/// when the eventual Git command runs. Do not invoke clean filters to guess
/// the result: inspect the configuration and effective attributes read-only.
fn stage_all_plain_inputs(changes: &GitChanges) -> bool {
    let root = changes.top.as_path();
    if changes.runtime_untracked {
        return false;
    }
    for (key, default, expected) in [
        ("core.autocrlf", "false", "false"),
        ("core.filemode", "true", "true"),
        ("core.symlinks", "true", "true"),
    ] {
        let Some(out) = git_output(
            root,
            &["config", "--type=bool", "--default", default, "--get", key],
        ) else {
            return false;
        };
        if !std::str::from_utf8(&out.stdout).is_ok_and(|value| value.trim() == expected) {
            return false;
        }
    }
    changes.paths.iter().all(|(kind, rel)| {
        if rel == ".gitattributes" || rel.ends_with("/.gitattributes") {
            return false;
        }
        if *kind == "deleted" {
            return true;
        }
        let Some(out) = git_output(root, &["check-attr", "--all", "-z", "--", rel]) else {
            return false;
        };
        // --all omits unspecified attributes. NUL triplets preserve names
        // and values and avoid mistaking a literal value for a missing attr.
        let fields: Vec<_> = out.stdout.split(|b| *b == 0).collect();
        let Some((last, fields)) = fields.split_last() else {
            return false;
        };
        let mut attrs = fields.chunks_exact(3);
        last.is_empty()
            && attrs.remainder().is_empty()
            && attrs.all(|entry| {
                if entry[0] != rel.as_bytes() {
                    return false;
                }
                match entry[1] {
                    b"text" | b"crlf" | b"ident" | b"eol" => entry[2] == b"unset",
                    // A literal filter/encoding named "unset" is ambiguous
                    // with explicit attr unset. Hold rather than run a filter.
                    b"filter" | b"working-tree-encoding" => false,
                    _ => true,
                }
            })
    })
}

#[derive(Clone, Copy)]
enum CommitForm {
    Index,
    StageAll,
}

/// Deliberately small command language for the evidence gate. Accept literal
/// messages (including newlines inside quotes), repeated messages and
/// tree-neutral signoff/signing/quiet options. Never treat substitutions,
/// pathspecs, amend, -a, cwd changes or arbitrary shell composition as an
/// observed index promotion.
fn commit_form(command: &str) -> Option<CommitForm> {
    static PLAIN: LazyLock<regex::Regex> = LazyLock::new(|| {
        // A single-quoted word is literal; within double quotes, expansions
        // and escapes remain unsupported. Bare arguments have no shell
        // metacharacters. No newlines outside quotes are accepted.
        let literal = r#"(?:[A-Za-z0-9_.+/-]+|'[^'\x00]*'|"[^"$`\\!\x00]*")"#;
        let message = format!(
            r"(?:-m[ \t]+{literal}|--message[ \t]+{literal}|--message={literal}|-m{literal})"
        );
        let flag = r"(?:-q|--quiet|-s|--signoff|-S|--gpg-sign|--no-gpg-sign)";
        regex::Regex::new(&format!(
            r"^git[ \t]+commit(?:[ \t]+{flag})*[ \t]+{message}(?:[ \t]+(?:{flag}|{message}))*$"
        ))
        .expect("static commit pattern")
    });
    let (form, commit) = if let Some(commit) = command.trim().strip_prefix("git add -A && ") {
        (CommitForm::StageAll, commit)
    } else {
        (CommitForm::Index, command.trim())
    };
    PLAIN.is_match(commit).then_some(form)
}

fn tested_candidate(
    root: &Path,
    changes: &GitChanges,
    command: &str,
    run: Option<&TestRun>,
) -> bool {
    let Some(run) = run.filter(|r| {
        r.passed && r.pre_bound && r.governance_identity.as_ref() == Some(&governance_files(root))
    }) else {
        return false;
    };
    // A project-local test receipt cannot certify proposed changes in a
    // sibling project, even if the entire repository identity is available.
    if changes
        .paths
        .iter()
        .any(|(_, rel)| changes.in_project(rel).is_none())
    {
        return false;
    }
    let supported = match commit_form(command) {
        Some(CommitForm::Index) => {
            changes.staged && !changes.worktree_dirty && staged_paths_match(changes)
        }
        Some(CommitForm::StageAll) => {
            (!changes.staged || (!changes.worktree_dirty && staged_paths_match(changes)))
                && stage_all_plain_inputs(changes)
        }
        None => false,
    };
    supported
        && receipt_identity(root, changes).is_some_and(|(tree, identity)| {
            run.tree == tree && run.git_identity.as_ref() == Some(&identity)
        })
}

fn runs_tests(command: &str) -> bool {
    static TEST: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"test\b").expect("static pattern"));
    TEST.is_match(command)
}

/// Changed files that a plain `git commit` would leave out.
fn unstaged_files(changes: &GitChanges) -> Vec<String> {
    let listed = |args: &[&str]| {
        git_output(&changes.top, args)
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default()
    };
    let text = listed(&["diff", "--name-only", "-z"])
        + listed(&["ls-files", "--others", "--exclude-standard", "-z"]).as_str();
    text.split('\0')
        .filter(|rel| !rel.is_empty() && !changes.in_project(rel).is_some_and(untracked_runtime))
        .map(str::to_owned)
        .collect()
}

/// Say what [`tested_candidate`] found missing, and the next step. This only
/// explains a refusal that has been decided: it must never decide one.
fn untested_because(
    root: &Path,
    changes: &GitChanges,
    form: Option<CommitForm>,
    state: &State,
) -> String {
    const AGAIN: &str =
        "Run the full tests again as a command of their own, then commit in a separate command.";
    let stages_all = matches!(form, Some(CommitForm::StageAll));
    if changes.worktree_dirty && !(stages_all && !changes.staged) {
        let files = unstaged_files(changes);
        let more = files.len().saturating_sub(5);
        let mut names = files.into_iter().take(5).collect::<Vec<_>>().join(", ");
        if more > 0 {
            names += &format!(" and {more} more");
        }
        return format!(
            "These changed files are not staged, so the tests ran with something this commit leaves out: {names}. Stage them too (or undo them if they should not be kept). {AGAIN}"
        );
    }
    let Some(run) = state.last_test.as_ref() else {
        return match state.no_receipt {
            None => format!("No test run has been seen. {AGAIN}"),
            Some(NoReceipt::Unfinished) => {
                format!("The last test run was not seen to finish. {AGAIN}")
            }
            Some(NoReceipt::NoResult) => "The output of the last test run did not show whether the tests passed. Run the full tests again as a command of their own, with no pipe, filter or redirect (such as tail or grep), then commit in a separate command.".to_string(),
            Some(NoReceipt::Moved) => format!(
                "Files were staged or changed by the same command that ran the tests, so the run does not count. Everything is staged now: leave it. {AGAIN}"
            ),
        };
    };
    if !run.passed {
        return format!("The last test run failed. Fix it and stage the fix. {AGAIN}");
    }
    let now = receipt_identity(root, changes);
    let (Some((tree, identity)), Some(tested)) = (now, run.git_identity.as_ref()) else {
        return format!(
            "The state of this repository could not be compared with the last test run. {AGAIN}"
        );
    };
    if tested.base_commit != identity.base_commit {
        return format!("No full test run has been seen since the last commit. {AGAIN}");
    }
    if run.tree != tree {
        return format!("Files have changed since the last test run. {AGAIN}");
    }
    if tested.index_tree != identity.index_tree {
        return format!(
            "The tests passed, but before these files were staged. Everything is staged now: leave it. {AGAIN}"
        );
    }
    if run.governance_identity.as_ref() != Some(&governance_files(root)) {
        return format!("The Phronesis settings have changed since the last test run. {AGAIN}");
    }
    if form.is_none() {
        return "The tests have passed on exactly this; only the form of the commit command is in the way.".to_string();
    }
    "The tests passed, but these files cannot be matched with what was tested.".to_string()
}

fn fact(predicate: &str, args: Vec<String>) -> Fact {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    Fact {
        id: crate::fact_id::fact_id(predicate, &refs),
        predicate: predicate.to_string(),
        args,
        timestamp: 0,
        source: Some("change_set".to_string()),
    }
}

/// Where a file tool's path really lands, relative to the root; `None` when
/// it resolves outside the project.
fn landing(root: &Path, raw: &str) -> Option<String> {
    let lexical = crate::hook_facts::lexical_normalize(&root.join(raw));
    let resolved = crate::hook_facts::canonicalize_existing_prefix(&lexical);
    let canon_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let rel = resolved.strip_prefix(&canon_root).ok()?;
    let rel = rel.to_string_lossy().replace('\\', "/");
    (!rel.is_empty()).then_some(rel)
}

/// The pin check: governance files changed since they were pinned. Returns
/// the changed paths; records the baseline when the scope asks for a pin and
/// there is none.
///
/// Recorded pins are checked whatever the scope file says now, and when it is
/// gone. The scope file is itself pinned, so rewriting or deleting it shows
/// up here instead of switching the check off. A person accepts a changed
/// file with `phr-mcp seal reset` ([`accept_governance`]).
pub fn pinned_changes(
    root: &Path,
    scope: Option<&Scope>,
) -> Result<Vec<String>, ReceiptStateError> {
    // No scope or pin: do not create runtime files for an unpinned project.
    if load_state(root).governance.is_none() && !scope.is_some_and(|s| s.pin_governance) {
        return Ok(Vec::new());
    }
    update_state(root, |state| {
        let Some(pinned) = &state.governance else {
            let should_pin = scope.is_some_and(|s| s.pin_governance);
            if should_pin {
                state.governance = Some(governance_files(root));
            }
            return (should_pin, Vec::new());
        };
        let now = governance_files(root);
        let mut changed: Vec<String> = now
            .iter()
            .filter(|(rel, digest)| pinned.get(*rel) != Some(*digest))
            .map(|(rel, _)| rel.clone())
            .collect();
        // A pinned file that is no longer listed (a removed predicate provider).
        changed.extend(
            pinned
                .iter()
                .filter(|(rel, digest)| !now.contains_key(*rel) && digest.as_str() != "absent")
                .map(|(rel, _)| rel.clone()),
        );
        changed.sort();
        (false, changed)
    })
}

/// `phr-mcp seal reset`: pin the governance files as they are now when the
/// scope asks for a pin, and drop the pins when it does not. Returns a line
/// saying which.
pub fn accept_governance(root: &Path, scope: Option<&Scope>) -> String {
    update_state(root, |state| {
        let had = state.governance.is_some();
        // Human acceptance/reset must not carry pending or prior test
        // authority across the policy boundary.
        let cleared = state.last_test.take().is_some() | state.test_attempts.take().is_some();
        if scope.is_some_and(|s| s.pin_governance) {
            state.governance = Some(governance_files(root));
            (true, "governance files pinned as they are now".to_string())
        } else if had {
            state.governance = None;
            (
                true,
                "governance pin switched off: scope.json no longer asks for it".to_string(),
            )
        } else {
            (cleared, "governance files are not pinned here".to_string())
        }
    })
    .unwrap_or_else(|error| format!("governance pin update failed: {error}"))
}

/// Re-pin the governance files: called after Phronesis itself rewrites one
/// (MCP autosave), so its own edits are not mistaken for tampering.
pub fn repin(root: &Path) {
    if load_state(root).governance.is_some()
        && let Err(error) = update_state(root, |state| {
            let pinned = state.governance.is_some();
            if pinned {
                state.governance = Some(governance_files(root));
            }
            (pinned, ())
        })
    {
        eprintln!("phronesis: governance pin update failed: {error}");
    }
}

/// Failure to establish diff-anchored governance inputs. Both host
/// adapters log this stage and message rather than a fabricated rule hit.
pub(crate) struct PreflightFailure {
    pub(crate) stage: &'static str,
    pub(crate) message: String,
}

/// Check scope, the runtime seal, and governance pins before loading rules.
/// Existing pins and seals remain in force even when scope was removed.
pub(crate) fn check_preflight(
    root: &Path,
    sealed: &Result<Option<Vec<String>>, String>,
) -> Result<Option<Scope>, PreflightFailure> {
    let scope = load_scope(root).map_err(|message| PreflightFailure {
        stage: "scope",
        message,
    })?;
    let problem = match sealed {
        Ok(Some(tampered)) if !tampered.is_empty() => Some(crate::seal::tamper_message(tampered)),
        Ok(_) => None,
        Err(message) => Some(message.clone()),
    };
    if let Some(message) = problem {
        return Err(PreflightFailure {
            stage: "runtime_state",
            message,
        });
    }
    let pinned = pinned_changes(root, scope.as_ref()).map_err(|error| PreflightFailure {
        stage: "runtime_state",
        message: error.to_string(),
    })?;
    if !pinned.is_empty() {
        return Err(PreflightFailure {
            stage: "governance_pinned",
            message: format!(
                "pinned governance files changed outside Phronesis: {}. A human must review them and run `phr-mcp seal reset` to accept them before any tool call is allowed",
                pinned.join(", ")
            ),
        });
    }
    Ok(scope)
}

/// What a pre-check needs to know about the call.
pub struct PreCall<'a> {
    pub tool_name: &'a str,
    pub file_path: &'a str,
    pub command: &'a str,
    pub phase: &'a str,
}

fn is_file_tool(tool: &str) -> bool {
    matches!(
        tool,
        "Edit" | "Write" | "MultiEdit" | "replace" | "write_file" | "apply_patch"
    )
}

fn is_shell_tool(tool: &str) -> bool {
    matches!(tool, "Bash" | "run_shell_command")
}

/// Assert the change-set facts for one pre-check. Errors are reasons to
/// fail closed.
pub async fn assert_pre_facts(
    network: &ReteNetwork,
    root: &Path,
    scope: &Scope,
    call: &PreCall<'_>,
) -> Result<(), String> {
    let mut facts = Vec::new();
    if is_file_tool(call.tool_name) && !call.file_path.is_empty() {
        match landing(root, call.file_path) {
            None => facts.push(fact(
                "path_outside_project",
                vec![call.file_path.to_string()],
            )),
            Some(rel) => {
                if scope.outside(&rel) {
                    facts.push(fact("path_outside_scope", vec![rel.clone()]));
                }
                if scope.protected(&rel) {
                    facts.push(fact("path_protected", vec![rel]));
                }
            }
        }
    }
    let judge_change_set = is_shell_tool(call.tool_name)
        && crate::lifecycle::outcome::command_may_move_head(call.command);
    let snapshot = judge_change_set.then(|| git_changes(root)).flatten();
    if judge_change_set && snapshot.is_none() {
        // A strict policy must not silently accept on a failed Git probe.
        facts.push(fact("change_untested", Vec::new()));
        facts.push(fact(
            "change_untested_because",
            vec!["Git could not list the changes.".to_string()],
        ));
    }
    if let Some(snapshot) = snapshot {
        let changes = &snapshot.paths;
        for (kind, repo_rel) in changes {
            let rel = snapshot.scope_path(repo_rel);
            facts.push(fact("changed_path", vec![rel.clone(), kind.to_string()]));
            let mut dir = Path::new(rel.as_str()).parent();
            while let Some(d) = dir.filter(|d| !d.as_os_str().is_empty()) {
                let under = d.to_string_lossy().replace('\\', "/");
                facts.push(fact("change_under", vec![under, kind.to_string()]));
                dir = d.parent();
            }
            if snapshot.in_project(repo_rel).is_none() || scope.outside(&rel) {
                facts.push(fact("change_outside_scope", vec![rel.clone()]));
            }
            if scope.protected(&rel) {
                facts.push(fact("change_protected", vec![rel.clone()]));
            }
        }
        let form = commit_form(call.command);
        // An ordinary index commit cannot add untracked generated runtime
        // output. Potential stage-all/unsupported forms may promote it.
        if !changes.is_empty()
            || (snapshot.runtime_untracked && !matches!(form, Some(CommitForm::Index)))
        {
            if form.is_none() {
                facts.push(fact(
                    "change_commit_form_unsupported",
                    vec!["unsupported-shell-or-commit-options".to_string()],
                ));
            }
            let state = load_state(root);
            if !tested_candidate(root, &snapshot, call.command, state.last_test.as_ref()) {
                facts.push(fact("change_untested", Vec::new()));
                facts.push(fact(
                    "change_untested_because",
                    vec![untested_because(root, &snapshot, form, &state)],
                ));
            }
            if state
                .last_test
                .as_ref()
                .is_some_and(|run| run.passed && !run.suite)
            {
                facts.push(fact("last_test_partial", Vec::new()));
            }
        }
        for fact in facts.drain(..) {
            network.assert_fact(fact).await.map_err(|e| e.to_string())?;
        }
        judge_contents(network, root, &snapshot, call.phase).await?;
    }
    for fact in facts {
        network.assert_fact(fact).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Run the project's predicate providers over every changed file's content.
async fn judge_contents(
    network: &ReteNetwork,
    root: &Path,
    changes: &GitChanges,
    phase: &str,
) -> Result<(), String> {
    for (rel, path, contents) in read_changed(changes) {
        let Some((old_content, new_content)) = contents else {
            unreadable(network, &rel).await?;
            continue;
        };
        if rel.ends_with(".py") {
            let (imports, dynamic) =
                crate::syntax::python_imports::added(&old_content, &new_content);
            for module in imports {
                let item = fact("change_imports", vec![rel.clone(), module]);
                network.assert_fact(item).await.map_err(|e| e.to_string())?;
            }
            for what in dynamic {
                let item = fact("change_dynamic_load", vec![rel.clone(), what]);
                network.assert_fact(item).await.map_err(|e| e.to_string())?;
            }
        }
        let event = crate::predicate_provider::ProviderEvent {
            phase: phase.to_string(),
            tool_name: "ChangeSet".to_string(),
            file_path: path.to_string_lossy().into_owned(),
            file_rel: rel.clone(),
            files: Vec::new(),
            old_content,
            new_content,
            command: String::new(),
            output: String::new(),
        };
        crate::predicate_provider::assert_facts(network, root, &event)
            .await
            .map_err(|e| format!("predicate provider on {rel}: {e}"))?;
    }
    Ok(())
}

/// One changed file's `(old, new)` contents, or `None` when it cannot be judged.
type Judged = (String, PathBuf, Option<(String, String)>);

/// Read every changed file and its `HEAD` version. Kept out of the async path
/// so all disk and `git` I/O happens in one synchronous place. Deleted files
/// and non-files (a directory, a dangling symlink) are skipped; a file over
/// the size cap or one that cannot be read is returned as `None` so the
/// caller asserts `change_unreadable` for it.
fn read_changed(changes: &GitChanges) -> Vec<Judged> {
    let mut out = Vec::new();
    for (kind, repo_rel) in &changes.paths {
        let rel = changes.scope_path(repo_rel);
        if *kind == "deleted" {
            continue;
        }
        let path = changes.top.join(repo_rel);
        let new_content = match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_JUDGED_BYTES => {
                std::fs::read_to_string(&path).ok()
            }
            Ok(meta) if meta.is_file() => None,
            _ => continue,
        };
        let Some(new_content) = new_content else {
            out.push((rel, path, None));
            continue;
        };
        let old_content = if *kind == "added" {
            String::new()
        } else {
            Command::new("git")
                .args(["show", &format!("HEAD:{repo_rel}")])
                .current_dir(&changes.top)
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
                .unwrap_or_default()
        };
        out.push((rel, path, Some((old_content, new_content))));
    }
    out
}

async fn unreadable(network: &ReteNetwork, rel: &str) -> Result<(), String> {
    network
        .assert_fact(fact("change_unreadable", vec![rel.to_string()]))
        .await
        .map_err(|e| e.to_string())
}

/// One already allowed shell invocation. Host, session, tool id and the
/// actual input all matter; an id alone is not authority to credit a run.
pub(crate) struct TestCall<'a> {
    pub host: &'a str,
    pub session_id: Option<&'a str>,
    pub tool_use_id: Option<&'a str>,
    pub tool: &'a str,
    pub tool_input: Option<&'a serde_json::Value>,
    pub command: &'a str,
}

impl TestCall<'_> {
    fn has_correlation(&self) -> bool {
        self.tool_use_id.is_some_and(|id| !id.is_empty())
            || self.session_id.is_some_and(|id| !id.is_empty())
    }

    fn fingerprint(&self) -> String {
        sha_hex(
            &serde_json::to_vec(&(self.tool, self.tool_input, self.command)).unwrap_or_default(),
        )
    }

    fn key(&self) -> String {
        // Hosts which lack a tool id can still pair an unambiguous single
        // call with identical input. Do not conflate it with an explicit id.
        let fingerprint = self.fingerprint();
        let id = self.tool_use_id.filter(|id| !id.is_empty());
        sha_hex(
            &serde_json::to_vec(&(
                self.host,
                self.session_id,
                id,
                id.is_none().then_some(fingerprint),
            ))
            .unwrap_or_default(),
        )
    }
}

fn test_snapshot(root: &Path) -> Option<TestSnapshot> {
    let (tree, git_identity) = receipt_identity(root, &git_changes(root)?)?;
    Some(TestSnapshot {
        tree,
        git_identity,
        governance: governance_files(root),
    })
}

/// Record only an allowed pre-call, as close to the actual invocation as the
/// hook protocol permits. A new attempt of the explicitly declared suite
/// replaces older confidence in that suite, even if no tests run or no post
/// arrives. An unrelated ad hoc diagnostic with no outcomes does not.
pub(crate) fn begin_test_run(root: &Path, call: &TestCall<'_>) -> Result<(), ReceiptStateError> {
    if !is_shell_tool(call.tool) || std::env::var_os("PHRONESIS_NO_JOURNEY").is_some() {
        return Ok(());
    }
    let Some(scope) = load_scope(root).map_err(ReceiptStateError::Scope)? else {
        return Ok(());
    };
    let required = scope.test_suite.is_some() && scope.is_suite(call.command);
    if !required && !crate::outcomes::adapter::handles(root, call.command) {
        return Ok(());
    }
    update_state(root, |state| {
        let key = call.key();
        let attempts = state
            .test_attempts
            .get_or_insert_with(TestAttempts::default);
        // Do not silently evict unresolved keys: a delayed old post could be
        // mistaken for a new same-input call. Require explicit operator reset
        // after an exceptional number of abandoned attempts.
        if attempts.pending.len() >= 1024 && !attempts.pending.contains_key(&key) {
            return (false, Err(ReceiptStateError::TooManyPending));
        }
        attempts.next_seq = attempts.next_seq.saturating_add(1);
        let seq = attempts.next_seq;
        if required {
            attempts.latest_required = seq;
            state.last_test = None;
            state.no_receipt = Some(NoReceipt::Unfinished);
        }
        if let Some(prior) = attempts.pending.get_mut(&key) {
            // Duplicate ids and concurrent identical no-id payloads are not
            // independently attributable. Both posts must be refused.
            prior.remaining = prior.remaining.saturating_add(1);
            prior.before = None;
        } else {
            attempts.pending.insert(
                key,
                PendingTest {
                    seq,
                    fingerprint: call.fingerprint(),
                    remaining: 1,
                    before: call
                        .has_correlation()
                        .then(|| test_snapshot(root))
                        .flatten(),
                },
            );
        }
        (true, Ok(()))
    })?
}

/// Post-check: a matching allowed pre must exist and its exact identity must
/// equal the post observation. Consuming the entry and replacing the receipt
/// are one state transaction. This is not an isolated runner: a transient
/// mutate-and-restore, untracked ignored inputs and later commit hooks remain
/// unproven, as do per-test execution names and producer attestations.
pub(crate) fn record_test_run(
    root: &Path,
    call: &TestCall<'_>,
    matched_inflight: bool,
    outcome_tags: &[String],
) {
    let Ok(Some(scope)) = load_scope(root) else {
        return;
    };
    let passed = outcome_tags.iter().any(|t| t == "outcome:test_pass");
    let failed = outcome_tags.iter().any(|t| t == "outcome:test_fail");
    let required = scope.test_suite.is_some() && scope.is_suite(call.command);
    // A prior recognized command may no longer match after a parser edit;
    // consume its pending witness anyway. Avoid reparsing all toolchains on
    // unrelated no-outcome shell posts.
    if !passed && !failed && !required && load_state(root).test_attempts.is_none() {
        return;
    }
    if let Err(error) = update_state(root, |state| {
        let mut before = None;
        let mut superseded = false;
        let mut consumed = false;
        if let Some(attempts) = state.test_attempts.as_mut() {
            let key = call.key();
            if let Some(attempt) = attempts.pending.get_mut(&key) {
                consumed = true;
                superseded = attempt.seq < attempts.latest_required;
                if attempt.remaining > 1 {
                    attempt.remaining -= 1;
                } else if let Some(attempt) = attempts.pending.remove(&key)
                    && matched_inflight
                    && attempt.fingerprint == call.fingerprint()
                {
                    before = attempt.before;
                }
            }
            if attempts.pending.is_empty() {
                state.test_attempts = None;
            }
        }
        // Never let an older concurrently running attempt resurrect a suite
        // superseded by a new required one, even if its tree is identical.
        if superseded {
            return (consumed, ());
        }
        if !passed && !failed {
            // No execution evidence from this call. A required attempt was
            // already invalidated at its allowed pre; unmatched required
            // posts also cannot retain an old pass.
            let cleared = required && state.last_test.take().is_some();
            let explained = required || runs_tests(call.command);
            if explained {
                state.no_receipt = Some(NoReceipt::NoResult);
            }
            return (consumed || cleared || explained, ());
        }
        let after = test_snapshot(root);
        let seen = before.is_some();
        state.last_test = before
            .filter(|before| Some(before) == after.as_ref())
            .map(|snapshot| TestRun {
                tree: snapshot.tree,
                git_identity: Some(snapshot.git_identity),
                command: call.command.to_string(),
                passed: passed && !failed,
                suite: scope.is_suite(call.command),
                pre_bound: true,
                governance_identity: Some(snapshot.governance),
            });
        state.no_receipt = match (&state.last_test, seen) {
            (Some(_), _) => None,
            (None, true) => Some(NoReceipt::Moved),
            (None, false) => Some(NoReceipt::Unfinished),
        };
        if state.last_test.is_none() {
            eprintln!(
                "phronesis: test receipt not recorded: missing, ambiguous, or changed pre/post identity"
            );
        }
        (true, ())
    }) {
        eprintln!("phronesis: test receipt not recorded: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(write: &[&str], protected: &[&str]) -> Scope {
        let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        Scope {
            has_write_scope: !write.is_empty(),
            write_scope: globs(&own(write)).unwrap(),
            protected: globs(&own(protected)).unwrap(),
            test_suite: None,
            pin_governance: false,
            seal_state: false,
            git_log: false,
        }
    }

    #[test]
    fn scope_matches_globs_and_an_empty_scope_allows_everything() {
        let s = scope(&["src/app/**", "tests/**"], &["docs/**"]);
        assert!(!s.outside("src/app/x.py"));
        assert!(s.outside("src/core/x.py"));
        assert!(s.protected("docs/a.md"));
        assert!(!scope(&[], &[]).outside("anything"));
    }

    #[test]
    fn landing_normalizes_and_refuses_paths_outside_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        assert_eq!(landing(root, "a/b/../c.py").as_deref(), Some("a/c.py"));
        assert_eq!(
            landing(root, &format!("{}/./a//x.py", root.display())).as_deref(),
            Some("a/x.py")
        );
        assert_eq!(landing(root, "/etc/passwd"), None);
        assert_eq!(landing(root, "../outside.py"), None);
    }

    #[test]
    fn a_malformed_scope_file_is_an_error_not_an_absence() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".phronesis")).unwrap();
        std::fs::write(
            dir.path().join(".phronesis/scope.json"),
            "{\"version\": 1, \"oops\": 1}",
        )
        .unwrap();
        assert!(load_scope(dir.path()).is_err());
        std::fs::remove_file(dir.path().join(".phronesis/scope.json")).unwrap();
        assert!(load_scope(dir.path()).unwrap().is_none());
    }
}
