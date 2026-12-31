//! Security boundary: path validation, size limits, and input sanity checks.
//!
//! All untrusted inputs (MCP tool params, hook payloads, file paths) must pass
//! through these helpers before reaching engine state or filesystem I/O.

use std::io::Read;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Maximum length of any single string input (rule ID, fact arg, predicate, etc.).
pub const MAX_STRING_LEN: usize = 64 * 1024;

/// Maximum number of arguments in a single condition or action.
pub const MAX_ARGS_PER_ITEM: usize = 256;

/// Maximum rules allowed in the network.
pub const MAX_RULES: usize = 10_000;

/// Maximum facts allowed in working memory.
pub const MAX_FACTS: usize = 100_000;

/// Maximum accumulated consequences. Older consequences are evicted FIFO.
pub const MAX_CONSEQUENCES: usize = 10_000;

/// Maximum bytes of stdin a hook will read before erroring out.
///
/// Sized to accommodate an Edit/Write payload — the JSON wraps the file content
/// or the new_string, so the payload can be larger than the file itself.
pub const MAX_PAYLOAD_BYTES: u64 = 10 * 1024 * 1024;

/// Default maximum bytes for any single file read from disk.
///
/// Rule of thumb: source files are typically <100KB; markdown docs <1MB. Files
/// larger than this are unlikely to benefit from rule-based validation and
/// risk DoS by inflating working-memory usage. Override at runtime by setting
/// `PHRONESIS_MAX_FILE_BYTES` (decimal bytes).
pub const MAX_FILE_BYTES_DEFAULT: u64 = 1024 * 1024;

/// Hard ceiling on the runtime override. No matter what `PHRONESIS_MAX_FILE_BYTES`
/// is set to, the cap will never exceed this value. Prevents a misconfigured
/// override from re-introducing the unbounded-read class of bug.
pub const MAX_FILE_BYTES_CEILING: u64 = 64 * 1024 * 1024;

/// Maximum bytes of file content stored as a single fact argument.
///
/// Even when a file is small enough to read fully, storing its entire content
/// as a fact arg in working memory is wasteful — the RETE engine doesn't index
/// on free-form text, and pattern checks operate on the borrowed string slice.
/// Above this size, hooks skip the `file_content` fact assertion and rely only
/// on pattern-matched facts.
pub const MAX_FACT_CONTENT_BYTES: usize = 256 * 1024;

/// Return the effective max file-read cap, honoring the `PHRONESIS_MAX_FILE_BYTES`
/// env var when set and parseable, otherwise the default. Always bounded by
/// `MAX_FILE_BYTES_CEILING`.
pub fn max_file_bytes() -> u64 {
    let raw = std::env::var("PHRONESIS_MAX_FILE_BYTES")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(MAX_FILE_BYTES_DEFAULT);
    raw.min(MAX_FILE_BYTES_CEILING)
}

#[derive(Debug, Error)]
pub enum SecurityError {
    #[error("path is empty")]
    EmptyPath,
    #[error("path contains '..' traversal: {0}")]
    PathTraversal(String),
    #[error("path is outside project root: {0}")]
    PathOutsideRoot(String),
    #[error("path not found: {0}")]
    PathNotFound(String),
    #[error("path has wrong extension (expected {expected}): {path}")]
    InvalidExtension { expected: String, path: String },
    #[error("string field '{field}' is too long: {actual} bytes (max {max})")]
    StringTooLong {
        field: &'static str,
        actual: usize,
        max: usize,
    },
    #[error("too many {kind}: {count} (max {max})")]
    LimitExceeded {
        kind: &'static str,
        count: usize,
        max: usize,
    },
    #[error("io error on {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// Return the project root directory.
///
/// Honors `PHRONESIS_PROJECT_ROOT` as an explicit override (returned verbatim,
/// no discovery). Otherwise walks up from the current working directory to find
/// the governing root via [`resolve_project_root`]. The returned path is not
/// guaranteed to exist or be canonical.
pub fn project_root() -> PathBuf {
    if let Some(override_root) = std::env::var("PHRONESIS_PROJECT_ROOT")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        return override_root;
    }
    let start = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    resolve_project_root(&start)
}

/// Walk up from `start` to find the governing project root — the nearest
/// ancestor (or its main checkout) that is [governed](is_governed), i.e. whose
/// `.phronesis/` holds a rules config.
///
/// Discovery precedence at each ancestor, nearest first:
/// - a governed ancestor governs — a worktree that copy-initialized its own
///   `.phronesis` is governed by its own state, not the main checkout's;
/// - otherwise, when the ancestor is a git *worktree* (its `.git` is a file
///   pointer) and is not governed itself, the main checkout is probed via the
///   `gitdir:` pointer and governs when it is governed;
/// - an ungoverned directory does not govern even when it carries a
///   `.phronesis/` — a stray journey-only dir left by an older hook must not
///   stop the walk and ungovern its subtree — so the walk continues, and a
///   tree with no governed ancestor anywhere falls through to `start`,
///   reproducing the pre-discovery fail-open behavior. Hooks do not write
///   into that fallback root (see [`is_governed`]).
///
/// Exposed separately from [`project_root`] so the worktree-aware discovery can
/// be exercised without changing the process working directory.
/// Result of discovering whether a directory (or `PHRONESIS_PROJECT_ROOT`)
/// belongs to a governed Phronesis project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GovernanceDiscovery {
    /// A governed project root was found (nearest governed ancestor, its linked
    /// worktree's main checkout, or an explicit governed `PHRONESIS_PROJECT_ROOT`).
    Governed(PathBuf),
    /// Discovery confirmed no governance configuration exists along the path.
    Ungoverned(PathBuf),
    /// Governance could not be ruled out because probing encountered an error
    /// (for example, `PermissionDenied` on `.phronesis/`, its `packs/` dir, a
    /// worktree `.git` pointer, an ancestor directory, or `current_dir()`).
    ProbeError(String),
}

/// Discover whether the current process is inside a governed project in one
/// walk (#184).
///
/// Honors `PHRONESIS_PROJECT_ROOT` by probing only that explicit directory
/// (never walking ancestors). Otherwise walks up from `current_dir()`, checking
/// each ancestor and — for linked git worktrees — its main checkout before
/// moving outward. Any non-absence filesystem error stops the walk immediately
/// and returns [`GovernanceDiscovery::ProbeError`] rather than silently falling
/// back to an outer project or treating the tree as ungoverned.
pub fn discover_project_root() -> GovernanceDiscovery {
    if let Some(override_root) = std::env::var("PHRONESIS_PROJECT_ROOT")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        return discover_single_dir_with(&override_root, &probe_governance_candidate);
    }
    match std::env::current_dir() {
        Ok(start) => discover_project_root_from(&start),
        Err(error) => {
            GovernanceDiscovery::ProbeError(format!("cannot read the working directory: {error}"))
        }
    }
}

/// [`discover_project_root`] from an explicit start directory.
pub fn discover_project_root_from(start: &Path) -> GovernanceDiscovery {
    discover_project_root_with(
        start,
        &probe_governance_candidate,
        &probe_main_checkout_root,
    )
}

pub fn resolve_project_root(start: &Path) -> PathBuf {
    match discover_project_root_from(start) {
        GovernanceDiscovery::Governed(root) | GovernanceDiscovery::Ungoverned(root) => root,
        GovernanceDiscovery::ProbeError(_) => start.to_path_buf(),
    }
}

/// True when `root` is a governed phronesis project: its `.phronesis/` holds a
/// rules config — `rules.json` (which `phr-mcp init` always writes, even with
/// `--packs none`), a layered `loader.json`, or a non-empty `packs/` dir. A
/// bare `.phronesis/` is not enough: hooks fired from an ungoverned directory
/// used to leave journey-only `.phronesis/journey/` dirs behind, and those must
/// neither stop the project-root walk nor be written to again.
pub fn is_governed(root: &Path) -> bool {
    matches!(
        probe_single_dir(root, &probe_governance_candidate),
        DirProbe::Governed
    )
}

fn probe_governance_candidate(path: &Path, is_packs_dir: bool) -> std::io::Result<bool> {
    if is_packs_dir {
        std::fs::read_dir(path).map(|mut entries| entries.next().is_some())
    } else {
        std::fs::metadata(path).map(|meta| meta.is_file())
    }
}

enum DirProbe {
    Governed,
    Absent,
    Error(String),
}

enum WorktreeProbe {
    Found(PathBuf),
    Absent,
    Error(String),
}

fn probe_single_dir(dir: &Path, exists: &dyn Fn(&Path, bool) -> std::io::Result<bool>) -> DirProbe {
    use std::io::ErrorKind;
    for (candidate, is_packs_dir) in [
        (crate::rules_file::default_path(dir), false),
        (crate::rule_layers::config_path(dir), false),
        (dir.join(crate::language_packs::registry::PACKS_DIR), true),
    ] {
        match exists(&candidate, is_packs_dir) {
            Ok(true) => return DirProbe::Governed,
            Ok(false) => {}
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => {
                return DirProbe::Error(format!(
                    "cannot tell whether {} is governed: {} ({error})",
                    dir.display(),
                    candidate.display()
                ));
            }
        }
    }
    DirProbe::Absent
}

fn discover_single_dir_with(
    dir: &Path,
    exists: &dyn Fn(&Path, bool) -> std::io::Result<bool>,
) -> GovernanceDiscovery {
    match probe_single_dir(dir, exists) {
        DirProbe::Governed => GovernanceDiscovery::Governed(dir.to_path_buf()),
        DirProbe::Absent => GovernanceDiscovery::Ungoverned(dir.to_path_buf()),
        DirProbe::Error(reason) => GovernanceDiscovery::ProbeError(reason),
    }
}

/// The three-way walk behind [`discover_project_root`], with filesystem probes
/// injected so every failure mode can be tested deterministically (including in
/// root containers where `chmod 000` is bypassed).
fn discover_project_root_with(
    start: &Path,
    exists: &dyn Fn(&Path, bool) -> std::io::Result<bool>,
    worktree_main: &dyn Fn(&Path) -> WorktreeProbe,
) -> GovernanceDiscovery {
    for dir in start.ancestors() {
        match probe_single_dir(dir, exists) {
            DirProbe::Governed => return GovernanceDiscovery::Governed(dir.to_path_buf()),
            DirProbe::Error(reason) => return GovernanceDiscovery::ProbeError(reason),
            DirProbe::Absent => {}
        }
        match worktree_main(dir) {
            WorktreeProbe::Error(reason) => return GovernanceDiscovery::ProbeError(reason),
            WorktreeProbe::Found(main_root) => match probe_single_dir(&main_root, exists) {
                DirProbe::Governed => return GovernanceDiscovery::Governed(main_root),
                DirProbe::Error(reason) => return GovernanceDiscovery::ProbeError(reason),
                DirProbe::Absent => {}
            },
            WorktreeProbe::Absent => {}
        }
    }
    GovernanceDiscovery::Ungoverned(start.to_path_buf())
}

/// If `root` is a git worktree (its `.git` is a file pointer), return the main
/// checkout's root derived from the `gitdir:` line. Returns `Absent` when
/// `.git` is a directory (a normal repo), absent, or malformed. Returns `Error`
/// when `.git` exists (or its parent cannot be traversed) and cannot be read.
///
/// The pointer format is `gitdir: <main>/.git/worktrees/<name>`, so the main
/// checkout root is three components up from the value (name, worktrees, .git).
/// A relative value (`git worktree add --relative-paths`, git >= 2.48, e.g.
/// `gitdir: ../main/.git/worktrees/wt`) is relative to the directory holding
/// the `.git` file — `root` — never to the process working directory.
///
/// The result is canonicalized when it exists, so a relative pointer does not
/// leak `..` components (or a symlinked prefix such as macOS `/tmp` vs
/// `/private/tmp`) into callers that `strip_prefix` file paths against the
/// root; it falls back to the joined path when canonicalization fails.
fn probe_main_checkout_root(root: &Path) -> WorktreeProbe {
    use std::io::ErrorKind;

    let git = root.join(".git");
    match std::fs::metadata(&git) {
        Ok(meta) if !meta.is_file() => return WorktreeProbe::Absent,
        Ok(_) => {}
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return WorktreeProbe::Absent;
        }
        Err(error) => {
            return WorktreeProbe::Error(format!(
                "cannot tell whether {} is a git worktree: {} ({error})",
                root.display(),
                git.display()
            ));
        }
    }

    let contents = match std::fs::read_to_string(&git) {
        Ok(c) => c,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return WorktreeProbe::Absent;
        }
        Err(error) => {
            return WorktreeProbe::Error(format!(
                "cannot read git worktree pointer {}: {error}",
                git.display()
            ));
        }
    };

    let Some(value) = contents
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:").map(str::trim))
    else {
        return WorktreeProbe::Absent;
    };
    let gitdir = root.join(value);
    let Some(main_root) = gitdir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    else {
        return WorktreeProbe::Absent;
    };
    WorktreeProbe::Found(
        main_root
            .canonicalize()
            .unwrap_or_else(|_| main_root.to_path_buf()),
    )
}

/// Resolve a user-supplied path against `project_root`, ensuring the canonical
/// result is contained within `project_root`.
///
/// Rejects:
/// - Empty paths
/// - Paths containing `..` components (defense in depth)
/// - Absolute or relative paths whose canonical form escapes the root (including
///   via symlinks, since `canonicalize` resolves them)
pub fn resolve_safe_path(user_path: &str, project_root: &Path) -> Result<PathBuf, SecurityError> {
    if user_path.is_empty() {
        return Err(SecurityError::EmptyPath);
    }

    if user_path
        .split(['/', std::path::MAIN_SEPARATOR])
        .any(|component| component == "..")
    {
        return Err(SecurityError::PathTraversal(user_path.to_string()));
    }

    let candidate = if Path::new(user_path).is_absolute() {
        PathBuf::from(user_path)
    } else {
        project_root.join(user_path)
    };

    let canonical = candidate.canonicalize().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => SecurityError::PathNotFound(user_path.to_string()),
        _ => SecurityError::Io {
            path: user_path.to_string(),
            source: e,
        },
    })?;

    let canonical_root = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf());

    if !canonical.starts_with(&canonical_root) {
        return Err(SecurityError::PathOutsideRoot(
            canonical.display().to_string(),
        ));
    }

    Ok(canonical)
}

/// `user_path` as rules name it: relative to `project_root`.
///
/// A relative path is returned as written. An absolute one loses the part
/// that names the root, under whatever name reaches it. Unlike
/// [`resolve_safe_path`] the file need not exist: the nearest existing
/// ancestor decides, so a new file cannot leave the root through a symlinked
/// directory. A dangling symlink is refused, since a write would follow it.
pub fn project_relative(user_path: &str, project_root: &Path) -> Result<String, SecurityError> {
    if user_path.is_empty() {
        return Err(SecurityError::EmptyPath);
    }
    if user_path
        .split(['/', std::path::MAIN_SEPARATOR])
        .any(|component| component == "..")
    {
        return Err(SecurityError::PathTraversal(user_path.to_string()));
    }
    let io_error = |source| SecurityError::Io {
        path: user_path.to_string(),
        source,
    };
    let outside = || SecurityError::PathOutsideRoot(user_path.to_string());
    let root = project_root.canonicalize().map_err(io_error)?;
    // `join` keeps an absolute `user_path` as it is.
    let candidate = root.join(user_path);

    let mut existing = None;
    for ancestor in candidate.ancestors() {
        match ancestor.symlink_metadata() {
            Ok(_) => {
                existing = Some(ancestor);
                break;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(e) => return Err(io_error(e)),
        }
    }
    let existing = existing.ok_or_else(outside)?;
    let canonical = match existing.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(outside()),
        Err(e) => return Err(io_error(e)),
    };
    let inside = canonical.strip_prefix(&root).map_err(|_| outside())?;
    if !Path::new(user_path).is_absolute() {
        return Ok(user_path.to_string());
    }
    // Keep the names below the root as written, as for a relative path. The
    // outermost ancestor that is the root wins.
    let named = candidate
        .ancestors()
        .filter(|ancestor| ancestor.canonicalize().is_ok_and(|path| path == root))
        .last()
        .and_then(|ancestor| candidate.strip_prefix(ancestor).ok())
        .map(Path::to_path_buf);
    let relative = named.unwrap_or_else(|| {
        // Reached through a link to something below the root.
        let rest = candidate.strip_prefix(existing).unwrap_or(Path::new(""));
        inside.join(rest)
    });
    Ok(relative.to_string_lossy().into_owned())
}

/// Require that a path ends with the given extension (without dot).
pub fn require_extension(path: &Path, expected: &str) -> Result<(), SecurityError> {
    let matches = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case(expected))
        .unwrap_or(false);
    if matches {
        Ok(())
    } else {
        Err(SecurityError::InvalidExtension {
            expected: expected.to_string(),
            path: path.display().to_string(),
        })
    }
}

/// Read a file from disk, capping the read at `max_file_bytes()` to discard
/// against resource exhaustion via large or unbounded files (e.g. `/dev/zero`,
/// FIFOs).
pub fn read_file_capped(path: &Path) -> Result<String, SecurityError> {
    let file = std::fs::File::open(path).map_err(|e| SecurityError::Io {
        path: path.display().to_string(),
        source: e,
    })?;
    let mut content = String::new();
    file.take(max_file_bytes())
        .read_to_string(&mut content)
        .map_err(|e| SecurityError::Io {
            path: path.display().to_string(),
            source: e,
        })?;
    Ok(content)
}

/// Read an evidence file only when its opened handle is a fresh regular file
/// under `root`, using the same runtime cap as other protected file reads.
#[cfg(unix)]
pub fn read_file_capped_in_root(
    path: &Path,
    root: &Path,
    not_before: u64,
) -> Result<String, SecurityError> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let root = std::fs::canonicalize(root).map_err(|source| SecurityError::Io {
        path: root.display().to_string(),
        source,
    })?;
    let candidate = std::fs::canonicalize(path).map_err(|source| SecurityError::Io {
        path: path.display().to_string(),
        source,
    })?;
    if !candidate.starts_with(&root) {
        return Err(SecurityError::PathOutsideRoot(
            candidate.display().to_string(),
        ));
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|source| SecurityError::Io {
            path: path.display().to_string(),
            source,
        })?;
    let metadata = file.metadata().map_err(|source| SecurityError::Io {
        path: path.display().to_string(),
        source,
    })?;
    if !metadata.is_file() {
        return Err(SecurityError::PathOutsideRoot(path.display().to_string()));
    }
    let opened_path = std::fs::canonicalize(path).map_err(|source| SecurityError::Io {
        path: path.display().to_string(),
        source,
    })?;
    if !opened_path.starts_with(&root) || candidate != opened_path {
        return Err(SecurityError::PathOutsideRoot(
            opened_path.display().to_string(),
        ));
    }
    let _opened_identity = (metadata.dev(), metadata.ino());
    let modified = metadata
        .modified()
        .map_err(|source| SecurityError::Io {
            path: path.display().to_string(),
            source,
        })?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|source| SecurityError::Io {
            path: path.display().to_string(),
            source: std::io::Error::other(source),
        })?
        .as_secs();
    if modified < not_before {
        return Err(SecurityError::PathNotFound(format!(
            "stale evidence file {}",
            path.display()
        )));
    }
    let mut content = String::new();
    file.take(max_file_bytes())
        .read_to_string(&mut content)
        .map_err(|source| SecurityError::Io {
            path: path.display().to_string(),
            source,
        })?;
    Ok(content)
}

/// Read stdin, capping the read at `MAX_PAYLOAD_BYTES`.
pub fn read_stdin_capped() -> Result<String, SecurityError> {
    let mut input = String::new();
    std::io::stdin()
        .take(MAX_PAYLOAD_BYTES)
        .read_to_string(&mut input)
        .map_err(|e| SecurityError::Io {
            path: "<stdin>".to_string(),
            source: e,
        })?;
    Ok(input)
}

pub fn validate_string(value: &str, field: &'static str) -> Result<(), SecurityError> {
    if value.len() > MAX_STRING_LEN {
        return Err(SecurityError::StringTooLong {
            field,
            actual: value.len(),
            max: MAX_STRING_LEN,
        });
    }
    Ok(())
}

pub fn validate_args(args: &[String], field: &'static str) -> Result<(), SecurityError> {
    if args.len() > MAX_ARGS_PER_ITEM {
        return Err(SecurityError::LimitExceeded {
            kind: field,
            count: args.len(),
            max: MAX_ARGS_PER_ITEM,
        });
    }
    for arg in args {
        validate_string(arg, field)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn denied(path: &Path) -> std::io::Error {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("denied: {}", path.display()),
        )
    }

    fn no_worktree(_: &Path) -> WorktreeProbe {
        WorktreeProbe::Absent
    }

    #[test]
    fn discover_reports_a_permission_error_that_hides_governance() {
        // #184: a `.phronesis/` the hook cannot read looked exactly like an
        // ungoverned directory, so pre-check allowed everything.
        let start = Path::new("/srv/project");
        let result = discover_project_root_with(
            start,
            &|path, _| {
                if path.starts_with("/srv/project") {
                    Err(denied(path))
                } else {
                    Ok(false)
                }
            },
            &no_worktree,
        );
        assert!(
            matches!(result, GovernanceDiscovery::ProbeError(ref e) if e.contains("/srv/project")),
            "{result:?}"
        );
    }

    #[test]
    fn discover_returns_ungoverned_when_nothing_is_there() {
        let start = Path::new("/srv/project/src");
        let result = discover_project_root_with(start, &|_, _| Ok(false), &no_worktree);
        assert_eq!(result, GovernanceDiscovery::Ungoverned(start.to_path_buf()));
    }

    #[test]
    fn discover_stops_at_a_governed_root_before_an_unreadable_ancestor() {
        // A readable governed project under an unreadable ancestor is fine:
        // discovery finds it before the ancestor is ever probed.
        let start = Path::new("/srv/project");
        let result = discover_project_root_with(
            start,
            &|path, _| {
                if path == Path::new("/srv/project/.phronesis/rules.json") {
                    Ok(true)
                } else if path.starts_with("/srv/project") {
                    Ok(false)
                } else {
                    Err(denied(path))
                }
            },
            &no_worktree,
        );
        assert_eq!(result, GovernanceDiscovery::Governed(start.to_path_buf()));
    }

    #[test]
    fn discover_stops_at_unreadable_nearer_project_instead_of_parent() {
        let start = Path::new("/srv/parent/child");
        let result = discover_project_root_with(
            start,
            &|path, _| {
                if path.starts_with("/srv/parent/child") {
                    Err(denied(path))
                } else if path == Path::new("/srv/parent/.phronesis/rules.json") {
                    Ok(true)
                } else {
                    Ok(false)
                }
            },
            &no_worktree,
        );
        assert!(
            matches!(result, GovernanceDiscovery::ProbeError(ref e) if e.contains("/srv/parent/child")),
            "nearer unreadable project must not fall through to governed parent: {result:?}"
        );
    }

    #[test]
    fn discover_reports_unreadable_worktree_main_checkout() {
        let wt = Path::new("/srv/wt");
        let main = PathBuf::from("/srv/main");
        let result = discover_project_root_with(
            wt,
            &|path, _| {
                if path.starts_with("/srv/main") {
                    Err(denied(path))
                } else {
                    Ok(false)
                }
            },
            &|dir| {
                if dir == wt {
                    WorktreeProbe::Found(main.clone())
                } else {
                    WorktreeProbe::Absent
                }
            },
        );
        assert!(
            matches!(result, GovernanceDiscovery::ProbeError(ref e) if e.contains("/srv/main")),
            "unreadable main checkout of a sibling worktree must fail closed: {result:?}"
        );
    }

    #[test]
    fn discover_reports_unreadable_worktree_git_pointer() {
        let wt = Path::new("/srv/wt");
        let result = discover_project_root_with(wt, &|_, _| Ok(false), &|dir| {
            if dir == wt {
                WorktreeProbe::Error(
                    "cannot read git worktree pointer /srv/wt/.git: denied".to_string(),
                )
            } else {
                WorktreeProbe::Absent
            }
        });
        assert!(
            matches!(result, GovernanceDiscovery::ProbeError(ref e) if e.contains("/srv/wt/.git")),
            "unreadable .git pointer must fail closed: {result:?}"
        );
    }

    #[test]
    fn discover_ignores_missing_and_not_a_directory() {
        let start = Path::new("/a/b");
        let result = discover_project_root_with(
            start,
            &|path, _| {
                Err(std::io::Error::new(
                    if path.ends_with("rules.json") {
                        std::io::ErrorKind::NotFound
                    } else {
                        std::io::ErrorKind::NotADirectory
                    },
                    "absent",
                ))
            },
            &no_worktree,
        );
        assert_eq!(result, GovernanceDiscovery::Ungoverned(start.to_path_buf()));
    }

    #[test]
    fn discover_of_a_real_tree_finds_ungoverned() {
        let root = tempdir().unwrap();
        let nested = root.path().join("a/b");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(
            discover_project_root_from(&nested),
            GovernanceDiscovery::Ungoverned(nested)
        );
    }

    #[cfg(unix)]
    #[test]
    fn discover_reports_unreadable_packs_dir() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempdir().unwrap();
        let packs = root.path().join(crate::language_packs::registry::PACKS_DIR);
        std::fs::create_dir_all(&packs).unwrap();
        std::fs::set_permissions(&packs, std::fs::Permissions::from_mode(0o000)).unwrap();

        // When running as root (e.g. some CI containers), chmod 000 does not
        // deny read_dir; only assert the real-fs permission error when the OS
        // actually enforces it.
        let enforced = std::fs::read_dir(&packs)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
        let result = discover_project_root_from(root.path());

        // Restore permissions before tempdir drops.
        let _ = std::fs::set_permissions(&packs, std::fs::Permissions::from_mode(0o755));

        if enforced {
            assert!(
                matches!(result, GovernanceDiscovery::ProbeError(ref e) if e.contains("packs")),
                "expected unreadable packs dir error, got {result:?}"
            );
        } else {
            eprintln!("skipping real-fs packs permission assertion (running as root)");
        }
    }

    #[test]
    fn discover_single_dir_reports_governed_absent_or_error() {
        let root = Path::new("/srv/restricted/project");
        assert_eq!(
            discover_single_dir_with(root, &|_, _| Ok(false)),
            GovernanceDiscovery::Ungoverned(root.to_path_buf())
        );
        assert_eq!(
            discover_single_dir_with(root, &|path, _| Ok(
                path == Path::new("/srv/restricted/project/.phronesis/rules.json")
            )),
            GovernanceDiscovery::Governed(root.to_path_buf())
        );
        let err = discover_single_dir_with(root, &|path, _| Err(denied(path)));
        assert!(
            matches!(err, GovernanceDiscovery::ProbeError(ref e) if e.contains("/srv/restricted/project")),
            "{err:?}"
        );
    }

    #[test]
    fn resolve_rejects_empty_path() {
        let root = tempdir().unwrap();
        assert!(matches!(
            resolve_safe_path("", root.path()),
            Err(SecurityError::EmptyPath)
        ));
    }

    #[test]
    fn resolve_rejects_dot_dot_traversal() {
        let root = tempdir().unwrap();
        assert!(matches!(
            resolve_safe_path("../etc/passwd", root.path()),
            Err(SecurityError::PathTraversal(_))
        ));
        assert!(matches!(
            resolve_safe_path("subdir/../../etc/passwd", root.path()),
            Err(SecurityError::PathTraversal(_))
        ));
    }

    #[test]
    fn resolve_rejects_absolute_outside_root() {
        let root = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let outside_file = outside.path().join("secret.md");
        std::fs::write(&outside_file, "x").unwrap();

        let result = resolve_safe_path(outside_file.to_str().unwrap(), root.path());
        assert!(
            matches!(result, Err(SecurityError::PathOutsideRoot(_))),
            "got: {:?}",
            result
        );
    }

    #[test]
    fn resolve_accepts_relative_inside_root() {
        let root = tempdir().unwrap();
        let inside = root.path().join("notes.md");
        std::fs::write(&inside, "x").unwrap();

        let result = resolve_safe_path("notes.md", root.path()).expect("should resolve");
        assert!(result.ends_with("notes.md"));
    }

    #[test]
    fn resolve_accepts_nested_inside_root() {
        let root = tempdir().unwrap();
        let sub = root.path().join("docs");
        std::fs::create_dir_all(&sub).unwrap();
        let inside = sub.join("guide.md");
        std::fs::write(&inside, "x").unwrap();

        let result = resolve_safe_path("docs/guide.md", root.path()).expect("should resolve");
        assert!(result.ends_with("guide.md"));
    }

    #[test]
    fn resolve_rejects_nonexistent_path() {
        let root = tempdir().unwrap();
        assert!(matches!(
            resolve_safe_path("does-not-exist.md", root.path()),
            Err(SecurityError::PathNotFound(_))
        ));
    }

    #[test]
    fn resolve_via_symlink_outside_root_is_rejected() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let root = tempdir().unwrap();
            let outside = tempdir().unwrap();
            let target = outside.path().join("secret.md");
            std::fs::write(&target, "x").unwrap();

            let link = root.path().join("link.md");
            symlink(&target, &link).unwrap();

            let result = resolve_safe_path("link.md", root.path());
            assert!(
                matches!(result, Err(SecurityError::PathOutsideRoot(_))),
                "symlink-out should be rejected, got {:?}",
                result
            );
        }
    }

    #[test]
    fn require_extension_accepts_matching() {
        let p = Path::new("/tmp/foo.md");
        assert!(require_extension(p, "md").is_ok());
    }

    #[test]
    fn require_extension_rejects_wrong() {
        let p = Path::new("/tmp/foo.rs");
        assert!(matches!(
            require_extension(p, "md"),
            Err(SecurityError::InvalidExtension { .. })
        ));
    }

    #[test]
    fn read_file_capped_truncates_oversize_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("big.txt");
        let cap = max_file_bytes();
        let oversize = "a".repeat((cap + 10) as usize);
        std::fs::write(&path, oversize).unwrap();

        let content = read_file_capped(&path).unwrap();
        assert_eq!(content.len(), cap as usize);
    }

    #[test]
    fn max_file_bytes_env_override_behavior() {
        const EXPECTED_CAP: &str = "PHRONESIS_TEST_EXPECTED_MAX_FILE_BYTES";
        if let Ok(expected) = std::env::var(EXPECTED_CAP) {
            assert_eq!(max_file_bytes(), expected.parse::<u64>().unwrap());
            return;
        }

        // Other tests read this process-global setting, including twice in
        // read_file_capped_truncates_oversize_file. Configure each child before
        // it starts instead of mutating the parallel test runner's environment.
        let executable = std::env::current_exe().unwrap();
        for (value, expected) in [
            (None, MAX_FILE_BYTES_DEFAULT),
            (Some("2048"), 2048),
            (Some("999999999999"), MAX_FILE_BYTES_CEILING),
            (Some("not-a-number"), MAX_FILE_BYTES_DEFAULT),
            (Some("0"), 0),
            (Some("-1"), MAX_FILE_BYTES_DEFAULT),
            (Some("18446744073709551616"), MAX_FILE_BYTES_DEFAULT),
        ] {
            let mut command = std::process::Command::new(&executable);
            command
                .args([
                    "--exact",
                    "security::tests::max_file_bytes_env_override_behavior",
                    "--nocapture",
                ])
                .env(EXPECTED_CAP, expected.to_string())
                .env_remove("PHRONESIS_MAX_FILE_BYTES");
            if let Some(value) = value {
                command.env("PHRONESIS_MAX_FILE_BYTES", value);
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed;"),
                "override {value:?} failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
        }
    }

    #[test]
    fn validate_string_rejects_oversize() {
        let big = "a".repeat(MAX_STRING_LEN + 1);
        assert!(matches!(
            validate_string(&big, "test"),
            Err(SecurityError::StringTooLong { .. })
        ));
    }

    #[test]
    fn validate_string_accepts_normal_size() {
        assert!(validate_string("normal value", "test").is_ok());
    }

    #[test]
    fn validate_args_rejects_too_many() {
        let args: Vec<String> = (0..MAX_ARGS_PER_ITEM + 1).map(|i| i.to_string()).collect();
        assert!(matches!(
            validate_args(&args, "test"),
            Err(SecurityError::LimitExceeded { .. })
        ));
    }
}
