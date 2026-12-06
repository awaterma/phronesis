use std::collections::HashSet;
use std::process;

use phr::{Fact, ReteNetwork};

use crate::hook_facts::{
    assert_coverage_facts, assert_diff_facts, assert_language_pack_facts_with_registry,
    assert_properties_facts, assert_test_facts, assert_values_facts, check_bash_command_patterns,
    check_content_patterns, collect_bash_command_patterns, collect_content_patterns,
    collect_rule_predicates,
};
use crate::security;

use super::{HookError, HookPayload};

/// PreToolUse hook: validate proposed changes before they happen.
/// Exit 0 = allow, exit 2 = block.
///
/// Fails closed (exit 2) when:
/// - stdin payload exceeds the size cap
/// - governance discovery cannot rule out a governed root (e.g., permission
///   denied on `.phronesis/`, its `packs/` dir, a worktree `.git` pointer or
///   main checkout, or a non-traversable ancestor) — reported on stderr only
///   since `.phronesis/` itself cannot be reached for `log.jsonl`
/// - `.phronesis/rules.json` exists but is malformed
/// - rule loading, fact assertion, or rule firing fails
pub async fn run_pre_check() -> anyhow::Result<()> {
    let payload = match super::read_payload("pre") {
        Ok(p) => p,
        Err(e) => {
            let message = format!("invalid hook payload: {e}");
            eprintln!("phronesis: BLOCKED — {message}");
            // Logged only under a governed root: an ungoverned one must not
            // grow a stray `.phronesis/` just to record this.
            if security::is_governed(&security::project_root()) {
                super::log_fail_closed("", "", "payload", &message);
            }
            process::exit(2);
        }
    };

    // Discover governance in one pass (#184): an ungoverned root allows without
    // touching disk (lifecycle/journal writes would create a stray
    // `<cwd>/.phronesis/`), while a probe error fails closed on stderr (nothing
    // can be logged when `.phronesis/` itself is unreachable).
    let root = match security::discover_project_root() {
        security::GovernanceDiscovery::Governed(root) => root,
        security::GovernanceDiscovery::Ungoverned(_) => super::exit_ok(),
        security::GovernanceDiscovery::ProbeError(reason) => {
            eprintln!("phronesis: BLOCKED — {reason}");
            process::exit(2);
        }
    };
    // Take the runtime-state seal before the first write below; the verdict
    // is acted on once the tool and scope are known.
    let sealed = crate::seal::enter(&root);
    let inflight_key = super::lifecycle_wiring::pre_push_inflight(&root, &payload);
    if payload.tool_name.as_deref() == Some("invoke_agent") {
        super::lifecycle_wiring::gemini_subagent_start(&root, &payload);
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

    // Diff-anchored governance (opt-in via .phronesis/scope.json). The pin is
    // checked before rules load: an emptied rules file must not switch the
    // check off along with every rule.
    let scope = match crate::change_set::load_scope(&root) {
        Ok(scope) => scope,
        Err(message) => {
            eprintln!("phronesis: BLOCKED — {message}");
            fail_closed_exit(&root, &inflight_key, &payload, "scope", &message);
        }
    };
    if let Some(scope) = &scope {
        // Sealed runtime state is checked first: the pins below live in
        // change-set.json, which the seal covers.
        if scope.seal_state() {
            let problem = match &sealed {
                Ok(Some(tampered)) if !tampered.is_empty() => {
                    Some(crate::seal::tamper_message(tampered))
                }
                Ok(_) => None,
                Err(message) => Some(message.clone()),
            };
            if let Some(message) = problem {
                eprintln!("phronesis: BLOCKED — {message}");
                fail_closed_exit(&root, &inflight_key, &payload, "runtime_state", &message);
            }
        }
        let pinned = crate::change_set::pinned_changes(&root, scope);
        if !pinned.is_empty() {
            let message = format!(
                "pinned governance files changed outside Phronesis: {}. A human must review them and re-pin (delete .phronesis/change-set.json, then run `phr-mcp seal reset` if runtime state is sealed) before any tool call is allowed",
                pinned.join(", ")
            );
            eprintln!("phronesis: BLOCKED — {message}");
            fail_closed_exit(
                &root,
                &inflight_key,
                &payload,
                "governance_pinned",
                &message,
            );
        }
    }

    let (rules, override_facts, registry, content_patterns, bash_command_patterns, rule_predicates) = {
        let loaded = match super::load_rules("pre", &super::extract_file_path(&payload)) {
            Ok(Some(r)) => r,
            Ok(None) => super::exit_ok(),
            Err(e) => {
                let file_path = super::extract_file_path(&payload);
                if is_file_edit(&tool_name)
                    && crate::rule_layers::is_repair_target(&root, &e.failing_file, &file_path)
                {
                    // The one edit a load error must not block: without it an
                    // agent can never repair the file. Allowed with a warning
                    // so the error stays in front of the agent.
                    eprintln!(
                        "phronesis: WARNING — allowing this edit because it targets the rules file that failed to load; every other tool call stays blocked until it loads. {e}"
                    );
                    super::log_hook_event(&super::LogEventInput {
                        phase: "pre",
                        tool_name: &tool_name,
                        file_path: &file_path,
                        exit: 1,
                        command_exit: None,
                        consequences: &[],
                        subject: None,
                    });
                    process::exit(1);
                }
                let command = super::extract_new_content(&payload, &tool_name).unwrap_or_default();
                if e.pack_failure
                    && is_shell(&tool_name)
                    && crate::language_packs::repair::is_pack_repair_command(&command, &root)
                {
                    // An installed pack cannot be edited back into shape;
                    // its repair is the pack CLI. Allowed with a warning,
                    // like the rules-file repair edit above.
                    eprintln!(
                        "phronesis: WARNING — {}. {e}",
                        crate::language_packs::repair::exception_message()
                    );
                    super::log_hook_event(&super::LogEventInput {
                        phase: "pre",
                        tool_name: &tool_name,
                        file_path: &file_path,
                        exit: 1,
                        command_exit: None,
                        consequences: &[],
                        subject: None,
                    });
                    process::exit(1);
                }
                eprintln!("phronesis: BLOCKED — {}", e);
                fail_closed_exit(&root, &inflight_key, &payload, "load_rules", &e.to_string());
            }
        };
        let rules = loaded.rules;
        let cp = collect_content_patterns(&rules);
        let bcp = collect_bash_command_patterns(&rules);
        let rp = collect_rule_predicates(&rules);
        (rules, loaded.override_facts, loaded.registry, cp, bcp, rp)
    };

    // Populated only when the structural graph has drifted; these rules'
    // violations are demoted to warnings before the exit decision.
    let mut stale_graph_rules: std::collections::BTreeSet<phr::RuleId> =
        std::collections::BTreeSet::new();

    let (new_content, file_path) = (
        super::extract_new_content(&payload, &tool_name),
        super::extract_file_path(&payload),
    );

    let network = {
        let net = match super::build_rule_network(super::RuleNetworkInput {
            rules: &rules,
            override_facts: &override_facts,
            file_path: &file_path,
            tool_name: &tool_name,
            phase: "pre",
            project_root: &root,
        })
        .await
        {
            Ok(net) => net,
            Err(e) => {
                eprintln!("phronesis: BLOCKED — {e}");
                fail_closed_exit(
                    &root,
                    &inflight_key,
                    &payload,
                    "build_network",
                    &e.to_string(),
                );
            }
        };
        super::assert_pack_marker_facts(&net, &security::project_root()).await;
        super::assert_confidence_signals(&net).await;
        // Structural graph facts. Costs nothing unless a loaded rule names a
        // graph relation. Only facts about the code are asserted; whether the
        // graph is trustworthy is machinery health, handled below.
        {
            let root = security::project_root();
            let edited = (!file_path.is_empty()).then_some(file_path.as_str());
            let h = crate::graph::hydrate::hydrate(&root, &rules, edited);
            if !h.fresh && !h.facts.is_empty() {
                let cause = if h.outdated {
                    "was built by an older phronesis and names entities differently".to_string()
                } else if crate::graph::sync::graph_file_unverified(&h.drifted) {
                    "does not match its index (graph file missing, truncated, altered, or indexed by an older phronesis)".to_string()
                } else {
                    format!(
                        "is stale ({} file(s) changed outside the hook)",
                        h.drifted.len()
                    )
                };
                eprintln!(
                    "phronesis: NOTE — structural graph {cause}; structural rules will warn, not block. Run `phr-mcp graph rebuild`."
                );
                // Rules reading a drifted graph reason from evidence we can't
                // vouch for, so the harness declines to act on their verdicts.
                stale_graph_rules = h.graph_rules;
            }
            for (rule_id, symbols) in crate::graph::bindings::stale_rules(&root, h.verified_fresh) {
                eprintln!(
                    "phronesis: NOTE — rule `{rule_id}` names `{}`, which the code graph no longer defines; this rule will warn, not block. Review or retire it.",
                    symbols.join("`, `")
                );
                stale_graph_rules.insert(rule_id);
            }
            for fact in h.facts {
                if let Err(e) = net.assert_fact(fact).await {
                    eprintln!("phronesis: WARNING — graph fact rejected: {}", e);
                    break;
                }
            }
        }
        net
    };

    if let Some(content) = &new_content
        && let Err(e) = assert_pre_content_facts(
            &network,
            PreContentInput {
                payload: &payload,
                tool_name: &tool_name,
                content,
                file_path: &file_path,
                content_patterns: &content_patterns,
                bash_command_patterns: &bash_command_patterns,
                rule_predicates: &rule_predicates,
                registry: &registry,
            },
        )
        .await
    {
        fail_closed_exit(
            &root,
            &inflight_key,
            &payload,
            "content_facts",
            &e.to_string(),
        );
    }

    if let Some(scope) = &scope {
        let command = if is_shell(&tool_name) {
            new_content.clone().unwrap_or_default()
        } else {
            String::new()
        };
        let call = crate::change_set::PreCall {
            tool_name: &tool_name,
            file_path: &file_path,
            command: &command,
            phase: "pre",
        };
        if let Err(message) =
            crate::change_set::assert_pre_facts(&network, &root, scope, &call).await
        {
            eprintln!("phronesis: BLOCKED — {message}");
            fail_closed_exit(&root, &inflight_key, &payload, "change_set", &message);
        }
    }

    let provider_event = super::provider_event(&payload, &tool_name, &file_path, "pre");
    if let Err(error) = crate::predicate_provider::assert_facts(
        &network,
        &security::project_root(),
        &provider_event,
    )
    .await
    {
        eprintln!("phronesis: BLOCKED — {error}");
        fail_closed_exit(
            &root,
            &inflight_key,
            &payload,
            "predicate_provider",
            &error.to_string(),
        );
    }

    if let Err(e) = network.update_agenda().await {
        let message = format!("agenda update failed: {e}");
        eprintln!("phronesis: BLOCKED — {message}");
        fail_closed_exit(&root, &inflight_key, &payload, "update_agenda", &message);
    }
    let mut consequences = match network.fire_all_consequences() {
        Ok(c) => c,
        Err(e) => {
            let message = format!("rule execution failed: {e}");
            eprintln!("phronesis: BLOCKED — {message}");
            fail_closed_exit(&root, &inflight_key, &payload, "fire_rules", &message);
        }
    };
    crate::capsule::capture_for_hook(&security::project_root(), &consequences);
    super::report_unbound_at_fire(&consequences);

    // The open work unit, read once for all three exit paths below. Stamping it
    // on the log entry is what makes "which rules were evaluated for this work
    // item" a join rather than a guess (spec §"Work items", 2).
    let subject = crate::outcomes::subject::current(&security::project_root());
    // A drifted graph makes structural verdicts unreliable, so they warn
    // rather than block. The rules themselves are untouched — this is the
    // harness declining to enforce on evidence it cannot vouch for; the
    // exact stale ids drive demotion inside the shared classifier.
    let (logged, violations, warnings) = super::collect_logged(
        &mut consequences,
        &security::project_root(),
        &stale_graph_rules,
    );

    // Severity order: violations (block) > warnings (allow-with-message) > clean.
    if !violations.is_empty() {
        for v in &violations {
            eprintln!("phronesis: BLOCKED — {}", v);
        }
        // Surface any warnings alongside the block so the agent sees the
        // full picture, not just the first reason the edit was rejected.
        for w in &warnings {
            eprintln!("phronesis: WARNING — {}", w);
        }
        super::log_hook_event(&super::LogEventInput {
            phase: "pre",
            tool_name: &tool_name,
            file_path: &file_path,
            exit: 2,
            command_exit: None,
            consequences: &logged,
            subject: subject.as_deref(),
        });
        blocked_exit(
            &root,
            &inflight_key,
            payload.tool_name.as_deref().unwrap_or_default(),
        );
    }

    if !warnings.is_empty() {
        for w in &warnings {
            eprintln!("phronesis: WARNING — {}", w);
        }
        super::log_hook_event(&super::LogEventInput {
            phase: "pre",
            tool_name: &tool_name,
            file_path: &file_path,
            exit: 1,
            command_exit: None,
            consequences: &logged,
            subject: subject.as_deref(),
        });
        process::exit(1);
    }

    super::log_hook_event(&super::LogEventInput {
        phase: "pre",
        tool_name: &tool_name,
        file_path: &file_path,
        exit: 0,
        command_exit: None,
        consequences: &logged,
        subject: subject.as_deref(),
    });
    super::exit_ok();
}

/// Exit 2 after undoing what this pre-check pushed. A block means the tool never
/// ran, so the `inflight` entry must not survive to make the next prompt look
/// like a correction, and an `invoke_agent`'s `agents` entry must not survive to
/// be popped LIFO by the next real sub-agent stop.
/// File-writing tools (Claude Code and Gemini names). Bash is excluded: its
/// target cannot be known before it runs.
fn is_file_edit(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "Edit" | "Write" | "MultiEdit" | "replace" | "write_file"
    )
}

/// Shell tools (Claude Code and Gemini names).
fn is_shell(tool_name: &str) -> bool {
    matches!(tool_name, "Bash" | "run_shell_command")
}

fn blocked_exit(root: &std::path::Path, key: &str, tool_name: &str) -> ! {
    super::lifecycle_wiring::undo_blocked_pre(root, key, tool_name);
    process::exit(2)
}

/// Log a block the hook imposed because it could not evaluate (`stage` names
/// what failed), then exit 2 through [`blocked_exit`]. Every fail-closed exit
/// goes through here so none is missing from the audit trail.
fn fail_closed_exit(
    root: &std::path::Path,
    key: &str,
    payload: &HookPayload,
    stage: &'static str,
    message: &str,
) -> ! {
    let tool_name = payload.tool_name.as_deref().unwrap_or_default();
    super::log_fail_closed(
        tool_name,
        &super::extract_file_path(payload),
        stage,
        message,
    );
    blocked_exit(root, key, tool_name)
}

/// Assert all content-derived facts for the pre-check phase: new_content,
/// pattern checks, cargo-workspace scanner, diff facts, values facts, and
/// TDD test-existence facts.  Logs the specific error message to stderr on
/// failure and returns `Err` — the caller maps that to `process::exit(2)`.
struct PreContentInput<'a> {
    payload: &'a HookPayload,
    tool_name: &'a str,
    content: &'a str,
    file_path: &'a str,
    content_patterns: &'a [String],
    bash_command_patterns: &'a [crate::hook_facts::BashCommandPattern],
    rule_predicates: &'a HashSet<String>,
    registry: &'a crate::language_packs::PackRegistry,
}

async fn assert_pre_content_facts(
    network: &ReteNetwork,
    input: PreContentInput<'_>,
) -> Result<(), HookError> {
    let PreContentInput {
        payload,
        tool_name,
        content,
        file_path,
        content_patterns,
        bash_command_patterns,
        rule_predicates,
        registry,
    } = input;
    network
        .assert_fact(Fact {
            id: "new_content".to_string(),
            predicate: "new_content".to_string(),
            args: vec![content.to_string()],
            timestamp: 0,
            source: Some("hook".to_string()),
        })
        .await
        .map_err(|e| {
            eprintln!("phronesis: BLOCKED — failed to assert content fact: {}", e);
            HookError::from(e)
        })?;

    check_content_patterns(network, file_path, content, content_patterns)
        .await
        .map_err(|e| {
            eprintln!("phronesis: BLOCKED — pattern check failed: {}", e);
            e
        })?;

    // Command-content regexes apply only to command tools — file
    // content quoting the same text must not trip command rules.
    if matches!(tool_name, "Bash" | "run_shell_command") {
        check_bash_command_patterns(network, content, bash_command_patterns)
            .await
            .map_err(|e| {
                eprintln!("phronesis: BLOCKED — command pattern check failed: {}", e);
                e
            })?;
    }

    // Cargo-workspace scanner: applies to Bash command content as well as
    // file content. Has no file-extension gate, so it can't go through
    // DiffFacts::extract (which returns empty for unknown extensions).
    super::assert_cargo_workspace_facts(network, content).await;

    let old_content = super::extract_old_content(payload, tool_name);

    // Diff-aware structural facts (function_added/removed, import_added/removed).
    assert_diff_facts(network, file_path, old_content.as_deref(), content)
        .await
        .map_err(|e| {
            eprintln!("phronesis: BLOCKED — diff-fact assertion failed: {}", e);
            e
        })?;

    // Syntax-aware structural facts (function_returns_result_string, etc.)
    // At pre-check, the edit hasn't applied yet, so disk still holds the
    // prior content — read it for the delta filter on heavy-clone facts.
    // Resolve `file_path` against the project root so the read works
    // regardless of process cwd (matches the post-check path-resolution).
    // Capped at the hook read limit and decoded lossily; `Unmappable` (exists
    // but unreadable or over the cap) is kept distinct from `Missing`.
    let disk = if file_path.is_empty() {
        super::edit_images::DiskImage::Missing
    } else {
        super::edit_images::read_disk_image(file_path, &security::project_root())
    };

    assert_values_facts(network, file_path, content, disk.text())
        .await
        .map_err(|e| {
            eprintln!("phronesis: BLOCKED — values-fact assertion failed: {}", e);
            e
        })?;

    // Only pack-owned files need the whole edited image (pack facts come
    // from the full file, not the replacement fragment), and for those an
    // image that cannot be mapped fails closed. Every other file keeps the
    // pre-pack behaviour: the tool's content, with unreadable or oversized
    // files reported as whole-file regions rather than blocked.
    // Structural extraction (and its syntax/budget failures) runs only
    // when a loaded rule's predicates actually ask for this file's
    // structural pack owner (`pack_<id>_...`) — never merely because the
    // extension matches an installed or built-in pack.
    let pack_owned = if file_path.is_empty() {
        false
    } else {
        let root = security::project_root();
        let rel = crate::graph::hydrate::repo_relative(&root, file_path)
            .unwrap_or_else(|| file_path.to_string());
        registry.structural_facts_demanded(&rel, rule_predicates)
    };
    let pack_image = if !pack_owned {
        content.to_string()
    } else {
        let edited = super::edit_images::pre_edited(
            tool_name,
            payload
                .tool_input
                .as_ref()
                .unwrap_or(&serde_json::Value::Null),
            &disk,
            file_path,
            content,
        );
        if let Some(reason) = edited.unmapped {
            return Err(HookError::Engine(format!(
                "cannot map whole edited file for language pack: {reason}"
            )));
        }
        edited.new
    };
    assert_language_pack_facts_with_registry(network, file_path, &pack_image, registry, pack_owned)
        .await
        .map_err(|e| {
            eprintln!(
                "phronesis: BLOCKED — language-pack fact assertion failed: {}",
                e
            );
            e
        })?;

    // TDD support: for each newly-added function, assert test_exists_for / no_test_for.
    let added =
        crate::diff_extract::extract(file_path, old_content.as_deref(), content).functions_added;
    let project_root = security::project_root();
    assert_test_facts(network, &project_root, file_path, &added)
        .await
        .map_err(|e| {
            eprintln!("phronesis: BLOCKED — test-fact assertion failed: {}", e);
            e
        })?;

    // Coverage-evidence hydration: demand-gated, fail-open, opt-out via
    // PHRONESIS_NO_COVERAGE. Region mapping needs the WHOLE file on both
    // sides, not the payload's snippet: old = disk, new = disk with the edit
    // applied (see `edit_images`). Bash events hydrate revision/staleness
    // facts only.
    let edited = if file_path.is_empty() {
        Vec::new()
    } else {
        vec![super::edit_images::pre_edited(
            tool_name,
            payload
                .tool_input
                .as_ref()
                .unwrap_or(&serde_json::Value::Null),
            &disk,
            file_path,
            content,
        )]
    };
    assert_coverage_facts(network, &project_root, rule_predicates, &edited).await?;
    assert_properties_facts(network, &project_root, rule_predicates, &edited).await?;

    Ok(())
}
