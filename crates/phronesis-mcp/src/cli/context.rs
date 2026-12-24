//! `phr-mcp context`: durable-context inspection.

use std::path::PathBuf;

#[derive(clap::Subcommand, Debug)]
pub(super) enum ContextCmd {
    /// List rule-emitted capsules without leasing or changing delivery state.
    List {
        #[arg(long, default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Acknowledge a delivered next-interaction capsule.
    Acknowledge {
        id: String,
        #[arg(long)]
        lease_token: Option<String>,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Retract an emitted capsule (never a static capsule file).
    Retract {
        id: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Render and explain the configured context payload for one event.
    Inspect {
        #[arg(long, value_parser = ["interaction", "session"], default_value = "interaction")]
        event: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// List the compiled predicate allowlist for nudge capsules.
    Predicates {
        #[arg(long)]
        json: bool,
    },
    /// Summarize observed context payload cost and latency.
    Stats {
        #[arg(long)]
        since: Option<String>,
        #[arg(long, default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

/// Run one `context` subcommand.
pub(super) async fn handle_context(cmd: ContextCmd) -> anyhow::Result<()> {
    use phronesis_mcp::context;

    match cmd {
        ContextCmd::List { path, json } => {
            let root = tokio::fs::canonicalize(path).await?;
            let mut capsules = phronesis_mcp::capsule::read_snapshot(&root)?;
            capsules.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&serde_json::json!({"capsules": capsules}))?
                );
            } else {
                println!("ID\tLIFECYCLE\tPRIORITY\tEMITTED BY");
                for capsule in capsules {
                    println!(
                        "{}\t{}\t{}\t{}",
                        capsule.id, capsule.lifecycle, capsule.priority, capsule.emitted_by
                    );
                }
            }
        }
        ContextCmd::Acknowledge {
            id,
            lease_token,
            path,
        } => {
            let root = tokio::fs::canonicalize(path).await?;
            let removed = phronesis_mcp::capsule::transaction(&root, |storage| {
                let eligible = storage.get_capsule(&id).is_some_and(|capsule| {
                    capsule.lifecycle == phronesis_mcp::capsule::CapsuleLifecycle::NextInteraction
                        && lease_token
                            .as_deref()
                            .is_none_or(|token| capsule.lease_token.as_deref() == Some(token))
                });
                Ok(eligible.then(|| storage.retract(&id)).flatten().is_some())
            })?;
            let _ = phronesis_mcp::action_log::append(
                &phronesis_mcp::action_log::default_path(&root),
                &phronesis_mcp::action_log::LogEntry::new("cli", "acknowledge_emitted_capsule")
                    .with("id", id.clone())
                    .with("removed", removed),
            );
            println!(
                "{}",
                serde_json::json!({"success": true, "removed": removed, "id": id})
            );
        }
        ContextCmd::Retract { id, path } => {
            let root = tokio::fs::canonicalize(path).await?;
            let removed = phronesis_mcp::capsule::transaction(&root, |storage| {
                Ok(storage.retract(&id).is_some())
            })?;
            let _ = phronesis_mcp::action_log::append(
                &phronesis_mcp::action_log::default_path(&root),
                &phronesis_mcp::action_log::LogEntry::new("cli", "retract_emitted_capsule")
                    .with("id", id.clone())
                    .with("removed", removed),
            );
            println!(
                "{}",
                serde_json::json!({"success": true, "removed": removed, "id": id})
            );
        }
        ContextCmd::Predicates { json } => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({"predicates": context::capsule::ALLOWED_PREDICATES})
                );
            } else {
                for predicate in context::capsule::ALLOWED_PREDICATES {
                    println!("{predicate}");
                }
            }
        }
        // A dry run: `render` writes nothing, and `inspect` deliberately does
        // not call `context::emit`, so inspecting cannot contaminate the
        // observations it exists to explain.
        ContextCmd::Inspect { event, path, json } => {
            let root = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()?.join(path)
            };
            let kind = if event == "session" {
                context::ContextEvent::Session
            } else {
                context::ContextEvent::Interaction
            };
            match context::render::render(&root, kind, 5).await {
                None => {
                    // Not configured. Report that plainly rather than showing a
                    // packed body the project would never actually receive.
                    let reason = format!(
                        "no {} — this project has not been initialized with context support; the legacy renderer is in use",
                        context::config::CONTEXT_CONFIG_FILENAME
                    );
                    if json {
                        println!(
                            "{}",
                            serde_json::json!({
                                "event": event,
                                "config_status": {"state": "missing"},
                                "reason": reason,
                            })
                        );
                    } else {
                        println!("event:  {event}");
                        println!("config: {reason}");
                    }
                }
                Some(result) => {
                    let report = result.report();
                    if json {
                        println!("{}", serde_json::to_string(&report)?);
                    } else {
                        print!("{}", report.to_text());
                    }
                }
            }
        }
        ContextCmd::Stats { since, path, json } => {
            let root = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()?.join(path)
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            // An unparseable window must not silently widen to all-time —
            // that would report more data than the operator asked for and
            // look like a real answer.
            let cutoff = match since.as_deref() {
                None => None,
                Some(raw) => match phronesis_mcp::stats::parse_since(raw) {
                    Some(window) => Some(now.saturating_sub(window)),
                    None => anyhow::bail!(
                        "invalid --since `{raw}`; expected a duration like 30m, 7d, or 2w"
                    ),
                },
            };
            let stats = context::metrics::stats(&root, cutoff);
            if json {
                println!("{}", serde_json::to_string(&stats)?);
            } else {
                println!("Payloads:                 {}", stats.payloads);
                println!("Median bytes:             {}", stats.median_bytes);
                println!("Average bytes:            {}", stats.average_bytes);
                println!("p95 bytes:                {}", stats.p95_bytes);
                println!(
                    "Median estimated tokens:  {}",
                    stats.median_estimated_tokens
                );
                println!(
                    "Average estimated tokens: {}",
                    stats.average_estimated_tokens
                );
                println!("p95 estimated tokens:     {}", stats.p95_estimated_tokens);
                println!("Omissions:                {}", stats.omissions);
                for (kind, count) in &stats.omissions_by_kind {
                    println!("  {kind:<22}  {count}");
                }
                println!("Raw truncations:          {}", stats.raw_truncations);
                println!("Average latency (µs):     {}", stats.average_latency_micros);
                println!("p95 latency (µs):         {}", stats.p95_latency_micros);
                if !stats.capsule_selections.is_empty() {
                    println!("Capsule selections:");
                    for (id, count) in &stats.capsule_selections {
                        println!("  {id:<22}  {count}");
                    }
                }
            }
        }
    }
    Ok(())
}
