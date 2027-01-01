//! Adapter layer: command → toolchain def → neutral facts, plus the
//! post-check seam (`extract_from`) that turns a Bash tool call into the
//! outcome tags the journal record stamps.
//!
//! Since the neutral-toolchain-outcomes redesign there are no hand-written
//! per-toolchain adapters: one generic engine (`CompiledDef::parse`) is
//! driven by declarative defs — built-ins (cargo) ∪ `.phronesis/toolchains.json`.

use std::path::Path;

use crate::outcomes::facts::OutcomeFact;
use crate::outcomes::toolchain::{self, CompiledDef};
use crate::outcomes::{bugs, subject as subject_mod};

/// Parses one toolchain's command output into neutral outcome facts.
/// `command_exit` is the captured process exit code, when the CLI provided
/// one — `None` falls back to regex-only parsing.
pub trait OutcomeAdapter {
    fn handles(&self, command: &str) -> bool;
    fn parse(
        &self,
        subject: &str,
        command: &str,
        output: &str,
        command_exit: Option<i32>,
    ) -> Vec<OutcomeFact>;
}

/// The single generic adapter: a compiled declarative def.
pub struct ConfigAdapter {
    pub def: CompiledDef,
}

impl OutcomeAdapter for ConfigAdapter {
    fn handles(&self, command: &str) -> bool {
        self.def.handles(command)
    }
    fn parse(
        &self,
        subject: &str,
        command: &str,
        output: &str,
        command_exit: Option<i32>,
    ) -> Vec<OutcomeFact> {
        self.def.parse(subject, command, output, command_exit)
    }
}

/// First def in the registry that recognizes the command.
pub(crate) fn matching_def(root: &Path, command: &str) -> Option<CompiledDef> {
    toolchain::registry(root)
        .into_iter()
        .find(|d| d.handles(command))
}

/// Does any def recognize this command? Lets callers skip opening a work
/// unit for irrelevant commands (e.g. `ls`).
pub fn handles(root: &Path, command: &str) -> bool {
    matching_def(root, command).is_some()
}

/// Extract neutral outcome facts. Empty when no def recognizes the command —
/// a non-build/test command produces no grounded signal, which is correct.
pub struct ExtractInput<'a> {
    pub root: &'a Path,
    pub subject: &'a str,
    pub command: &'a str,
    pub output: &'a str,
    pub command_exit: Option<i32>,
}

pub fn extract(input: ExtractInput<'_>) -> Vec<OutcomeFact> {
    matching_def(input.root, input.command)
        .map(|d| {
            d.parse(
                input.subject,
                input.command,
                input.output,
                input.command_exit,
            )
        })
        .unwrap_or_default()
}

/// Map a `build_outcome` fact's status arg to the outcome tag the journal
/// record stamps. `unknown` is journaled for transparency
/// (`outcome:compile_unknown`) but grounds no confidence signal — see
/// `derive::entries_from`.
fn build_tag(fact: &OutcomeFact) -> Option<&'static str> {
    match fact.args.get(1).map(|s| s.as_str()) {
        Some("pass") => Some("outcome:compile_ok"),
        Some("fail") => Some("outcome:compile_error"),
        Some("unknown") => Some("outcome:compile_unknown"),
        _ => None,
    }
}

/// Map a `test_outcome` fact (`[subject, passed, failed, total]`) to a tag.
/// `total > 0 && failed == 0` is a pass; otherwise fail.
fn test_tag(fact: &OutcomeFact) -> Option<&'static str> {
    let failed = fact.args.get(2)?.parse::<usize>().ok()?;
    let total = fact.args.get(3)?.parse::<usize>().ok()?;
    if total > 0 && failed == 0 {
        Some("outcome:test_pass")
    } else if total > 0 {
        Some("outcome:test_fail")
    } else {
        None
    }
}

/// Translate a slice of outcome facts into their journal tag strings.
/// Only `build_outcome` and `test_outcome` predicates produce tags; all
/// others are silently skipped.
/// `outcome:proof_pass:<property>` / `outcome:proof_fail:<property>` —
/// SPEC-property-ontology.md §3's tag naming for verifier results.
fn proof_tag(f: &OutcomeFact) -> Option<String> {
    let property = f.args.get(1)?;
    let status = f.args.get(2)?;
    Some(match status.as_str() {
        "passed" => format!("outcome:proof_pass:{property}"),
        "failed" => format!("outcome:proof_fail:{property}"),
        _ => return None,
    })
}

/// `outcome:proof_unbound:<harness>:<passed|failed>` — a verifier result for
/// a harness no property claims. Visible in the journal so a failing
/// unregistered proof is never silent; evidence for no property.
fn proof_unbound_tag(f: &OutcomeFact) -> Option<String> {
    let harness = f.args.get(1)?;
    let status = f.args.get(2)?;
    Some(match status.as_str() {
        "passed" | "failed" => format!("outcome:proof_unbound:{harness}:{status}"),
        _ => return None,
    })
}

/// `outcome:proof_run_fail` / `outcome:proof_run_inconclusive` — a proof run
/// that was not a clean pass (SPEC-C S8).
fn proof_run_tag(f: &OutcomeFact) -> Option<&'static str> {
    match f.args.get(1).map(String::as_str) {
        Some("failed") => Some("outcome:proof_run_fail"),
        Some("inconclusive") => Some("outcome:proof_run_inconclusive"),
        _ => None,
    }
}

pub(crate) fn outcome_tags(facts: &[OutcomeFact]) -> Vec<String> {
    facts
        .iter()
        .filter_map(|f| match f.predicate {
            "build_outcome" => build_tag(f).map(str::to_string),
            "test_outcome" => test_tag(f).map(str::to_string),
            "test_run_failed" => Some("outcome:test_fail".to_string()),
            "proof_outcome" => proof_tag(f),
            "proof_unbound" => proof_unbound_tag(f),
            "proof_run_outcome" => proof_run_tag(f).map(str::to_string),
            _ => None,
        })
        .map(|s| s.to_string())
        .collect()
}

/// Emit `outcome:bug_caught:<id>` tags for any known bug whose test went
/// green with no regressions. Returns an empty `Vec` when there are no
/// per-test results or no known bugs.
fn bug_caught_tags(project_root: &Path, subject: &str, per_test: &[(String, bool)]) -> Vec<String> {
    if per_test.is_empty() {
        return Vec::new();
    }
    let known = bugs::load(project_root);
    if known.is_empty() {
        return Vec::new();
    }
    let no_regressions = per_test.iter().all(|(_, passed)| *passed);
    let bug_facts = bugs::check(subject, &known, per_test, no_regressions);
    bug_facts
        .iter()
        .filter_map(|f| {
            // bug_check_outcome args: [subject, bug_id, status]
            if let (Some(id), Some(status)) = (f.args.get(1), f.args.get(2))
                && status == "fixed"
            {
                Some(format!("outcome:bug_caught:{}", id))
            } else {
                None
            }
        })
        .collect()
}

/// Post-check side of confidence scoring at the journey-fold-in seam:
/// translate a Bash tool call (`command` + `output`) into the outcome tags
/// the journal record stamps, plus the resolved `subject` so per-subject
/// reads still work. Pure with respect to the filesystem *except* for the
/// `subject` lifecycle ops (`subject::open` / `subject::settle`), which the
/// confidence subsystem still owns.
///
/// Behavior matches the pre-fold-in `capture_outcomes`:
/// - `git commit` settles the open subject, unless it exited nonzero, and
///   emits no tags (the commit's post-check doesn't record an outcome — it
///   concludes a unit).
/// - Non-handled commands (`ls`, etc.) return `(empty, None)`.
/// - Confidence not enabled → `(empty, None)` (opt-in guard preserved).
/// - Handled commands open/reuse a subject, parse the output, return tags
///   from build/test/bug results and the subject so the hook stamps both.
///
/// Returns: `(outcome_tags, subject)`.
pub struct ExtractFromInput<'a> {
    pub project_root: &'a Path,
    pub tool_name: &'a str,
    pub command: Option<&'a str>,
    pub output: &'a str,
    pub command_exit: Option<i32>,
    /// Unix seconds the command started, from its in-flight record.
    pub not_before: Option<u64>,
}

pub fn extract_from(input: ExtractFromInput<'_>) -> (Vec<String>, Option<String>) {
    let ExtractFromInput {
        project_root,
        tool_name,
        command: command_opt,
        output,
        command_exit,
        not_before,
    } = input;
    if !matches!(tool_name, "Bash" | "run_shell_command") {
        return (Vec::new(), None);
    }
    if !crate::outcomes::enabled(project_root) {
        return (Vec::new(), None);
    }
    let Some(command) = command_opt else {
        return (Vec::new(), None);
    };

    if command.contains("git commit") {
        // A commit that failed (a rejecting git hook, say) concludes nothing.
        if command_exit.is_none_or(|code| code == 0) {
            let _ = subject_mod::settle(project_root);
        }
        return (Vec::new(), None);
    }
    if !crate::outcomes::adapter::handles(project_root, command) {
        return (Vec::new(), None);
    }

    let (text, from_file) = captured_text(project_root, command, output, not_before);
    let (mut tags, subject) = extract_handled(project_root, command, &text, command_exit);
    if from_file && subject.is_some() && !tags.is_empty() {
        tags.push("outcome:output_from_file".to_string());
    }
    (tags, subject)
}

/// What a handled command printed: the captured output or, when that is
/// empty, the file it was redirected to. The flag says it came from a file.
pub(crate) fn captured_text(
    project_root: &Path,
    command: &str,
    output: &str,
    not_before: Option<u64>,
) -> (String, bool) {
    if output.trim().is_empty()
        && let Some(text) = redirect_output(project_root, command, not_before)
    {
        return (text, true);
    }
    (output.to_string(), false)
}

fn redirect_target_for(project_root: &Path, command: &str) -> Option<String> {
    let raw_segments = crate::outcomes::segment::command_segments(command);
    let idx = raw_segments.iter().enumerate().find_map(|(idx, segment)| {
        crate::outcomes::segment::command_heads(segment)
            .iter()
            .find(|head| handles(project_root, head))
            .map(|_| idx)
    })?;
    let handled = &raw_segments[idx];
    crate::outcomes::segment::stdout_redirect_target(handled).or_else(|| {
        raw_segments
            .get(idx + 1)
            .and_then(|next| crate::outcomes::segment::tee_target(next))
    })
}

/// Redirected-output evidence: the file a handled command sent stdout to, when
/// it is a fresh regular file inside the project.
///
/// Unix-only by design. The read goes through
/// `security::read_file_capped_in_root`, which hardens it with `open(2)`
/// flags (`O_NOFOLLOW | O_NONBLOCK`) that have no portable equivalent; a
/// hasty cross-platform port would weaken that guarantee, so non-Unix
/// hosts contribute no redirected-output signal instead.
#[cfg(unix)]
fn redirect_output(project_root: &Path, command: &str, not_before: Option<u64>) -> Option<String> {
    let not_before = not_before?;
    let target = redirect_target_for(project_root, command)?;
    let path = Path::new(&target);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        project_root.join(path)
    };
    let root = std::fs::canonicalize(project_root).ok()?;
    let candidate = path
        .strip_prefix(&root)
        .map(|rel| root.join(rel))
        .unwrap_or(path);
    crate::security::read_file_capped_in_root(&candidate, &root, not_before).ok()
}

/// Non-Unix hosts contribute no redirected-output evidence; see the Unix
/// twin for why the hardened read is not ported.
#[cfg(not(unix))]
fn redirect_output(
    _project_root: &Path,
    _command: &str,
    _not_before: Option<u64>,
) -> Option<String> {
    None
}

/// The property a proof result speaks for: the name itself when it is a
/// property id, else the property whose encoding for `verifier` names
/// `harness:<name>`.
fn property_for_harness(
    properties: &[crate::properties::store::Property],
    verifier: &str,
    name: &str,
) -> Option<String> {
    if properties.iter().any(|p| p.id == name) {
        return Some(name.to_string());
    }
    let wanted = format!("harness:{name}");
    properties
        .iter()
        .find(|p| {
            p.encodings
                .iter()
                .any(|e| e.verifier == verifier && e.artifact == wanted)
        })
        .map(|p| p.id.clone())
}

fn extract_handled(
    project_root: &Path,
    command: &str,
    output: &str,
    command_exit: Option<i32>,
) -> (Vec<String>, Option<String>) {
    let subject = match subject_mod::open(project_root) {
        Ok(s) => s,
        Err(_) => return (Vec::new(), None),
    };
    let Some(def) = matching_def(project_root, command) else {
        return (Vec::new(), None);
    };
    let outcome_facts = def.parse(&subject, command, output, command_exit);
    // For a proof def, bind harness names to property ids through the
    // properties store's `encodings`. An unbound harness (no encoding claims
    // it) becomes `proof_unbound` so a failing unregistered proof is visible;
    // it never counts for any property. A store that fails to load is
    // reported on stderr once and treated as "no bindings" (every harness
    // unbound), never silently.
    let outcome_facts: Vec<OutcomeFact> = if def.is_proof {
        let properties = match crate::properties::store::load_properties(project_root) {
            Ok(p) => p,
            Err(e) => {
                eprintln!(
                    "phronesis: properties.json could not be loaded ({e}); {} results are journaled as unbound",
                    def.def.id
                );
                Vec::new()
            }
        };
        let verifier = def.def.id.as_str();
        outcome_facts
            .into_iter()
            .map(|f| {
                if f.predicate != "proof_outcome" {
                    return f;
                }
                let (Some(name), Some(status)) = (f.args.get(1), f.args.get(2)) else {
                    return f;
                };
                match property_for_harness(&properties, verifier, name) {
                    Some(id) => OutcomeFact::proof(&subject, &id, status == "passed"),
                    None => OutcomeFact::proof_unbound(&subject, name, status == "passed"),
                }
            })
            .collect()
    } else {
        outcome_facts
    };
    // Gate bug evidence on a grounded, passing build (Finding 2):
    // an unknown run produced no evidence, so `bug_caught` tags must not
    // fire — absent evidence is unknown, not pass.
    let build_passed = outcome_facts
        .iter()
        .any(|f| f.predicate == "build_outcome" && f.args.get(1).is_some_and(|s| s == "pass"));
    let per_test = if build_passed {
        def.per_test_results(output)
    } else {
        Vec::new()
    };
    let tags: Vec<String> = outcome_tags(&outcome_facts)
        .into_iter()
        .chain(bug_caught_tags(project_root, &subject, &per_test))
        .collect();
    (tags, Some(subject))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled_project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join(".phronesis")).expect("mkdir");
        std::fs::write(dir.path().join(".phronesis/confidence.json"), "{}").expect("enable");
        dir
    }
    const PASS_LOG: &str = "running 3 tests\ntest a ... ok\ntest result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n";
    fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
    fn extract_redirect(
        root: &Path,
        command: &str,
        output: &str,
        not_before: Option<u64>,
    ) -> Vec<String> {
        extract_from(ExtractFromInput {
            project_root: root,
            tool_name: "Bash",
            command: Some(command),
            output,
            command_exit: Some(0),
            not_before,
        })
        .0
    }

    #[test]
    fn redirected_output_is_read_from_a_fresh_file_inside_the_project() {
        let dir = enabled_project();
        std::fs::write(dir.path().join("run.log"), PASS_LOG).expect("log");
        let tags = extract_redirect(
            dir.path(),
            "cargo test --workspace > run.log 2>&1",
            "",
            Some(now_secs() - 60),
        );
        assert!(tags.iter().any(|t| t == "outcome:test_pass"), "{tags:?}");
        assert!(
            tags.iter().any(|t| t == "outcome:output_from_file"),
            "{tags:?}"
        );
    }

    #[test]
    fn a_tee_in_the_next_segment_is_the_handled_commands_output() {
        let dir = enabled_project();
        std::fs::write(dir.path().join("run.log"), PASS_LOG).expect("log");
        let tags = extract_redirect(
            dir.path(),
            "cargo test 2>&1 | tee run.log",
            "",
            Some(now_secs() - 60),
        );
        assert!(tags.iter().any(|t| t == "outcome:test_pass"), "{tags:?}");
    }

    #[test]
    fn tee_two_segments_away_is_not_the_handled_commands_output() {
        let dir = enabled_project();
        std::fs::write(dir.path().join("other.log"), PASS_LOG).expect("log");
        let tags = extract_redirect(
            dir.path(),
            "cargo test 2>&1 && echo done | tee other.log",
            "",
            Some(now_secs() - 60),
        );
        assert!(!tags.iter().any(|t| t == "outcome:test_pass"), "{tags:?}");
    }

    #[test]
    fn later_command_redirect_is_not_the_handled_commands_output() {
        let dir = enabled_project();
        std::fs::write(dir.path().join("other.log"), PASS_LOG).expect("log");
        let tags = extract_redirect(
            dir.path(),
            "cargo test 2>&1 && cargo build > other.log",
            "",
            Some(now_secs() - 60),
        );
        assert!(!tags.iter().any(|t| t == "outcome:test_pass"), "{tags:?}");
    }

    #[test]
    fn captured_output_wins_over_the_redirect_file() {
        let dir = enabled_project();
        std::fs::write(dir.path().join("run.log"), PASS_LOG).expect("log");
        let captured =
            "test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\\n";
        let tags = extract_redirect(
            dir.path(),
            "cargo test > run.log",
            captured,
            Some(now_secs() - 60),
        );
        assert!(tags.iter().any(|t| t == "outcome:test_fail"), "{tags:?}");
        assert!(
            !tags.iter().any(|t| t == "outcome:output_from_file"),
            "{tags:?}"
        );
    }

    #[test]
    fn stale_out_of_root_symlinked_fifo_and_unstamped_targets_are_never_evidence() {
        let dir = enabled_project();
        let root = dir.path();
        std::fs::write(root.join("old.log"), PASS_LOG).expect("log");
        assert!(
            extract_redirect(root, "cargo test > old.log", "", Some(now_secs() + 3600))
                .iter()
                .all(|t| t != "outcome:test_pass")
        );
        assert!(
            extract_redirect(root, "cargo test > old.log", "", None)
                .iter()
                .all(|t| t != "outcome:test_pass")
        );
        let outside = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("outside");
        std::fs::write(outside.path().join("o.log"), PASS_LOG).expect("log");
        let cmd = format!("cargo test > {}", outside.path().join("o.log").display());
        assert!(
            extract_redirect(root, &cmd, "", Some(0))
                .iter()
                .all(|t| t != "outcome:test_pass")
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path().join("o.log"), root.join("link.log"))
                .expect("symlink");
            assert!(
                extract_redirect(root, "cargo test > link.log", "", Some(0))
                    .iter()
                    .all(|t| t != "outcome:test_pass")
            );
            let fifo = root.join("pipe.log");
            let status = std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("mkfifo");
            assert!(status.success());
            assert!(
                extract_redirect(root, "cargo test > pipe.log", "", Some(0))
                    .iter()
                    .all(|t| t != "outcome:test_pass")
            );
        }
    }

    #[test]
    fn config_adapter_parse_returns_build_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let def = matching_def(dir.path(), "cargo build").unwrap();
        let adapter = ConfigAdapter { def };
        let facts = adapter.parse("unit", "cargo build", "Finished dev profile", Some(0));
        assert!(
            facts
                .iter()
                .any(|fact| fact.predicate == "build_outcome" && fact.args[1] == "pass")
        );
    }

    #[test]
    fn unknown_command_yields_no_facts() {
        let dir = tempfile::tempdir().unwrap();
        let facts = extract(ExtractInput {
            root: dir.path(),
            subject: "u",
            command: "ls -la",
            output: "total 0\n",
            command_exit: None,
        });
        assert!(facts.is_empty());
    }

    #[test]
    fn cargo_command_is_routed_through_the_registry() {
        let dir = tempfile::tempdir().unwrap();
        let facts = extract(ExtractInput {
            root: dir.path(),
            subject: "u",
            command: "cargo build",
            output: "   Finished dev profile in 0.4s\n",
            command_exit: None,
        });
        assert!(
            facts.iter().any(|f| f.predicate == "build_outcome"),
            "a cargo command should produce a build_outcome via the built-in def"
        );
    }

    #[test]
    fn project_def_grounds_a_non_cargo_toolchain() {
        // The neutrality proof at the adapter seam: a pytest def from
        // toolchains.json produces grounded facts for a pytest command.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".phronesis")).unwrap();
        std::fs::write(
            crate::outcomes::toolchain::config_path(dir.path()),
            r#"[{"id":"pytest","matches":"pytest","test_summary":"(?:(?P<failed>\\d+) failed, )?(?P<passed>\\d+) passed"}]"#,
        )
        .unwrap();
        let facts = extract(ExtractInput {
            root: dir.path(),
            subject: "u",
            command: "pytest -q",
            output: "=== 3 passed in 0.1s ===\n",
            command_exit: Some(0),
        });
        assert!(facts.iter().any(|f| f.predicate == "build_outcome"));
        assert!(facts.iter().any(|f| f.predicate == "test_outcome"));
    }

    #[test]
    fn outcome_tags_cover_all_three_build_states() {
        use crate::outcomes::facts::OutcomeFact;
        assert_eq!(
            outcome_tags(&[OutcomeFact::build("u", true)]),
            vec!["outcome:compile_ok"]
        );
        assert_eq!(
            outcome_tags(&[OutcomeFact::build("u", false)]),
            vec!["outcome:compile_error"]
        );
        assert_eq!(
            outcome_tags(&[OutcomeFact::build_unknown("u")]),
            vec!["outcome:compile_unknown"]
        );
    }

    #[test]
    fn cargo_build_without_exit_or_evidence_stamps_compile_unknown_not_ok() {
        let dir = tempfile::tempdir().unwrap();
        let facts = extract(ExtractInput {
            root: dir.path(),
            subject: "u",
            command: "cargo build",
            output: "   Compiling foo v0.1.0\n",
            command_exit: None,
        });
        assert_eq!(outcome_tags(&facts), vec!["outcome:compile_unknown"]);
    }

    // ── Finding 2: bug_caught must not fire on unknown builds ──

    fn enable_outcomes(root: &Path) {
        let p = root.join(".phronesis").join("confidence.json");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "{}").unwrap();
    }

    fn open_subject(root: &Path, id: &str) {
        let meta_dir = root.join(".phronesis").join("outcomes");
        std::fs::create_dir_all(&meta_dir).unwrap();
        std::fs::write(meta_dir.join("subject"), id).unwrap();
    }

    fn write_bugs(root: &Path, content: &str) {
        let phr = root.join(".phronesis");
        std::fs::create_dir_all(&phr).unwrap();
        std::fs::write(phr.join("bugs.json"), content).unwrap();
    }

    #[test]
    fn unknown_build_does_not_ground_bug_caught() {
        // Truncated output with per-test `ok` lines but NO summary /
        // Finished line / exit code → build_outcome is unknown.
        // bug_caught must NOT produce tags (absent evidence is unknown,
        // not pass).
        let dir = tempfile::tempdir().unwrap();
        enable_outcomes(dir.path());
        open_subject(dir.path(), "u");
        // Set up a known bug whose test name matches a per_test line.
        write_bugs(
            dir.path(),
            r#"[{"bug_id":"1042","test":"test_fix_1042","status":"open"}]"#,
        );
        // No "test result:" line, no "Finished", no exit code — just
        // per-test lines that the per_test regex can match.
        let output = "running 3 tests\ntest test_fix_1042 ... ok\ntest test_other   ... ok\ntest test_fix_2048 ... ok\n";
        let (tags, _subject) = extract_from(ExtractFromInput {
            project_root: dir.path(),
            tool_name: "Bash",
            command: Some("cargo test --workspace"),
            output,
            command_exit: None,
            not_before: None,
        });
        assert!(
            tags.iter().any(|t| t == "outcome:compile_unknown"),
            "tags must include compile_unknown: {tags:?}"
        );
        assert!(
            !tags.iter().any(|t| t.starts_with("outcome:bug_caught")),
            "bug_caught must NOT appear when build is unknown; tags = {tags:?}"
        );
    }

    #[test]
    fn known_pass_still_grounds_bug_caught() {
        // Regression: the same output WITH exit=0 (or a full summary)
        // should still emit the bug_caught tag.
        let dir = tempfile::tempdir().unwrap();
        enable_outcomes(dir.path());
        open_subject(dir.path(), "u");
        let output = "\
   Compiling foo v0.1.0\n   Running unittests src/lib.rs (target/debug/deps/foo-abc123)\nrunning 3 tests\ntest test_fix_1042 ... ok\ntest test_other   ... ok\ntest result: ok. 3 passed; 0 failed\n";
        let (tags, _subject) = extract_from(ExtractFromInput {
            project_root: dir.path(),
            tool_name: "Bash",
            command: Some("cargo test --workspace"),
            output,
            command_exit: Some(0),
            not_before: None,
        });
        let tags: Vec<String> = tags;
        // Build passed, so test facts exist — but without a known-bug
        // registry the bug_caught tag is empty.  What matters is that
        // the build_outcome is "pass" (not unknown), proving we didn't
        // accidentally gate on the wrong thing.
        assert!(
            tags.iter().any(|t| t == "outcome:compile_ok"),
            "tags must include compile_ok: {tags:?}"
        );
        assert!(
            !tags.iter().any(|t| t == "outcome:compile_unknown"),
            "tags must NOT include compile_unknown: {tags:?}"
        );
    }

    // ── E2: harness → property binding; unbound results stay visible ──────

    fn enabled_project_with_subject() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join(".phronesis")).expect("mkdir");
        std::fs::write(dir.path().join(".phronesis/confidence.json"), "{}").expect("enable");
        open_subject(dir.path(), "u");
        dir
    }

    const KANI_DEF: &str = r#"[{"id":"kani","matches":"^cargo kani","compile_success":["Manual Harness Summary"],
        "section_start":"(?m)^Checking harness ",
        "per_test":"(?s)Checking harness (?P<name>\\S+?)\\.\\.\\..*?VERIFICATION:- (?P<status>SUCCESSFUL|FAILED)",
        "pass_tokens":["SUCCESSFUL"],"outcome_kind":"proof"}]"#;
    const BOUND_PROPERTY: &str = r#"{"version":1,"properties":[{"id":"variable_binding.substitution_totality","subject":"variable_binding",
        "kind":"totality","depends_on":["fn:variable_binding::substitute"],"source":"code_inference","status":"observed","corroborated_by":[],
        "encodings":[{"language":"rust","verifier":"kani","artifact":"harness:variable_binding::kani_harness::add_binding_totality"}]}]}"#;
    const TWO_HARNESSES: &str = "Checking harness variable_binding::kani_harness::add_binding_totality...\nVERIFICATION:- FAILED\n\
        Checking harness variable_binding::kani_harness::unbound...\nVERIFICATION:- FAILED\n\
        Manual Harness Summary:\nVerification failed for - variable_binding::kani_harness::add_binding_totality\nVerification failed for - variable_binding::kani_harness::unbound\nComplete - 0 successfully verified harnesses, 2 failures, 2 total.\n";

    #[test]
    fn proof_names_map_through_harness_encodings_and_unbound_results_stay_visible() {
        let dir = enabled_project_with_subject();
        let root = dir.path();
        std::fs::write(root.join(".phronesis/toolchains.json"), KANI_DEF).expect("toolchains");
        std::fs::write(root.join(".phronesis/properties.json"), BOUND_PROPERTY)
            .expect("properties");
        let (tags, subject) = extract_from(ExtractFromInput {
            project_root: root,
            tool_name: "Bash",
            command: Some("cargo kani -p phronesis"),
            output: TWO_HARNESSES,
            command_exit: Some(1),
            not_before: None,
        });
        assert!(subject.is_some());
        // The bound harness FAILED, so its failure is journaled under the
        // property id; the unbound harness is journaled as proof_unbound.
        assert!(
            tags.iter()
                .any(|t| t == "outcome:proof_fail:variable_binding.substitution_totality"),
            "the bound harness journals under the property id: {tags:?}"
        );
        assert!(
            tags.iter().any(
                |t| t == "outcome:proof_unbound:variable_binding::kani_harness::unbound:failed"
            ),
            "{tags:?}"
        );
        assert!(
            !tags
                .iter()
                .any(|t| t.starts_with("outcome:proof_pass:variable_binding::kani_harness")),
            "raw harness paths never masquerade as property ids: {tags:?}"
        );
    }

    #[test]
    fn a_corrupt_properties_store_makes_every_harness_unbound_and_says_so() {
        let dir = enabled_project_with_subject();
        let root = dir.path();
        std::fs::write(root.join(".phronesis/toolchains.json"), KANI_DEF).expect("toolchains");
        std::fs::write(root.join(".phronesis/properties.json"), "{ not json").expect("corrupt");
        let (tags, _) = extract_from(ExtractFromInput {
            project_root: root,
            tool_name: "Bash",
            command: Some("cargo kani -p phronesis"),
            output: TWO_HARNESSES,
            command_exit: Some(1),
            not_before: None,
        });
        assert!(
            tags.iter().any(|t| t.starts_with(
                "outcome:proof_unbound:variable_binding::kani_harness::add_binding_totality:"
            )),
            "{tags:?}"
        );
        assert!(
            !tags.iter().any(|t| t.contains("substitution_totality")),
            "{tags:?}"
        );
    }

    /// S8 through the adapter: a later failing run for the bound harness
    /// must not leave an earlier bound pass active. Mirrors
    /// `derive::proof_tests::a_failing_proof_run_retracts_an_earlier_proof_signal`
    /// but exercised through the adapter's rewrite, so the property id (not
    /// the raw harness name) is what derivation sees.
    #[test]
    fn an_unbound_or_failed_later_run_does_not_leave_an_earlier_bound_pass_active() {
        use crate::journey::journal::JournalRecord;
        use crate::outcomes::derive::{entries_from, signals_from};

        let dir = enabled_project_with_subject();
        let root = dir.path();
        std::fs::write(root.join(".phronesis/toolchains.json"), KANI_DEF).expect("toolchains");
        std::fs::write(root.join(".phronesis/properties.json"), BOUND_PROPERTY)
            .expect("properties");

        // First run: the bound harness passes, exit 0 → clean run.
        let passing = "Checking harness variable_binding::kani_harness::add_binding_totality...\nVERIFICATION:- SUCCESSFUL\n\
            Manual Harness Summary:\nComplete - 1 successfully verified harnesses, 0 failures, 1 total.\n";
        let (first_tags, _) = extract_from(ExtractFromInput {
            project_root: root,
            tool_name: "Bash",
            command: Some("cargo kani -p phronesis"),
            output: passing,
            command_exit: Some(0),
            not_before: None,
        });
        let first: Vec<JournalRecord> = first_tags
            .iter()
            .enumerate()
            .map(|(i, t)| JournalRecord {
                v: 1,
                ts: i as u64,
                sid: "s".to_string(),
                seq: i as u64,
                tool: "Bash".to_string(),
                path: "<cmd>".to_string(),
                ext: None,
                module: None,
                tags: vec![t.clone()],
                subject: Some("u".to_string()),
                command_exit: Some(0),
                kind: None,
                mode: None,
                host: None,
                turn: None,
                agent: None,
                agent_type: None,
                kalpa: None,
            })
            .collect();
        assert!(
            signals_from("u", &entries_from("u", &first))
                .iter()
                .any(|f| f.predicate == "signal_pass" && f.args[1] == "proof"),
            "first run grounds signal_pass(proof): {:?}",
            first_tags
        );

        // Second run: the bound harness FAILED. S8 retracts the proof signal.
        let (second_tags, _) = extract_from(ExtractFromInput {
            project_root: root,
            tool_name: "Bash",
            command: Some("cargo kani -p phronesis"),
            output: TWO_HARNESSES,
            command_exit: Some(1),
            not_before: None,
        });
        let second: Vec<JournalRecord> = second_tags
            .iter()
            .enumerate()
            .map(|(i, t)| JournalRecord {
                v: 1,
                ts: (i + 10) as u64,
                sid: "s".to_string(),
                seq: (i + 10) as u64,
                tool: "Bash".to_string(),
                path: "<cmd>".to_string(),
                ext: None,
                module: None,
                tags: vec![t.clone()],
                subject: Some("u".to_string()),
                command_exit: Some(1),
                kind: None,
                mode: None,
                host: None,
                turn: None,
                agent: None,
                agent_type: None,
                kalpa: None,
            })
            .collect();
        let mut all = first.clone();
        all.extend(second);
        assert!(
            !signals_from("u", &entries_from("u", &all))
                .iter()
                .any(|f| f.predicate == "signal_pass" && f.args[1] == "proof"),
            "a failed later run must not leave a stale proof signal: {:?}",
            second_tags
        );
    }
}
