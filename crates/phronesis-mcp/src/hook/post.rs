use std::collections::HashSet;
use std::process;

use phr::Fact;

use crate::diff_extract;
use crate::hook_facts::{
    assert_coverage_facts, assert_diff_facts, assert_language_pack_facts_with_registry,
    assert_properties_facts, assert_test_facts, assert_values_facts, check_bash_command_patterns,
    check_content_patterns, check_missing_patterns, collect_bash_command_patterns,
    collect_content_patterns, collect_missing_patterns, collect_rule_predicates,
};
use crate::security::{self, MAX_FACT_CONTENT_BYTES, read_file_capped, resolve_safe_path};

use super::HookError;

/// Sentinel: `file_path` resolved outside the project root. The entrypoint
/// maps this to `process::exit(1)`.
struct PathViolation;

/// PostToolUse hook: validate the result after edit/write.
/// Exit 0 = pass, exit 1 = warn (Claude sees the message and can self-correct).
///
/// Warns (exit 1) when:
/// - stdin payload exceeds the size cap
/// - governance discovery cannot rule out a governed root (stderr only; no
///   `log.jsonl` entry when `.phronesis/` cannot be reached)
/// - `.phronesis/rules.json` is malformed
/// - `file_path` resolves outside the project root
/// - rule loading or firing fails
pub async fn run_post_check() -> anyhow::Result<()> {
    let payload = match super::read_payload("post") {
        Ok(p) => p,
        Err(e) => {
            eprintln!("phronesis: WARNING — invalid hook payload: {}", e);
            process::exit(1);
        }
    };

    // Discover governance in one pass (#184): ungoverned allows without writing
    // a stray `<cwd>/.phronesis/`; a probe error warns on stderr (exit 1).
    let root = match security::discover_project_root() {
        security::GovernanceDiscovery::Governed(root) => root,
        security::GovernanceDiscovery::Ungoverned(_) => super::exit_ok(),
        security::GovernanceDiscovery::ProbeError(reason) => {
            eprintln!("phronesis: WARNING — {reason}");
            process::exit(1);
        }
    };
    if let Ok(Some(tampered)) = crate::seal::enter(&root)
        && !tampered.is_empty()
    {
        eprintln!(
            "phronesis: WARNING — {}",
            crate::seal::tamper_message(&tampered)
        );
    }
    let raw_tool = payload.tool_name.clone().unwrap_or_default();
    let popped_inflight = super::lifecycle_wiring::post_pop_and_detect(&root, &payload, &raw_tool);
    if raw_tool == "invoke_agent" {
        super::lifecycle_wiring::gemini_subagent_stop(&root);
    }

    let tool_name = match &payload.tool_name {
        Some(name)
            if name == "Edit"
                || name == "Write"
                || name == "MultiEdit"
                || name == "Bash"
                || name == "replace"
                || name == "write_file"
                || name == "run_shell_command"
                || name == "invoke_agent" =>
        {
            name.clone()
        }
        _ => super::exit_ok(),
    };

    // Resolve project root once; used in journey paths below.
    let file_path = super::extract_file_path(&payload);

    // Structural sensor: re-extract the edited file and re-derive whole-graph
    // facts. Runs *before* rules are loaded, because the graph is machinery
    // rather than a rule — the structural pack ships `phase: "pre"` rules
    // exclusively, so gating this on the presence of post rules meant the
    // graph went stale on the first edit and the pack demoted itself to
    // warnings permanently. Best-effort: the edit already happened, so a
    // graph write failure must not interrupt the user (see `graph::sync`).
    if !file_path.is_empty() {
        crate::graph::sync::record_from_disk(&root, &file_path);
    }

    let (
        rules,
        override_facts,
        registry,
        content_patterns,
        bash_command_patterns,
        missing_patterns,
        rule_predicates,
    ) = {
        let loaded = match super::load_rules("post", &file_path) {
            Ok(Some(r)) => r,
            Ok(None) => {
                // No post rules — still journal the executed call so future
                // pre-checks see this in journey aggregators. Journey is
                // fail-open and best-effort.
                super::journey_record::journey_record_post(
                    &payload,
                    &tool_name,
                    &file_path,
                    popped_inflight.as_ref().map(|entry| entry.ts),
                )
                .await;
                super::exit_ok();
            }
            Err(e) => {
                eprintln!("phronesis: WARNING — {}", e);
                // The call already executed; journal it before exiting with a
                // warning code.
                super::journey_record::journey_record_post(
                    &payload,
                    &tool_name,
                    &file_path,
                    popped_inflight.as_ref().map(|entry| entry.ts),
                )
                .await;
                process::exit(1);
            }
        };
        let rules = loaded.rules;
        let cp = collect_content_patterns(&rules);
        let rp = collect_rule_predicates(&rules);
        let bcp = collect_bash_command_patterns(&rules);
        let mp = collect_missing_patterns(&rules);
        (
            rules,
            loaded.override_facts,
            loaded.registry,
            cp,
            bcp,
            mp,
            rp,
        )
    };

    let network = {
        // Journey facts are recomputed every invocation from the durable
        // journal, before update_agenda. Transient I/O fails open; a
        // configuration error surfaces as a post-check warning (the action
        // already happened — the next pre-check blocks until it is fixed).
        let net = match super::build_rule_network(super::RuleNetworkInput {
            rules: &rules,
            override_facts: &override_facts,
            file_path: &file_path,
            tool_name: &tool_name,
            phase: "post",
            project_root: &root,
        })
        .await
        {
            Ok(net) => net,
            Err(e) => {
                eprintln!("phronesis: WARNING — {e}");
                process::exit(1);
            }
        };
        // Pack-marker facts (e.g. `confidence_enabled`) — let rules from one
        // pack self-deactivate when a superseding pack is opted in.
        super::assert_pack_marker_facts(&net, &root).await;
        net
    };

    // Command tools carry no file_path, so the disk-read below yields no
    // content for them — their "content" is the command itself, taken from
    // the payload. Post-phase command rules are advisory (the command
    // already ran); they warn so the agent can correct course.
    if matches!(tool_name.as_str(), "Bash" | "run_shell_command")
        && let Some(command) = super::extract_new_content(&payload, &tool_name)
        && let Err(e) =
            check_bash_command_patterns(&network, &command, &bash_command_patterns).await
    {
        eprintln!("phronesis: WARNING — command pattern check failed: {}", e);
        process::exit(1);
    }

    // Validate the file path is inside the project root before reading.
    // An empty file_path means the hook input didn't include one — skip file read.
    if let Some(content) = read_disk_content(&file_path).unwrap_or_else(|_| process::exit(1)) {
        assert_post_content_facts(
            &network,
            PostContentInput {
                file_path: &file_path,
                content: &content,
                content_patterns: &content_patterns,
                missing_patterns: &missing_patterns,
                rule_predicates: &rule_predicates,
                registry: &registry,
            },
        )
        .await
        .unwrap_or_else(|_| process::exit(1));
    }

    // Coverage/property hydration: demand-gated, fail-open, opt-out via
    // PHRONESIS_NO_COVERAGE / PHRONESIS_NO_PROPERTIES. Region mapping needs
    // the whole pre-edit file, and disk already holds the new content: the
    // pre-image is reconstructed from the edit (see `edit_images`). Read
    // separately from the content facts above so a file that is unreadable
    // or over the cap still counts as wholly changed instead of vanishing.
    if !file_path.is_empty() {
        let edited: Vec<_> = super::edit_images::post_edited(
            &tool_name,
            payload
                .tool_input
                .as_ref()
                .unwrap_or(&serde_json::Value::Null),
            payload.tool_output.as_ref(),
            super::edit_images::read_disk_image(&file_path, &root),
            &file_path,
        )
        .into_iter()
        .collect();
        if assert_coverage_facts(&network, &root, &rule_predicates, &edited)
            .await
            .is_err()
            || assert_properties_facts(&network, &root, &rule_predicates, &edited)
                .await
                .is_err()
        {
            process::exit(1);
        }
    }

    let provider_event = super::provider_event(&payload, &tool_name, &file_path, "post");
    if let Err(error) =
        crate::predicate_provider::assert_facts(&network, &root, &provider_event).await
    {
        eprintln!("phronesis: WARNING — {error}");
        process::exit(1);
    }

    if let Err(e) = network.update_agenda().await {
        eprintln!("phronesis: WARNING — agenda update failed: {}", e);
        process::exit(1);
    }
    let evaluation = evaluate_network(&network, &payload, &tool_name);

    // Post-check can't undo the edit, so violations and warnings collapse to
    // the same exit code (1). The single `consequences` array on the log entry
    // preserves which rule emitted which severity for downstream consumers.
    // Read once for both exit paths below; see `hook/pre.rs` for why.
    let subject = crate::outcomes::subject::current(&security::project_root());
    if evaluation.violations.is_empty() && evaluation.warnings.is_empty() {
        super::log_hook_event(&super::LogEventInput {
            phase: "post",
            tool_name: &tool_name,
            file_path: &file_path,
            exit: 0,
            command_exit: evaluation.command_exit,
            consequences: &evaluation.logged,
            subject: subject.as_deref(),
        });
        // Journal the executed call at the tail — see SPEC §"Where it
        // plugs into the hook" — after the decision is logged, before the
        // exit.
        super::journey_record::journey_record_post(
            &payload,
            &tool_name,
            &file_path,
            popped_inflight.as_ref().map(|entry| entry.ts),
        )
        .await;
        super::exit_ok();
    }

    for v in &evaluation.violations {
        eprintln!("phronesis: WARNING — {}", v);
    }
    for w in &evaluation.warnings {
        eprintln!("phronesis: WARNING — {}", w);
    }
    super::log_hook_event(&super::LogEventInput {
        phase: "post",
        tool_name: &tool_name,
        file_path: &file_path,
        exit: 1,
        command_exit: evaluation.command_exit,
        consequences: &evaluation.logged,
        subject: subject.as_deref(),
    });
    super::journey_record::journey_record_post(
        &payload,
        &tool_name,
        &file_path,
        popped_inflight.as_ref().map(|entry| entry.ts),
    )
    .await;
    process::exit(1);
}

struct PostEvaluation {
    logged: Vec<super::LoggedConsequence>,
    violations: Vec<String>,
    warnings: Vec<String>,
    command_exit: Option<i32>,
}

fn evaluate_network(
    network: &phr::ReteNetwork,
    payload: &super::HookPayload,
    tool_name: &str,
) -> PostEvaluation {
    let mut consequences = network.fire_all_consequences().unwrap_or_else(|error| {
        eprintln!("phronesis: WARNING — rule execution failed: {}", error);
        process::exit(1);
    });
    crate::capsule::capture_for_hook(&security::project_root(), &consequences);
    super::report_unbound_at_fire(&consequences);
    // The post phase is advisory: no stale-evidence demotion applies.
    let (logged, violations, warnings) = super::collect_logged(
        &mut consequences,
        &security::project_root(),
        &std::collections::BTreeSet::new(),
    );
    let command_exit = matches!(tool_name, "Bash" | "run_shell_command")
        .then(|| super::journey_record::payload_command_exit(payload))
        .flatten();
    PostEvaluation {
        logged,
        violations,
        warnings,
        command_exit,
    }
}

/// Read the post-edited file from disk, capped at the security limit.
///
/// Returns `Ok(None)` when the path is empty or the file is unreadable.
/// Returns `Err(PathViolation)` when the path resolves outside the project
/// root — the caller maps this to `process::exit(1)`.
fn read_disk_content(file_path: &str) -> Result<Option<String>, PathViolation> {
    if file_path.is_empty() {
        return Ok(None);
    }
    let root = security::project_root();
    match resolve_safe_path(file_path, &root) {
        Ok(safe) => match read_file_capped(&safe) {
            Ok(content) => Ok(Some(content)),
            Err(e) => {
                eprintln!("phronesis: WARNING — could not read file: {}", e);
                Ok(None)
            }
        },
        Err(security::SecurityError::PathOutsideRoot(_))
        | Err(security::SecurityError::PathTraversal(_)) => {
            eprintln!(
                "phronesis: WARNING — file_path {:?} is outside project root",
                file_path
            );
            Err(PathViolation)
        }
        Err(_) => Ok(None),
    }
}

/// Assert all content-derived facts for the post-check phase: file_content,
/// pattern checks, cargo-workspace scanner, missing-pattern checks, diff facts,
/// values facts, and TDD test-existence facts.  Logs the specific error message
/// to stderr on failure and returns `Err` — the caller maps that to
/// `process::exit(1)`.
pub(crate) struct PostContentInput<'a> {
    pub(crate) file_path: &'a str,
    pub(crate) content: &'a str,
    pub(crate) content_patterns: &'a [String],
    pub(crate) missing_patterns: &'a [String],
    pub(crate) rule_predicates: &'a HashSet<String>,
    pub(crate) registry: &'a crate::language_packs::PackRegistry,
}

pub(crate) async fn assert_post_content_facts(
    network: &phr::ReteNetwork,
    input: PostContentInput<'_>,
) -> Result<(), HookError> {
    let PostContentInput {
        file_path,
        content,
        content_patterns,
        missing_patterns,
        rule_predicates,
        registry,
    } = input;
    // Only assert the full content as a fact when small enough to keep
    // working-memory growth bounded. Pattern checks below still operate on
    // the in-memory slice and emit the targeted predicates.
    if content.len() <= MAX_FACT_CONTENT_BYTES {
        network
            .assert_fact(Fact {
                id: "file_content".to_string(),
                predicate: "file_content".to_string(),
                args: vec![content.to_string()],
                timestamp: 0,
                source: Some("hook".to_string()),
            })
            .await
            .map_err(|e| {
                eprintln!("phronesis: WARNING — failed to assert content fact: {}", e);
                HookError::from(e)
            })?;
    }

    check_content_patterns(network, file_path, content, content_patterns)
        .await
        .map_err(|e| {
            eprintln!("phronesis: WARNING — pattern check failed: {}", e);
            e
        })?;

    // Cargo-workspace scanner: applies to Bash command content as well as
    // file content. Has no file-extension gate, so it can't go through
    // DiffFacts::extract (which returns empty for unknown extensions).
    super::assert_cargo_workspace_facts(network, content).await;

    check_missing_patterns(network, content, missing_patterns)
        .await
        .map_err(|e| {
            eprintln!("phronesis: WARNING — missing-pattern check failed: {}", e);
            e
        })?;

    // For post-check, no `old`: treat every function/import in the resulting
    // file as "present" (added). Useful for rules that check the final state
    // (e.g., "every test file must have at least one `assert`").
    assert_diff_facts(network, file_path, None, content)
        .await
        .map_err(|e| {
            eprintln!("phronesis: WARNING — diff-fact assertion failed: {}", e);
            e
        })?;

    // Syntax-aware structural facts so post-phase rules using AST-derived
    // predicates (function_is_public, function_param_type, struct_derives,
    // function_throws, function_uses_force_unwrap, ...) can fire on the
    // final post-edit state.
    assert_values_facts(network, file_path, content, None)
        .await
        .map_err(|e| {
            eprintln!("phronesis: WARNING — values-fact assertion failed: {}", e);
            e
        })?;

    // Structural extraction (and its syntax/budget failures) runs only
    // when a loaded rule's predicates demand this file's structural pack
    // owner — not merely because the extension matches an installed or
    // built-in pack (see `PackRegistry::structural_facts_demanded`).
    let pack_demanded = if file_path.is_empty() {
        false
    } else {
        let root = security::project_root();
        let rel = phronesis_graph::mcp_support::repo_relative(&root, file_path)
            .unwrap_or_else(|| file_path.to_string());
        registry.structural_facts_demanded(&rel, rule_predicates)
    };
    assert_language_pack_facts_with_registry(network, file_path, content, registry, pack_demanded)
        .await
        .map_err(|e| {
            eprintln!(
                "phronesis: WARNING — language-pack fact assertion failed: {}",
                e
            );
            e
        })?;

    let added = diff_extract::extract(file_path, None, content).functions_added;
    let project_root = security::project_root();
    assert_test_facts(network, &project_root, file_path, &added)
        .await
        .map_err(|e| {
            eprintln!("phronesis: WARNING — test-fact assertion failed: {}", e);
            e
        })?;

    Ok(())
}
