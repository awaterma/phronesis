//! The `phr-mcp` command line. [`args`] declares the clap surface, this
//! module dispatches it, and the sibling modules hold one domain each. No
//! sibling imports this module, so the tree stays acyclic.

mod args;
mod chronology;
mod context;
mod coverage;
mod coverage_args;
mod decision;
mod drift;
mod graph;
mod hooks;
mod migrate;
mod ops;
mod report;

use clap::Parser;
use phronesis_mcp::{hook, scrub_payload};

use args::{Cli, Command, LogCmd, SealCmd};
use chronology::handle_chronology;
use context::handle_context;
use coverage::handle_coverage;
use decision::handle_decision;
use drift::{handle_claude_md_drift, handle_drift, handle_memory_drift, handle_wiki_drift};
use graph::handle_graph;
use hooks::{handle_interaction_context, handle_serve, handle_session_context};
use migrate::{
    handle_catalogue, handle_migrate_durable, handle_migrate_extracted_rules, handle_migrate_rules,
};
use ops::{
    InitCtx, handle_clean, handle_doctor, handle_init, handle_install, handle_pack,
    handle_provision, handle_state, handle_uninstall,
};
use report::{
    SignalAction, handle_audit, handle_confidence, handle_journey, handle_metrics, handle_signal,
    handle_signal_ingest, handle_stats, handle_toolchains, handle_trend,
};

/// Parse the command line and dispatch to the selected subcommand.
pub(super) async fn run() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Command::Serve);
    enter_seal(&command);

    match command {
        Command::Serve => handle_serve().await,
        Command::PreCheck => hook::run_pre_check().await,
        Command::PostCheck => hook::run_post_check().await,
        Command::SessionContext => handle_session_context().await,
        Command::InteractionContext { last } => handle_interaction_context(last).await,
        Command::Metrics {
            listen,
            since,
            max_rule_series,
            out,
        } => handle_metrics(listen, since, max_rule_series, out).await,
        Command::Stats {
            since,
            rule,
            json,
            kalpa,
        } => handle_stats(since, rule, json, kalpa),
        Command::Confidence { subject, json } => handle_confidence(subject, json),
        Command::Signal {
            action:
                Some(SignalAction::Ingest {
                    command,
                    output,
                    exit,
                }),
            ..
        } => handle_signal_ingest(&command, &output, exit),
        Command::Signal {
            action: None,
            name: Some(name),
            outcome: Some(outcome),
        } => handle_signal(&name, outcome == "pass"),
        Command::Signal { .. } => anyhow::bail!(
            "usage: phr-mcp signal <compile|tests> <pass|fail> or signal ingest --command <cmd> --output <file> [--exit N]"
        ),
        Command::Toolchains { json } => handle_toolchains(json),
        Command::Coverage { cmd } => handle_coverage(cmd),
        Command::Doctor {
            path,
            host,
            probe,
            json,
        } => handle_doctor(path, host, probe, json),
        Command::Journey {
            json,
            explain,
            lifecycle,
            corrections,
        } => handle_journey(json, explain, lifecycle, corrections).await,
        Command::Audit {
            rule,
            path,
            json,
            fail_on,
        } => handle_audit(rule, path, json, fail_on).await,
        Command::Trend {
            last,
            since,
            rule,
            json,
        } => handle_trend(last, since, rule, json),
        Command::ClaudeMdDrift { path, json } => handle_claude_md_drift(path, json),
        Command::Drift(args) => handle_drift(args),
        Command::MigrateDurable { path, dry_run } => handle_migrate_durable(path, dry_run),
        Command::MigrateRules {
            path,
            dry_run,
            check,
        } => handle_migrate_rules(path, dry_run, check),
        Command::MigrateExtractedRules { path, dry_run } => {
            handle_migrate_extracted_rules(path, dry_run)
        }
        Command::Catalogue { out } => handle_catalogue(out),
        Command::MemoryDrift {
            path,
            memory_dir,
            json,
            suggest,
        } => handle_memory_drift(path, memory_dir, json, suggest),
        Command::WikiDrift {
            path,
            wiki_dir,
            json,
            suggest,
        } => handle_wiki_drift(path, wiki_dir, json, suggest),
        Command::Decision { cmd } => handle_decision(cmd),
        Command::Context { cmd } => handle_context(cmd).await,
        Command::Graph { cmd } => match handle_graph(cmd)? {
            0 => Ok(()),
            code => std::process::exit(code),
        },
        Command::Pack { cmd } => handle_pack(cmd),
        Command::State { path, json } => handle_state(path, json),
        Command::Clean { cache, path } => handle_clean(cache, path),
        Command::Provision { path, dry_run } => handle_provision(path, dry_run),
        Command::Init {
            path,
            packs,
            language,
            force,
            dry_run,
            rules_only,
            hooks_only,
            test_first,
        } => handle_init(InitCtx {
            path,
            packs,
            language,
            force,
            dry_run,
            rules_only,
            hooks_only,
            test_first,
        }),
        Command::Install { dry_run } => handle_install(dry_run),
        Command::Uninstall { dry_run } => handle_uninstall(dry_run),
        Command::ScrubPayload {
            path,
            write,
            home,
            project_root,
        } => scrub_payload::run(&path, write, home, project_root),
        Command::CodexHook { event } => phronesis_mcp::codex_hook::run(&event).await,
        Command::ClaudeHook { event } => phronesis_mcp::claude_hook::run(&event).await,
        Command::Chronology { cmd } => handle_chronology(cmd),
        Command::Seal { cmd } => {
            let root = phronesis_mcp::security::project_root();
            let result = match cmd {
                SealCmd::Status => phronesis_mcp::seal::status(&root),
                SealCmd::Reset => phronesis_mcp::seal::reset(&root).map(|()| 0),
            };
            match result {
                Ok(0) => Ok(()),
                Ok(code) => std::process::exit(code),
                Err(e) => anyhow::bail!(e),
            }
        }
        Command::Log { cmd } => {
            let root = phronesis_mcp::security::project_root();
            let log_path = phronesis_mcp::action_log::default_path(&root);
            let result: Result<i32, String> = match cmd {
                LogCmd::Status => phronesis_mcp::git_log::status(&root).map_err(|e| e.to_string()),
                LogCmd::Verify { remote: None } => {
                    phronesis_mcp::git_log::run_verify(&root, &log_path).map_err(|e| e.to_string())
                }
                LogCmd::Verify {
                    remote: Some(remote),
                } => phronesis_mcp::git_log_remote::run_verify_remote(&root, &remote)
                    .map_err(|e| e.to_string()),
                LogCmd::Push { remote } => phronesis_mcp::git_log_remote::run_push(&root, &remote)
                    .map_err(|e| e.to_string()),
            };
            match result {
                Ok(0) => Ok(()),
                Ok(code) => std::process::exit(code),
                Err(e) => anyhow::bail!(e),
            }
        }
        Command::Kalpa { cmd } => {
            let root = phronesis_mcp::security::project_root();
            let cmd =
                cmd.unwrap_or(phronesis_mcp::lifecycle::kalpa_cli::KalpaCmd::Show { name: None });
            let out = phronesis_mcp::lifecycle::kalpa_cli::run(&root, cmd)?;
            println!("{out}");
            Ok(())
        }
        Command::Unit { cmd } => {
            let root = phronesis_mcp::security::project_root();
            let out = phronesis_mcp::lifecycle::unit_cli::run(&root, cmd)?;
            println!("{out}");
            Ok(())
        }
    }
}

/// Short-lived commands that write runtime state hold the runtime-state seal
/// for their whole run (a no-op unless the project opted in; `crate::seal`).
/// Others that write it — the MCP server, `audit` — seal each write instead.
fn enter_seal(command: &Command) {
    if !matches!(
        command,
        Command::PreCheck
            | Command::PostCheck
            | Command::ClaudeHook { .. }
            | Command::CodexHook { .. }
            | Command::SessionContext
            | Command::InteractionContext { .. }
            | Command::Kalpa { .. }
            | Command::Unit { .. }
            | Command::Signal { .. }
            | Command::Context { .. }
    ) {
        return;
    }
    let root = phronesis_mcp::security::project_root();
    if phronesis_mcp::security::is_governed(&root)
        && let Err(e) = phronesis_mcp::seal::enter(&root)
    {
        eprintln!("phronesis: WARNING — {e}");
    }
}
