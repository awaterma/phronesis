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
//! | `change_untested` | at a HEAD-moving call with changes: no passing test run was recorded on exactly this tree |
//! | `last_test_partial` | the last passing run did not match the declared `test_suite` |
//!
//! Predicate providers also run once per changed file at that moment, with
//! `event.tool_name == "ChangeSet"`, so the facts they derive from content
//! cover shell writes too.
//!
//! Post-check records each recognised test run (pass or fail) with a digest
//! of the tree it ran on. With `"pin_governance": true`, the governance
//! files' digests are recorded at the first hook call and any later change
//! made outside Phronesis blocks every call until a human resolves it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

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
}

#[derive(Debug, Serialize, Deserialize)]
struct TestRun {
    tree: String,
    command: String,
    passed: bool,
    suite: bool,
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

fn save_state(root: &Path, state: &State) {
    let path = state_path(root);
    let tmp = path.with_extension("json.tmp");
    if let Ok(text) = serde_json::to_string_pretty(state)
        && std::fs::write(&tmp, text).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn sha_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Paths `git status` reports, against HEAD, untracked files included:
/// `(kind, rel)` with kind `added`, `modified` or `deleted`. `None` when the
/// project is not a Git work tree or Git fails.
fn git_changes(root: &Path) -> Option<Vec<(&'static str, String)>> {
    let out = Command::new("git")
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ])
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut changes = Vec::new();
    for entry in out.stdout.split(|b| *b == 0) {
        if entry.len() < 4 {
            continue;
        }
        let code = &entry[..2];
        let rel = String::from_utf8_lossy(&entry[3..]).into_owned();
        if rel.starts_with(".phronesis/") {
            continue; // runtime state; governance files are pinned separately
        }
        let kind = if code == b"??" || code.contains(&b'A') {
            "added"
        } else if code.contains(&b'D') {
            "deleted"
        } else {
            "modified"
        };
        changes.push((kind, rel));
    }
    changes.sort_by(|a, b| a.1.cmp(&b.1));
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

/// A digest of the working tree's difference from HEAD: changed paths and
/// their content. Equal digests mean the same uncommitted change.
fn tree_digest(root: &Path, changes: &[(&'static str, String)]) -> String {
    let mut hasher = Sha256::new();
    for (kind, rel) in changes {
        hasher.update(rel.as_bytes());
        hasher.update([0]);
        hasher.update(kind.as_bytes());
        hasher.update([0]);
        if let Ok(bytes) = std::fs::read(root.join(rel)) {
            hasher.update(Sha256::digest(&bytes));
        }
    }
    format!("{:x}", hasher.finalize())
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
pub fn pinned_changes(root: &Path, scope: Option<&Scope>) -> Vec<String> {
    let mut state = load_state(root);
    let Some(pinned) = &state.governance else {
        if scope.is_some_and(|s| s.pin_governance) {
            state.governance = Some(governance_files(root));
            save_state(root, &state);
        }
        return Vec::new();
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
    changed
}

/// `phr-mcp seal reset`: pin the governance files as they are now when the
/// scope asks for a pin, and drop the pins when it does not. Returns a line
/// saying which.
pub fn accept_governance(root: &Path, scope: Option<&Scope>) -> String {
    let mut state = load_state(root);
    let had = state.governance.is_some();
    if scope.is_some_and(|s| s.pin_governance) {
        state.governance = Some(governance_files(root));
        save_state(root, &state);
        "governance files pinned as they are now".to_string()
    } else if had {
        state.governance = None;
        save_state(root, &state);
        "governance pin switched off: scope.json no longer asks for it".to_string()
    } else {
        "governance files are not pinned here".to_string()
    }
}

/// Re-pin the governance files: called after Phronesis itself rewrites one
/// (MCP autosave), so its own edits are not mistaken for tampering.
pub fn repin(root: &Path) {
    let mut state = load_state(root);
    if state.governance.is_some() {
        state.governance = Some(governance_files(root));
        save_state(root, &state);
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
    let pinned = pinned_changes(root, scope.as_ref());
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
    if judge_change_set && let Some(changes) = git_changes(root) {
        for (kind, rel) in &changes {
            facts.push(fact("changed_path", vec![rel.clone(), kind.to_string()]));
            let mut dir = Path::new(rel.as_str()).parent();
            while let Some(d) = dir.filter(|d| !d.as_os_str().is_empty()) {
                let under = d.to_string_lossy().replace('\\', "/");
                facts.push(fact("change_under", vec![under, kind.to_string()]));
                dir = d.parent();
            }
            if scope.outside(rel) {
                facts.push(fact("change_outside_scope", vec![rel.clone()]));
            }
            if scope.protected(rel) {
                facts.push(fact("change_protected", vec![rel.clone()]));
            }
        }
        if !changes.is_empty() {
            let state = load_state(root);
            let tree = tree_digest(root, &changes);
            let tested = state
                .last_test
                .as_ref()
                .is_some_and(|run| run.passed && run.tree == tree);
            if !tested {
                facts.push(fact("change_untested", Vec::new()));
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
        judge_contents(network, root, &changes, call.phase).await?;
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
    changes: &[(&'static str, String)],
    phase: &str,
) -> Result<(), String> {
    for (rel, contents) in read_changed(root, changes) {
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
        let path = root.join(&rel);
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
type Judged = (String, Option<(String, String)>);

/// Read every changed file and its `HEAD` version. Kept out of the async path
/// so all disk and `git` I/O happens in one synchronous place. Deleted files
/// and non-files (a directory, a dangling symlink) are skipped; a file over
/// the size cap or one that cannot be read is returned as `None` so the
/// caller asserts `change_unreadable` for it.
fn read_changed(root: &Path, changes: &[(&'static str, String)]) -> Vec<Judged> {
    let mut out = Vec::new();
    for (kind, rel) in changes {
        if *kind == "deleted" {
            continue;
        }
        let path = root.join(rel);
        let new_content = match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_JUDGED_BYTES => {
                std::fs::read_to_string(&path).ok()
            }
            Ok(meta) if meta.is_file() => None,
            _ => continue,
        };
        let Some(new_content) = new_content else {
            out.push((rel.clone(), None));
            continue;
        };
        let old_content = if *kind == "added" {
            String::new()
        } else {
            Command::new("git")
                .args(["show", &format!("HEAD:{rel}")])
                .current_dir(root)
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
                .unwrap_or_default()
        };
        out.push((rel.clone(), Some((old_content, new_content))));
    }
    out
}

async fn unreadable(network: &ReteNetwork, rel: &str) -> Result<(), String> {
    network
        .assert_fact(fact("change_unreadable", vec![rel.to_string()]))
        .await
        .map_err(|e| e.to_string())
}

/// Post-check: remember a recognised test run and the tree it ran on.
pub fn record_test_run(root: &Path, command: &str, outcome_tags: &[String]) {
    let Ok(Some(scope)) = load_scope(root) else {
        return;
    };
    let passed = outcome_tags.iter().any(|t| t == "outcome:test_pass");
    let failed = outcome_tags.iter().any(|t| t == "outcome:test_fail");
    if !passed && !failed {
        return;
    }
    let Some(changes) = git_changes(root) else {
        return;
    };
    let mut state = load_state(root);
    state.last_test = Some(TestRun {
        tree: tree_digest(root, &changes),
        command: command.to_string(),
        passed: passed && !failed,
        suite: scope.is_suite(command),
    });
    save_state(root, &state);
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
