//! Hook subcommands: pre-check (PreToolUse) and post-check (PostToolUse).
//!
//! The top-level entry points are [`run_pre_check`] and [`run_post_check`],
//! re-exported from the sub-modules where they live.  Shared primitives
//! (payload parsing, rule loading, fact helpers, logging) stay here.

mod edit_images;
pub(crate) use edit_images::{DiskImage, read_disk_image};
mod journey_record;
mod lifecycle_wiring;
mod post;
mod pre;
pub(crate) mod seq;

pub use post::run_post_check;
pub(crate) use post::{PostContentInput, assert_post_content_facts};
pub use pre::run_pre_check;

use std::collections::HashSet;
use std::path::Path;
use std::process;

use phr::consequence::Consequence;
use phr::{Fact, ReteNetwork, Rule};
use serde::Deserialize;
use thiserror::Error;

use crate::action_log::{self, LogEntry};
use crate::clock_facts;
use crate::journey;
use crate::outcomes;
use crate::security;
use fs2::FileExt as _;

/// The rules on disk did not load. `failing_file` is the file to edit to
/// fix it — the one tool call a load error does not block.
#[derive(Debug, Error)]
#[error("rules could not be loaded: {message}")]
struct RulesLoadError {
    message: String,
    failing_file: std::path::PathBuf,
    /// An installed language pack failed to load: the repair is the pack
    /// CLI, not an edit (see `language_packs::repair`).
    pack_failure: bool,
}

/// Hook-internal error type. Engine failures arrive typed as
/// [`phr::ReteError`]; the `Engine(String)` variant remains for non-engine
/// string sources. Future variants (e.g. `FactValidation`,
/// `ContentTooLarge`) can be added without changing helper signatures.
#[derive(Debug, Error)]
pub(crate) enum HookError {
    #[error(transparent)]
    Calendar(#[from] crate::work_calendar::CalendarError),
    #[error("RETE engine error: {0}")]
    Engine(String),
    #[error("RETE engine error: {0}")]
    Rete(#[from] phr::ReteError),
}

impl From<String> for HookError {
    fn from(s: String) -> Self {
        HookError::Engine(s)
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct HookPayload {
    pub(super) tool_name: Option<String>,
    pub(super) tool_input: Option<serde_json::Value>,
    /// PostToolUse payloads carry the tool's output here. Claude Code and
    /// Gemini both send `tool_response`; this repo's own integration tests
    /// use `tool_output`. The alias accepts both.
    #[serde(default, alias = "tool_response")]
    pub(super) tool_output: Option<serde_json::Value>,
    /// Claude Code reports a failed tool call as `PostToolUseFailure`, with
    /// the result as display text here instead of a `tool_response`.
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    is_interrupt: Option<bool>,
    // Correlation fields parsed here, read by the host adapters in Plans 2 and 3
    // (`claude_hook.rs`, `codex_hook.rs`); no Plan 1 code path consumes them yet.
    #[serde(default)]
    #[allow(dead_code)]
    pub(super) session_id: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub(super) tool_use_id: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub(super) hook_event_name: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub(super) agent_id: Option<String>,
}

/// Keys whose string value is free human or model text and must never reach
/// `payloads.jsonl`, which `docs/guides/payload-corpus-promotion.md` copies into a
/// committed tree. `prompt` covers Claude/Codex `UserPromptSubmit`, Gemini
/// `BeforeAgent`, and Gemini `invoke_agent`'s `tool_input.prompt`;
/// `prompt_response` covers Gemini `AfterAgent`; `last_assistant_message`
/// covers Codex `SubagentStop`.
pub(crate) const REDACTED_KEYS: [&str; 3] = ["prompt", "prompt_response", "last_assistant_message"];

/// Replace every `REDACTED_KEYS` string value, **at any depth**, with
/// `"<redacted:N bytes>"`. `None` when `raw` is not valid JSON: it cannot be
/// redacted, so the caller writes nothing rather than a verbatim copy.
///
/// The placeholder's `N` is the original byte length, which deliberately
/// reveals it; the spec records that as a decision.
pub fn redact_for_capture(raw: &str) -> Option<String> {
    fn walk(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(obj) => {
                for (k, val) in obj.iter_mut() {
                    if REDACTED_KEYS.contains(&k.as_str()) {
                        // Redact whatever shape the host used: a string, or an
                        // array of content blocks. Nested text must never reach
                        // the capture file.
                        let n = match &*val {
                            serde_json::Value::String(s) => s.len(),
                            other => other.to_string().len(),
                        };
                        *val = serde_json::Value::String(format!("<redacted:{n} bytes>"));
                    } else {
                        walk(val);
                    }
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    let mut v = serde_json::from_str::<serde_json::Value>(raw).ok()?;
    walk(&mut v);
    serde_json::to_string(&v).ok()
}

/// Print `{}` to stdout and exit 0.
///
/// Gemini's hook protocol requires parseable JSON on stdout for every exit-0
/// response. Claude Code ignores stdout on exit 0, so this is safe for both
/// runtimes. Call this instead of `process::exit(0)` everywhere the hook
/// decides to allow without comment.
fn exit_ok() -> ! {
    println!("{{}}");
    process::exit(0);
}

fn read_payload(phase: &str) -> anyhow::Result<HookPayload> {
    let input = security::read_stdin_capped()?;
    capture_raw_payload(phase, &input);
    let mut payload: HookPayload = serde_json::from_str(&input)?;
    if payload.tool_output.is_none()
        && let Some(error) = payload.error.take()
    {
        payload.tool_output = Some(failed_response(&error, payload.is_interrupt));
    }
    Ok(payload)
}

/// The `tool_response` a failed command would have had. A command that ran
/// and exited starts its error with `Exit code N`; without that line nothing
/// is known about the exit.
fn failed_response(error: &str, interrupted: Option<bool>) -> serde_json::Value {
    let (first, rest) = error.split_once('\n').unwrap_or((error, ""));
    let code: Option<i32> = first
        .trim()
        .strip_prefix("Exit code ")
        .and_then(|code| code.parse().ok());
    let mut response = serde_json::json!({
        "stdout": if code.is_some() { rest } else { error },
        "interrupted": interrupted.unwrap_or(false),
    });
    if let Some(code) = code {
        response["exit_code"] = code.into();
    }
    response
}

/// When `PHRONESIS_CAPTURE_DIR` is set, append the **redacted** stdin payload
/// as one JSONL record to `<dir>/payloads.jsonl`. Best-effort: capture must
/// never change hook behavior or exit codes, so every failure path returns
/// silently. Uses an exclusive advisory file lock (fs2 flock) around the
/// write so concurrent hook processes cannot interleave lines.
pub(crate) fn capture_raw_payload(phase: &str, raw: &str) {
    let Ok(dir) = std::env::var("PHRONESIS_CAPTURE_DIR") else {
        return;
    };
    // Redact free-text fields before anything is written. Prompt text must
    // never reach `payloads.jsonl`, which the corpus-promotion doc copies
    // into a committed tree (spec §"Payload capture").
    let Some(redacted) = redact_for_capture(raw) else {
        // Stdin that is not valid JSON cannot be redacted, so it is not written
        // at all. One stderr line names the event; the payload itself is not
        // echoed, because the reason it failed to parse may be that it is
        // truncated free text.
        eprintln!("phronesis: capture skipped for {phase}: stdin is not valid JSON");
        return;
    };
    let record = serde_json::json!({
        "ts": unix_secs_now(),
        "phase": phase,
        // Already a redacted `Value` round-trip, so this parse cannot fail.
        "raw": serde_json::from_str::<serde_json::Value>(&redacted)
            .unwrap_or(serde_json::Value::Null),
    });
    let dir = std::path::Path::new(&dir);
    // The capture dir is named by an env var a human just typed; it usually
    // does not exist yet. Creating it is best-effort like everything else here
    // — if it fails, the open below fails and capture stays silent.
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join("payloads.jsonl");
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        return;
    };
    if file.lock_exclusive().is_err() {
        return;
    }
    use std::io::Write as _;
    let _ = writeln!(file, "{record}");
    let _ = file.unlock();
}

/// Current epoch seconds — best-effort. Returns 0 on clock-before-epoch (won't
/// happen on real hardware) so callers don't need to thread errors through
/// what is fundamentally a stamp.
fn unix_secs_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Load rules for the given phase.
///
/// Returns `Ok(None)` when no rules file exists (allow). Returns
/// `Err(_)` when the file exists but is unreadable or malformed — callers must
/// treat this as a fail-closed condition rather than silently allowing.
///
/// The path is resolved against the project root (`PHRONESIS_PROJECT_ROOT` or
/// CWD) rather than the bare CWD, so the hook reads the *project's* rules
/// regardless of where it was invoked from. This closes security finding #10.
struct LoadedRules {
    rules: Vec<Rule>,
    override_facts: Vec<phr::Fact>,
    registry: crate::language_packs::PackRegistry,
}

fn load_rules(phase: &str, _file_path: &str) -> Result<Option<LoadedRules>, RulesLoadError> {
    let root = security::project_root();
    let registry = crate::language_packs::load(&root).map_err(|error| {
        let location = crate::language_packs::repair::locate_broken_pack(&root, &error);
        let hint = location
            .as_deref()
            .map(crate::language_packs::repair::repair_hint)
            .unwrap_or_default();
        let failing_file =
            location.unwrap_or_else(|| root.join(crate::language_packs::registry::PACKS_DIR));
        RulesLoadError {
            message: format!("{}: {error}.{hint}", failing_file.display()),
            failing_file,
            pack_failure: true,
        }
    })?;
    let resolved = crate::rule_layers::resolve_with_registry(&root, &registry).map_err(|e| {
        let failing_file = e.failing_file(&root);
        let shown = failing_file.display().to_string();
        let message = e.to_string();
        // Most errors already name their file; the rest get it prefixed.
        let message = if message.contains(&shown) {
            message
        } else {
            format!("{shown}: {message}")
        };
        RulesLoadError {
            message,
            failing_file,
            pack_failure: e.is_pack_failure(),
        }
    })?;

    let override_facts = crate::rule_layers::override_facts(&resolved.overrides);
    let rules: Vec<Rule> = resolved
        .rules
        .into_iter()
        .filter(|r| r.phase == phase)
        .map(|r| crate::rules_file::rule_from_disk(&r).0)
        .collect();

    // An empty phase has no structural-fact demand. Inventory validation above
    // still fails closed; grammar activation belongs to the demand gate.
    if rules.is_empty() {
        Ok(None)
    } else {
        Ok(Some(LoadedRules {
            rules,
            override_facts,
            registry,
        }))
    }
}

fn extract_file_path(payload: &HookPayload) -> String {
    payload
        .tool_input
        .as_ref()
        .and_then(|input| input.get("file_path"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn extract_new_content(payload: &HookPayload, tool_name: &str) -> Option<String> {
    let input = payload.tool_input.as_ref()?;
    match tool_name {
        "Edit" => input
            .get("new_string")
            .and_then(|v| v.as_str())
            .map(String::from),
        "Write" => input
            .get("content")
            .and_then(|v| v.as_str())
            .map(String::from),
        // MultiEdit: `edits` is an array of {old_string, new_string}. Concatenate
        // every new_string so the pattern and diff checks see all additions
        // together. Order is preserved, joined with newlines.
        "MultiEdit" => extract_multiedit_field(input, "new_string"),
        // Bash: the full command string is treated as "new content" so rules
        // can match on its text. This is how we catch deflective language in
        // `git commit -m`, `gh pr create`, etc. without needing a separate
        // Bash-specific predicate.
        "Bash" | "run_shell_command" => input
            .get("command")
            .and_then(|v| v.as_str())
            .map(String::from),
        // Gemini: replace = Edit, write_file = Write (same field names)
        "replace" => input
            .get("new_string")
            .and_then(|v| v.as_str())
            .map(String::from),
        "write_file" => input
            .get("content")
            .and_then(|v| v.as_str())
            .map(String::from),
        _ => None,
    }
}

fn extract_old_content(payload: &HookPayload, tool_name: &str) -> Option<String> {
    let input = payload.tool_input.as_ref()?;
    match tool_name {
        "Edit" | "replace" => input
            .get("old_string")
            .and_then(|v| v.as_str())
            .map(String::from),
        // MultiEdit: same shape as `extract_new_content` but for the removed side.
        "MultiEdit" => extract_multiedit_field(input, "old_string"),
        _ => None,
    }
}

pub(crate) fn provider_event(
    payload: &HookPayload,
    tool_name: &str,
    file_path: &str,
    phase: &str,
) -> crate::predicate_provider::ProviderEvent {
    let new_content = extract_new_content(payload, tool_name).unwrap_or_default();
    crate::predicate_provider::ProviderEvent {
        phase: phase.to_string(),
        tool_name: tool_name.to_string(),
        file_path: file_path.to_string(),
        // Relativized with the *same* helper the graph hydrator uses, so the
        // two agree by construction rather than by coincidence. A provider
        // fact and a graph fact can then join on a path.
        file_rel: phronesis_graph::mcp_support::repo_relative(
            &crate::security::project_root(),
            file_path,
        )
        .unwrap_or_default(),
        files: Vec::new(),
        old_content: extract_old_content(payload, tool_name).unwrap_or_default(),
        command: matches!(tool_name, "Bash" | "run_shell_command")
            .then_some(new_content.clone())
            .unwrap_or_default(),
        new_content,
        output: payload
            .tool_output
            .as_ref()
            .map(serde_json::Value::to_string)
            .unwrap_or_default(),
    }
}

/// Collect a single string field from each entry in a MultiEdit `edits` array,
/// joining them with newlines. Returns `None` when the array is missing or empty.
fn extract_multiedit_field(input: &serde_json::Value, field: &str) -> Option<String> {
    let edits = input.get("edits")?.as_array()?;
    let parts: Vec<String> = edits
        .iter()
        .filter_map(|e| e.get(field).and_then(|v| v.as_str()).map(String::from))
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// Pack-marker facts shared by `run_pre_check` and `run_post_check`: assert
/// a zero-arg fact (e.g. `confidence_enabled`) for each pack the project has
/// opted into. Lets rules from one pack self-deactivate when a superseding
/// pack is active. See `docs/specs/SPEC-pack-opt-in-facts.md`.
pub(crate) async fn assert_pack_marker_facts(network: &ReteNetwork, project_root: &Path) {
    for marker in clock_facts::pack_markers(project_root) {
        let args: Vec<&str> = marker.args.iter().map(String::as_str).collect();
        let fact_id = crate::fact_id::fact_id(marker.predicate, &args);
        if let Err(e) = network
            .assert_fact(Fact {
                id: fact_id,
                predicate: marker.predicate.to_string(),
                args: marker.args,
                timestamp: 0,
                source: Some("hook".to_string()),
            })
            .await
        {
            eprintln!("phronesis: pack marker assertion skipped: {}", e);
        }
    }
}

/// Why [`build_rule_network`] could not produce a network. Every variant is
/// fatal to the hook: the pre-phase fails closed on it (block / deny) and the
/// post-phase surfaces it as a warning. The `Display` text is the reason shown
/// to the agent, so it names what failed.
#[derive(Debug, Error)]
pub(crate) enum NetworkBuildError {
    #[error("failed to load rule: {0}")]
    AddRule(phr::ReteError),
    #[error("failed to assert facts: {0}")]
    CommonFacts(HookError),
    #[error("failed to assert rule override provenance: {0}")]
    OverrideFact(phr::ReteError),
    /// A journey configuration error (undefined selector, bad window). I/O
    /// errors never reach here — [`assert_journey_facts_into`] swallows them.
    #[error("{0}")]
    Journey(journey::derive::DeriveError),
}

/// Inputs to [`build_rule_network`].
pub(crate) struct RuleNetworkInput<'a> {
    pub(crate) rules: &'a [Rule],
    pub(crate) override_facts: &'a [Fact],
    pub(crate) file_path: &'a str,
    /// Lower-cased into the `change_type` fact.
    pub(crate) tool_name: &'a str,
    /// `"pre"` or `"post"`, asserted as `hook_phase`.
    pub(crate) phase: &'a str,
    pub(crate) project_root: &'a Path,
}

/// The fallible core of hook-time network construction, shared by every
/// host adapter (`pre-check`, `post-check`, `codex-hook`): load the rules,
/// assert the common facts and rule-override provenance, then derive the
/// journey facts the rules reference.
///
/// Any error here is a configuration or engine failure the caller must not
/// ignore — see `.phronesis/wiki/decisions/2026-06-23-undefined-selector-rejection.md`.
/// Sharing one builder is what keeps the hosts from drifting apart on that
/// policy: the Codex adapter once discarded every one of these errors and
/// allowed edits `pre-check` blocked.
pub(crate) async fn build_rule_network(
    input: RuleNetworkInput<'_>,
) -> Result<ReteNetwork, NetworkBuildError> {
    let mut net = crate::net::build_network();
    for rule in input.rules {
        report_unbound_at_load(rule);
        net.add_rule(rule.clone())
            .await
            .map_err(NetworkBuildError::AddRule)?;
    }
    crate::hook_facts::assert_common_facts(&net, input.file_path, input.tool_name, input.phase)
        .await
        .map_err(NetworkBuildError::CommonFacts)?;
    for fact in input.override_facts {
        net.assert_fact(fact.clone())
            .await
            .map_err(NetworkBuildError::OverrideFact)?;
    }
    assert_journey_facts_into(&mut net, input.project_root, input.rules)
        .await
        .map_err(NetworkBuildError::Journey)?;
    Ok(net)
}

/// Journey wiring shared by `run_pre_check` and `run_post_check`: derive the
/// `journey_*` facts the rules reference, assert them into the live network.
///
/// Failure policy is split by error category — see
/// `.phronesis/wiki/decisions/2026-06-23-undefined-selector-rejection.md`:
///
/// - **Configuration errors** (`BadWindow`, `UndefinedSelector`) bubble up
///   to the caller, which fails the hook closed. A typo in `rules.json` or
///   `journey.json` can't fix itself by retrying, and the most dangerous
///   shape (absence rules with a missing tagger) fires constantly without
///   the user noticing if we fail open.
/// - **I/O errors** (`Journal`) are logged and swallowed. Transient
///   journal hiccups shouldn't block every edit, and rules that don't
///   reference `journey_*` are unaffected anyway.
async fn assert_journey_facts_into(
    network: &mut ReteNetwork,
    project_root: &Path,
    rules: &[Rule],
) -> Result<(), journey::derive::DeriveError> {
    if std::env::var("PHRONESIS_NO_JOURNEY").is_ok() {
        return Ok(());
    }
    let cfg = match journey::load_config(project_root) {
        Ok(c) => c,
        Err(journey::ConfigError::NotFound(_)) => journey::tagger::TaggerConfig::default(),
        Err(e) => {
            eprintln!("phronesis: journey config skipped: {}", e);
            journey::tagger::TaggerConfig::default()
        }
    };
    let sid = journey::current_sid(project_root);
    let now = unix_secs_now();
    let scope = journey::derive::WindowScope {
        current_sid: &sid,
        now_ts: now,
    };
    if let Err(e) = journey::derive::assert_facts(
        network,
        journey::derive::DeriveInput {
            project_root,
            rules,
            config: &cfg,
            scope,
        },
    )
    .await
    {
        if e.is_config_error() {
            return Err(e);
        }
        eprintln!("phronesis: journey derivation skipped: {}", e);
    }
    Ok(())
}

/// Pre-check side of confidence scoring: assert the open work unit's
/// `signal_pass` facts so gate rules (`facts_count('signal_pass', ...)`) can
/// fire. Opt-in and fail-open.
pub(crate) async fn assert_confidence_signals(network: &ReteNetwork) {
    let root = security::project_root();
    if !outcomes::enabled(&root) {
        return;
    }
    let Some(subject) = outcomes::subject::current(&root) else {
        return;
    };
    let signals = match outcomes::signals(&root, &subject) {
        Ok(s) => s,
        Err(_) => return,
    };
    for fact in signals {
        let args: Vec<&str> = fact.args.iter().map(String::as_str).collect();
        let id = crate::fact_id::fact_id(fact.predicate, &args);
        let _ = network
            .assert_fact(Fact {
                id,
                predicate: fact.predicate.to_string(),
                args: fact.args,
                timestamp: 0,
                source: Some("hook".to_string()),
            })
            .await;
    }
}

/// Record a hook event to `.phronesis/log.jsonl`. Best-effort: log failures
/// are intentionally swallowed because we never want logging to alter the
/// hook's exit code (which is the contract Claude Code depends on).
///
/// Parameters for [`log_hook_event`].
pub(super) struct LogEventInput<'a> {
    pub(super) phase: &'static str,
    pub(super) tool_name: &'a str,
    pub(super) file_path: &'a str,
    pub(super) exit: i32,
    pub(super) command_exit: Option<i32>,
    pub(super) consequences: &'a [LoggedConsequence],
    /// The open work unit (`outcomes::subject::current`), when any. Absent —
    /// not empty, not null — when no unit is open. This is the join key
    /// `phr-mcp unit show` and the governed-throughput count use to answer
    /// "which rules were evaluated against this work item".
    pub(super) subject: Option<&'a str>,
}

/// One reason a hook blocked, written to the action log as an element of
/// `blocked_by` on every exit-2 entry. `kind` is `"rule"` for a rule verdict
/// (with the rule id) or `"fail_closed"` when the hook could not evaluate and
/// blocked rather than allow (with the `stage` that failed, when known).
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct BlockReason {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    rule: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stage: Option<&'static str>,
    message: String,
}

impl BlockReason {
    pub(crate) fn fail_closed(stage: Option<&'static str>, message: impl Into<String>) -> Self {
        Self {
            kind: "fail_closed",
            rule: None,
            stage,
            message: message.into(),
        }
    }

    /// One `rule` reason per blocking consequence (after any demotion).
    pub(crate) fn from_violations(items: &[LoggedConsequence]) -> Vec<Self> {
        items
            .iter()
            .filter(|c| c.action_type == "constraint_violation")
            .map(|c| Self {
                kind: "rule",
                rule: Some(c.rule_id.to_string()),
                stage: None,
                message: c.message.clone(),
            })
            .collect()
    }
}

/// Log a pre-hook block that happened before or instead of a rule verdict —
/// a load error, a fact-assertion failure, a provider error. Every exit-2
/// path writes an entry, so the audit trail can always explain a block.
pub(super) fn log_fail_closed(
    tool_name: &str,
    file_path: &str,
    stage: &'static str,
    message: &str,
) {
    let subject = outcomes::subject::current(&security::project_root());
    let entry = hook_log_entry(&LogEventInput {
        phase: "pre",
        tool_name,
        file_path,
        exit: 2,
        command_exit: None,
        consequences: &[],
        subject: subject.as_deref(),
    })
    .with(
        "blocked_by",
        serde_json::to_value([BlockReason::fail_closed(Some(stage), message)])
            .unwrap_or(serde_json::Value::Null),
    );
    let path = action_log::default_path(&security::project_root());
    let _ = action_log::append(&path, &entry);
}

pub(super) fn log_hook_event(input: &LogEventInput<'_>) {
    let mut entry = hook_log_entry(input);
    if input.exit == 2 {
        let reasons = BlockReason::from_violations(input.consequences);
        entry = entry.with(
            "blocked_by",
            serde_json::to_value(reasons).unwrap_or(serde_json::Value::Null),
        );
    }
    let path = action_log::default_path(&security::project_root());
    let _ = action_log::append(&path, &entry);
}

fn hook_log_entry(input: &LogEventInput<'_>) -> LogEntry {
    let LogEventInput {
        phase,
        tool_name,
        file_path,
        exit,
        command_exit,
        consequences,
        subject,
    } = input;
    let event = match *phase {
        "pre" => "pre_check",
        "post" => "post_check",
        _ => "hook_event",
    };
    let consequences_value = serde_json::to_value(consequences).unwrap_or(serde_json::Value::Null);
    let mut entry = LogEntry::new("hook", event)
        .with("phase", phase.to_string())
        .with("tool", tool_name.to_string())
        .with("file", file_path.to_string())
        .with("exit", *exit)
        .with("consequences", consequences_value);
    if let Some(ce) = command_exit {
        entry = entry.with("command_exit", *ce);
    }
    if let Some(s) = subject {
        entry = entry.with("subject", (*s).to_string());
    }
    entry
}

pub(crate) use crate::hook_logged::LoggedConsequence;

/// Assert `cargo_command_lacks_workspace` facts for every cargo sub-command in
/// `content` that is missing `--workspace`. Shared by pre- and post-check.
pub(super) async fn assert_cargo_workspace_facts(network: &ReteNetwork, content: &str) {
    for cmd in crate::diff_extract::cargo_commands_lacking_workspace(content) {
        let fact_id = crate::fact_id::fact_id("cargo_command_lacks_workspace", &[&cmd]);
        network
            .assert_fact(Fact {
                id: fact_id,
                predicate: "cargo_command_lacks_workspace".to_string(),
                args: vec![cmd],
                timestamp: 0,
                source: Some("hook".to_string()),
            })
            .await
            .ok();
    }
}

/// Load-time diagnostic: a rule whose action names a `?var` no condition
/// binds still loads and still fires — the variable renders literally — but
/// the author almost certainly meant something else. A warning, never a load
/// failure: rejecting it would turn a message typo into a blocked project.
fn report_unbound_at_load(rule: &Rule) {
    for var in rule.unbound_action_variables() {
        eprintln!(
            "phronesis: NOTE — rule `{}` names `{var}` in its message, but no condition binds it (unbound); it renders literally",
            rule.id
        );
    }
}

/// Fire-time diagnostic for the same case, naming the rule that actually
/// fired with an unbound variable. The consequence itself is kept: a block
/// rule with an unbound variable in its message still blocks.
pub(crate) fn report_unbound_at_fire(consequences: &[Consequence]) {
    for c in consequences {
        let Some(vars) = c
            .payload
            .get("unbound_variables")
            .and_then(|v| v.as_array())
        else {
            continue;
        };
        for var in vars.iter().filter_map(|v| v.as_str()) {
            eprintln!(
                "phronesis: NOTE — rule `{}` fired with unbound `{var}`; rendered literally",
                c.predicate
            );
        }
    }
}

/// Project `consequences` into logged entries and split into
/// `(logged, violations, warnings)`, classifying through the shared
/// governance decision layer (`phronesis_governance::decision::classify`).
/// `demote_rule_ids` names the exact rule ids whose block verdicts must log
/// and print as warnings (stale-evidence demotion); graph freshness
/// detection stays a host concern and only supplies these ids. The
/// annotated consequences are left in place so callers that demote later
/// (the Codex adapter) can re-classify through the same path. Shared by
/// pre- and post-check and the Codex adapter.
pub(super) fn collect_logged(
    consequences: &mut [Consequence],
    root: &std::path::Path,
    demote_rule_ids: &std::collections::BTreeSet<phr::RuleId>,
) -> (Vec<LoggedConsequence>, Vec<String>, Vec<String>) {
    crate::graph::decisions::annotate_consequences(root, consequences);
    let (logged, violations, warnings) =
        crate::hook_logged::classify_logged(consequences, demote_rule_ids);
    report_guard_errors(&logged);
    (logged, violations, warnings)
}

/// Name each rule whose `__script__` guard failed to evaluate, once, on
/// stderr. The engine already failed closed (the rule fired as matched);
/// this makes the broken guard visible even when the rule's action is not a
/// block or warn, since the hook initializes no tracing subscriber.
fn report_guard_errors(logged: &[LoggedConsequence]) {
    let mut seen = HashSet::new();
    for c in logged {
        if let Some(error) = &c.guard_error
            && seen.insert(c.rule_id.as_str())
        {
            eprintln!(
                "phronesis: GUARD ERROR — rule `{}`: __script__ guard failed to evaluate ({error}); rule treated as matched (fail closed). Fix the guard.",
                c.rule_id
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook_facts::{
        assert_common_facts, assert_language_pack_facts, check_content_patterns,
        check_missing_patterns, collect_content_patterns, filter_new_or_increased_clone_counts,
    };
    use phr::consequence::Consequence;
    use phr::{Action, Condition, Rule};
    use std::collections::HashMap;

    fn make_payload(tool_name: &str, input: serde_json::Value) -> HookPayload {
        HookPayload {
            tool_name: Some(tool_name.to_string()),
            tool_input: Some(input),
            tool_output: None,
            error: None,
            is_interrupt: None,
            session_id: None,
            tool_use_id: None,
            hook_event_name: None,
            agent_id: None,
        }
    }

    #[test]
    fn hook_payload_parses_the_correlation_fields() {
        let p: HookPayload = serde_json::from_str(
            r#"{"tool_name":"Bash","tool_input":{"command":"ls"},
                "session_id":"s-1","tool_use_id":"tu-1",
                "hook_event_name":"PreToolUse","agent_id":"a-1"}"#,
        )
        .expect("parse");
        assert_eq!(p.session_id.as_deref(), Some("s-1"));
        assert_eq!(p.tool_use_id.as_deref(), Some("tu-1"));
        assert_eq!(p.hook_event_name.as_deref(), Some("PreToolUse"));
        assert_eq!(p.agent_id.as_deref(), Some("a-1"));

        let bare: HookPayload =
            serde_json::from_str(r#"{"tool_name":"Bash","tool_input":{}}"#).expect("parse");
        assert!(bare.session_id.is_none());
        assert!(bare.tool_use_id.is_none());
        assert!(bare.hook_event_name.is_none());
        assert!(bare.agent_id.is_none());
    }

    #[tokio::test]
    async fn proposed_lua_content_drives_a_pack_rule_end_to_end() {
        let network = ReteNetwork::new();
        network
            .add_rule(Rule {
                id: "warn-lua-dynamic-code-load".into(),
                priority: 10,
                conditions: vec![Condition {
                    predicate: "lua_dynamic_code_load".into(),
                    args: vec!["?file".into(), "?module".into(), "?loader".into()],
                    script: None,
                }],
                actions: vec![Action {
                    action_type: "constraint_warning".into(),
                    params: vec!["dynamic ?loader in ?file".into()],
                    data: None,
                }],
            })
            .await
            .unwrap();

        assert_language_pack_facts(&network, "scripts/bootstrap.lua", "load(payload)")
            .await
            .unwrap();
        network.update_agenda().await.unwrap();
        let actions = network.execute_all_agenda_items().unwrap();

        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].action_type, "constraint_warning");
        assert_eq!(
            actions[0].params,
            vec!["dynamic load in scripts/bootstrap.lua"]
        );
    }

    #[tokio::test]
    async fn proposed_yaml_duplicate_drives_a_pack_rule_end_to_end() {
        let network = ReteNetwork::new();
        network
            .add_rule(Rule {
                id: "block-yaml-duplicate-key".into(),
                priority: 10,
                conditions: vec![Condition {
                    predicate: "yaml_duplicate_key".into(),
                    args: vec!["?file".into(), "?key".into(), "?line".into()],
                    script: None,
                }],
                actions: vec![Action {
                    action_type: "constraint_warning".into(),
                    params: vec!["duplicate ?key in ?file".into()],
                    data: None,
                }],
            })
            .await
            .unwrap();

        assert_language_pack_facts(&network, "config/app.yaml", "name: one\nname: two\n")
            .await
            .unwrap();
        network.update_agenda().await.unwrap();
        let actions = network.execute_all_agenda_items().unwrap();

        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].params, vec!["duplicate name in config/app.yaml"]);
    }

    #[test]
    fn extract_file_path_from_edit() {
        let payload = make_payload(
            "Edit",
            serde_json::json!({ "file_path": "src/main.rs", "old_string": "a", "new_string": "b" }),
        );
        assert_eq!(extract_file_path(&payload), "src/main.rs");
    }

    #[test]
    fn extract_file_path_missing() {
        let payload = make_payload("Edit", serde_json::json!({}));
        assert_eq!(extract_file_path(&payload), "");
    }

    #[test]
    fn extract_new_content_edit() {
        let payload = make_payload(
            "Edit",
            serde_json::json!({ "file_path": "f.rs", "new_string": "fn main() {}" }),
        );
        assert_eq!(
            extract_new_content(&payload, "Edit"),
            Some("fn main() {}".to_string())
        );
    }

    #[test]
    fn extract_new_content_write() {
        let payload = make_payload(
            "Write",
            serde_json::json!({ "file_path": "f.rs", "content": "hello game" }),
        );
        assert_eq!(
            extract_new_content(&payload, "Write"),
            Some("hello game".to_string())
        );
    }

    #[test]
    fn extract_new_content_unknown_tool() {
        let payload = make_payload("Read", serde_json::json!({ "file_path": "f.rs" }));
        assert_eq!(extract_new_content(&payload, "Read"), None);
    }

    #[test]
    fn extract_new_content_bash_returns_command() {
        let payload = make_payload(
            "Bash",
            serde_json::json!({ "command": "git commit -m 'pre-existing issue'" }),
        );
        assert_eq!(
            extract_new_content(&payload, "Bash"),
            Some("git commit -m 'pre-existing issue'".to_string())
        );
    }

    #[test]
    fn extract_new_content_bash_missing_command_is_none() {
        let payload = make_payload("Bash", serde_json::json!({}));
        assert_eq!(extract_new_content(&payload, "Bash"), None);
    }

    #[test]
    fn extract_new_content_multiedit_joins_all_new_strings() {
        let payload = make_payload(
            "MultiEdit",
            serde_json::json!({
                "file_path": "f.rs",
                "edits": [
                    { "old_string": "a", "new_string": "fn one() {}" },
                    { "old_string": "b", "new_string": "fn two() {}" },
                ]
            }),
        );
        assert_eq!(
            extract_new_content(&payload, "MultiEdit"),
            Some("fn one() {}\nfn two() {}".to_string())
        );
    }

    #[test]
    fn extract_old_content_multiedit_joins_all_old_strings() {
        let payload = make_payload(
            "MultiEdit",
            serde_json::json!({
                "file_path": "f.rs",
                "edits": [
                    { "old_string": "fn old_one() {}", "new_string": "x" },
                    { "old_string": "fn old_two() {}", "new_string": "y" },
                ]
            }),
        );
        assert_eq!(
            extract_old_content(&payload, "MultiEdit"),
            Some("fn old_one() {}\nfn old_two() {}".to_string())
        );
    }

    #[test]
    fn extract_multiedit_with_empty_edits_returns_none() {
        let payload = make_payload(
            "MultiEdit",
            serde_json::json!({ "file_path": "f.rs", "edits": [] }),
        );
        assert_eq!(extract_new_content(&payload, "MultiEdit"), None);
        assert_eq!(extract_old_content(&payload, "MultiEdit"), None);
    }

    #[test]
    fn extract_multiedit_with_missing_edits_returns_none() {
        let payload = make_payload("MultiEdit", serde_json::json!({ "file_path": "f.rs" }));
        assert_eq!(extract_new_content(&payload, "MultiEdit"), None);
    }

    fn patterns(s: &[&str]) -> Vec<String> {
        s.iter().map(|p| p.to_string()).collect()
    }

    #[tokio::test]
    async fn check_content_patterns_detects_unwrap() {
        let network = ReteNetwork::new();
        let content = "let x = foo.unwrap();";
        check_content_patterns(&network, "src/lib.rs", content, &patterns(&[".unwrap()"]))
            .await
            .unwrap();

        let wmes = network.get_all_wmes().await.unwrap();
        let predicates: Vec<_> = wmes.iter().map(|w| w.fact.predicate.as_str()).collect();
        assert!(predicates.contains(&"new_content_contains"));
        let args: Vec<_> = wmes
            .iter()
            .filter(|w| w.fact.predicate == "new_content_contains")
            .flat_map(|w| w.fact.args.clone())
            .collect();
        assert!(args.contains(&".unwrap()".to_string()));
    }

    #[tokio::test]
    async fn check_content_patterns_no_matches() {
        let network = ReteNetwork::new();
        let content = "let x = foo.map_err(|e| e)?;";
        check_content_patterns(&network, "src/lib.rs", content, &patterns(&[".unwrap()"]))
            .await
            .unwrap();

        let wmes = network.get_all_wmes().await.unwrap();
        assert!(wmes.is_empty());
    }

    #[tokio::test]
    async fn check_content_patterns_skips_unwrap_inside_test_block() {
        let network = ReteNetwork::new();
        let content = "\
fn production() { foo.map_err(|e| e)?; }

#[cfg(test)]
mod tests {
    #[test]
    fn it_works() {
        let v = thing.unwrap();
    }
}
";
        check_content_patterns(&network, "src/lib.rs", content, &patterns(&[".unwrap()"]))
            .await
            .unwrap();

        let wmes = network.get_all_wmes().await.unwrap();
        assert!(
            wmes.is_empty(),
            "test-scoped .unwrap() must not fire production rule"
        );
    }

    #[tokio::test]
    async fn check_content_patterns_still_fires_for_production_code() {
        let network = ReteNetwork::new();
        let content = "\
fn production() { foo.unwrap(); }

#[cfg(test)]
mod tests {
    fn t() { thing.unwrap(); }
}
";
        check_content_patterns(&network, "src/lib.rs", content, &patterns(&[".unwrap()"]))
            .await
            .unwrap();

        let wmes = network.get_all_wmes().await.unwrap();
        assert_eq!(
            wmes.len(),
            1,
            "exactly one production .unwrap() should be flagged"
        );
    }

    #[tokio::test]
    async fn check_content_patterns_honors_arbitrary_pattern() {
        // Regression test: a pattern not in the old hardcoded list (e.g. dbg!)
        // must be scanned when a rule asks for it.
        let network = ReteNetwork::new();
        let content = "fn x() { dbg!(state); }";
        check_content_patterns(&network, "src/lib.rs", content, &patterns(&["dbg!("]))
            .await
            .unwrap();
        let wmes = network.get_all_wmes().await.unwrap();
        let args: Vec<_> = wmes
            .iter()
            .filter(|w| w.fact.predicate == "new_content_contains")
            .flat_map(|w| w.fact.args.clone())
            .collect();
        assert!(
            args.contains(&"dbg!(".to_string()),
            "arbitrary patterns must work, not just the legacy hardcoded list"
        );
    }

    #[tokio::test]
    async fn check_missing_patterns_detects_missing() {
        let network = ReteNetwork::new();
        let content = "fn main() {}";
        check_missing_patterns(
            &network,
            content,
            &patterns(&["SCHEMA_VERSION", "mod tests", "#[cfg(test)]"]),
        )
        .await
        .unwrap();

        let wmes = network.get_all_wmes().await.unwrap();
        let missing: Vec<_> = wmes
            .iter()
            .filter(|w| w.fact.predicate == "file_missing_pattern")
            .flat_map(|w| w.fact.args.clone())
            .collect();
        assert!(missing.contains(&"SCHEMA_VERSION".to_string()));
        assert!(missing.contains(&"mod tests".to_string()));
        assert!(missing.contains(&"#[cfg(test)]".to_string()));
    }

    #[test]
    fn collect_content_patterns_extracts_from_rules() {
        let rules = vec![
            Rule {
                id: "a".to_string(),
                priority: 1,
                conditions: vec![Condition {
                    predicate: "new_content_contains".to_string(),
                    args: vec!["dbg!(".to_string()],
                    script: None,
                }],
                actions: vec![],
            },
            Rule {
                id: "b".to_string(),
                priority: 1,
                conditions: vec![Condition {
                    predicate: "new_content_contains".to_string(),
                    args: vec!["panic!(".to_string()],
                    script: None,
                }],
                actions: vec![],
            },
            // Should be ignored — different predicate
            Rule {
                id: "c".to_string(),
                priority: 1,
                conditions: vec![Condition {
                    predicate: "file_path_matches".to_string(),
                    args: vec!["src".to_string()],
                    script: None,
                }],
                actions: vec![],
            },
        ];
        let patterns = collect_content_patterns(&rules);
        assert_eq!(patterns.len(), 2);
        assert!(patterns.contains(&"dbg!(".to_string()));
        assert!(patterns.contains(&"panic!(".to_string()));
    }

    #[test]
    fn collect_content_patterns_deduplicates() {
        let rules = vec![
            Rule {
                id: "a".to_string(),
                priority: 1,
                conditions: vec![Condition {
                    predicate: "new_content_contains".to_string(),
                    args: vec![".unwrap()".to_string()],
                    script: None,
                }],
                actions: vec![],
            },
            Rule {
                id: "b".to_string(),
                priority: 1,
                conditions: vec![Condition {
                    predicate: "new_content_contains".to_string(),
                    args: vec![".unwrap()".to_string()],
                    script: None,
                }],
                actions: vec![],
            },
        ];
        let patterns = collect_content_patterns(&rules);
        assert_eq!(patterns.len(), 1);
    }

    #[tokio::test]
    async fn assert_common_facts_creates_path_components() {
        let network = ReteNetwork::new();
        assert_common_facts(&network, "src/lib/main.rs", "Edit", "pre")
            .await
            .unwrap();

        let wmes = network.get_all_wmes().await.unwrap();
        let path_matches: Vec<_> = wmes
            .iter()
            .filter(|w| w.fact.predicate == "file_path_matches")
            .flat_map(|w| w.fact.args.clone())
            .collect();
        assert!(path_matches.contains(&"src".to_string()));
        assert!(path_matches.contains(&"lib".to_string()));
        assert!(path_matches.contains(&"main.rs".to_string()));
    }

    #[test]
    fn logged_consequence_from_rule_firing() {
        use phr::consequence::{ConsequenceKind, Provenance};
        use serde_json::json;

        let mut bindings = HashMap::new();
        bindings.insert("?fn".to_string(), "bad".to_string());
        bindings.insert("?file".to_string(), "src/lib.rs".to_string());

        let c = Consequence {
            kind: ConsequenceKind::Constraint,
            predicate: "rust-error-thiserror-for-libraries".to_string(),
            payload: json!({
                "action_type": "constraint_violation",
                "message": "`bad` in src/lib.rs returns Result<_, String>",
                "params": ["`bad` in src/lib.rs returns Result<_, String>"],
            }),
            provenance: Provenance::RuleFiring {
                rule_id: "rust-error-thiserror-for-libraries".into(),
                bound_facts: vec![],
                bindings,
                fact_sources: Default::default(),
                decisions: vec!["error-policy".to_string()],
            },
        };

        let logged = LoggedConsequence::from_consequence(&c).unwrap();
        assert_eq!(logged.rule_id, "rust-error-thiserror-for-libraries");
        assert_eq!(logged.action_type, "constraint_violation");
        assert!(logged.message.contains("returns Result"));
        assert_eq!(logged.bindings.get("?fn").map(String::as_str), Some("bad"));
        assert_eq!(logged.decisions, ["error-policy"]);
    }

    #[test]
    fn logged_consequence_returns_none_for_non_rule_firing_provenance() {
        use phr::consequence::{ConsequenceKind, Provenance};
        use serde_json::json;

        let c = Consequence {
            kind: ConsequenceKind::Snapshot,
            predicate: "lookup_symbol".to_string(),
            payload: json!({}),
            provenance: Provenance::Lookup {
                tool: "symbol_lookup".to_string(),
                schema_version: 1,
            },
        };
        assert!(LoggedConsequence::from_consequence(&c).is_none());
    }

    #[test]
    fn classify_logged_partitions_by_effective_severity() {
        use phr::consequence::{ConsequenceKind, Provenance};
        use serde_json::json;

        let mk = |rule_id: &str, action_type: &str, message: &str| Consequence {
            kind: ConsequenceKind::Constraint,
            predicate: "check".to_string(),
            payload: json!({"action_type": action_type, "message": message}),
            provenance: Provenance::RuleFiring {
                rule_id: rule_id.into(),
                bound_facts: vec![],
                bindings: HashMap::new(),
                fact_sources: Default::default(),
                decisions: Vec::new(),
            },
        };
        let mut cs = vec![
            mk("r1", "constraint_violation", "v1"),
            mk("r2", "constraint_warning", "w1"),
            mk("r3", "constraint_violation", "v2"),
        ];
        let (logged, vs, ws) = collect_logged(
            &mut cs,
            std::path::Path::new("/nonexistent"),
            &Default::default(),
        );
        assert_eq!(vs, vec!["v1", "v2"]);
        assert_eq!(ws, vec!["w1"]);
        assert_eq!(logged.len(), 3);
    }

    #[test]
    fn delta_filter_pass_through_when_old_is_none() {
        let new = vec![("foo".to_string(), 5_usize), ("bar".to_string(), 8)];
        let out = filter_new_or_increased_clone_counts(&new, None);
        assert_eq!(out, new);
    }

    #[test]
    fn delta_filter_suppresses_unchanged_count() {
        let old = vec![("foo".to_string(), 5_usize)];
        let new = vec![("foo".to_string(), 5_usize)];
        let out = filter_new_or_increased_clone_counts(&new, Some(&old));
        assert!(out.is_empty(), "unchanged count must be suppressed");
    }

    #[test]
    fn delta_filter_keeps_increased_count() {
        let old = vec![("foo".to_string(), 5_usize)];
        let new = vec![("foo".to_string(), 7_usize)];
        let out = filter_new_or_increased_clone_counts(&new, Some(&old));
        assert_eq!(out, vec![("foo".to_string(), 7_usize)]);
    }

    #[test]
    fn delta_filter_suppresses_decreased_count() {
        let old = vec![("foo".to_string(), 8_usize)];
        let new = vec![("foo".to_string(), 5_usize)];
        let out = filter_new_or_increased_clone_counts(&new, Some(&old));
        assert!(
            out.is_empty(),
            "count went down — partial improvement should not fire"
        );
    }

    #[test]
    fn delta_filter_keeps_new_function() {
        let old: Vec<(String, usize)> = vec![];
        let new = vec![("foo".to_string(), 4_usize)];
        let out = filter_new_or_increased_clone_counts(&new, Some(&old));
        assert_eq!(out, vec![("foo".to_string(), 4_usize)]);
    }

    // ── Gemini tool name tests ────────────────────────────────────────────────

    #[test]
    fn extract_new_content_gemini_replace_returns_new_string() {
        // Gemini "replace" maps to Claude "Edit": reads new_string
        let payload = make_payload(
            "replace",
            serde_json::json!({
                "file_path": "src/main.rs",
                "old_string": "fn old() {}",
                "new_string": "fn new() {}"
            }),
        );
        assert_eq!(
            extract_new_content(&payload, "replace"),
            Some("fn new() {}".to_string())
        );
    }

    #[test]
    fn extract_old_content_gemini_replace_returns_old_string() {
        // Gemini "replace" maps to Claude "Edit": reads old_string
        let payload = make_payload(
            "replace",
            serde_json::json!({
                "file_path": "src/main.rs",
                "old_string": "fn old() {}",
                "new_string": "fn new() {}"
            }),
        );
        assert_eq!(
            extract_old_content(&payload, "replace"),
            Some("fn old() {}".to_string())
        );
    }

    #[test]
    fn extract_new_content_gemini_write_file_returns_content() {
        // Gemini "write_file" maps to Claude "Write": reads content
        let payload = make_payload(
            "write_file",
            serde_json::json!({
                "file_path": "src/lib.rs",
                "content": "pub fn hello() {}"
            }),
        );
        assert_eq!(
            extract_new_content(&payload, "write_file"),
            Some("pub fn hello() {}".to_string())
        );
    }

    #[test]
    fn extract_new_content_gemini_run_shell_command_returns_command() {
        // Gemini "run_shell_command" maps to Claude "Bash": reads command
        let payload = make_payload(
            "run_shell_command",
            serde_json::json!({ "command": "cargo test --workspace" }),
        );
        assert_eq!(
            extract_new_content(&payload, "run_shell_command"),
            Some("cargo test --workspace".to_string())
        );
    }

    #[test]
    fn extract_new_content_gemini_replace_missing_new_string_is_none() {
        let payload = make_payload(
            "replace",
            serde_json::json!({ "file_path": "f.rs", "old_string": "x" }),
        );
        assert_eq!(extract_new_content(&payload, "replace"), None);
    }

    #[test]
    fn extract_old_content_gemini_replace_missing_old_string_is_none() {
        let payload = make_payload(
            "replace",
            serde_json::json!({ "file_path": "f.rs", "new_string": "x" }),
        );
        assert_eq!(extract_old_content(&payload, "replace"), None);
    }

    #[test]
    fn extract_new_content_gemini_write_file_missing_content_is_none() {
        let payload = make_payload("write_file", serde_json::json!({ "file_path": "f.rs" }));
        assert_eq!(extract_new_content(&payload, "write_file"), None);
    }

    #[test]
    fn extract_new_content_gemini_run_shell_command_missing_command_is_none() {
        let payload = make_payload("run_shell_command", serde_json::json!({}));
        assert_eq!(extract_new_content(&payload, "run_shell_command"), None);
    }

    #[test]
    fn extract_file_path_works_for_gemini_replace() {
        // file_path field name is the same for Gemini tools
        let payload = make_payload(
            "replace",
            serde_json::json!({ "file_path": "src/foo.rs", "old_string": "a", "new_string": "b" }),
        );
        assert_eq!(extract_file_path(&payload), "src/foo.rs");
    }

    #[test]
    fn extract_file_path_works_for_gemini_write_file() {
        let payload = make_payload(
            "write_file",
            serde_json::json!({ "file_path": "out/bar.rs", "content": "hello" }),
        );
        assert_eq!(extract_file_path(&payload), "out/bar.rs");
    }

    #[test]
    fn a_failed_command_keeps_its_output_and_exit_code() {
        let failed = failed_response("Exit code 101\ntest a ... FAILED", Some(false));
        assert_eq!(failed["exit_code"], 101);
        assert_eq!(failed["stdout"], "test a ... FAILED");
        // Killed or never started: no exit code is invented.
        let stopped = failed_response("Command timed out", Some(true));
        assert!(stopped.get("exit_code").is_none());
        assert_eq!(stopped["stdout"], "Command timed out");
        assert_eq!(stopped["interrupted"], true);
    }
}
