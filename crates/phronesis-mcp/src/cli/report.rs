//! Read-only reports: metrics, stats, confidence, signals, journey, audit, trend.

use std::path::{Path, PathBuf};

#[derive(clap::Subcommand)]
pub(super) enum SignalAction {
    /// Parse and journal output saved from a handled command.
    Ingest {
        #[arg(long)]
        command: String,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        exit: Option<i32>,
    },
}

/// Resolve a `--since` window to an absolute unix-seconds cutoff, sharing
/// `stats::parse_since` so `phr-mcp stats --since` and `phr-mcp metrics
/// --since` accept exactly the same vocabulary.
#[cfg(feature = "metrics")]
fn metrics_cutoff(since: Option<String>) -> Option<u64> {
    let raw = since.as_deref()?;
    let Some(window) = phronesis_mcp::stats::parse_since(raw) else {
        eprintln!(
            "phronesis: unrecognized --since `{}`, considering all time",
            raw
        );
        return None;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(now.saturating_sub(window))
}

/// Print or serve Prometheus metrics.
#[cfg(feature = "metrics")]
pub(super) async fn handle_metrics(
    listen: Option<String>,
    since: Option<String>,
    max_rule_series: usize,
    out: Option<String>,
) -> anyhow::Result<()> {
    use phronesis_metrics::families::Options;
    use phronesis_metrics::serve::ServeConfig;

    let root = phronesis_mcp::security::project_root();
    let options = Options {
        max_rule_series,
        since: metrics_cutoff(since),
        now: 0,
    };

    let Some(addr) = listen else {
        let text = phronesis_metrics::scrape(&root, &options, None)?;
        match out {
            // Temp + rename: the textfile collector polls this path on its own
            // schedule and must never observe a half-written scrape.
            Some(path) => {
                let path = std::path::PathBuf::from(path);
                let tmp = path.with_extension("prom.tmp");
                tokio::fs::write(&tmp, &text).await?;
                tokio::fs::rename(&tmp, &path).await?;
            }
            None => print!("{text}"),
        }
        return Ok(());
    };

    let addr: std::net::SocketAddr = addr
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid --listen address `{addr}`: {e}"))?;
    let mut cfg = ServeConfig::new(addr, root);
    cfg.options = options;
    let (listener, bound) = phronesis_metrics::serve::bind(&cfg).await?;
    eprintln!("phronesis: serving metrics on http://{bound}/metrics");
    phronesis_metrics::serve::serve_on(listener, cfg, None).await?;
    Ok(())
}

/// Report that this build has no Prometheus support.
#[cfg(not(feature = "metrics"))]
pub(super) async fn handle_metrics(
    _listen: Option<String>,
    _since: Option<String>,
    _max_rule_series: usize,
    _out: Option<String>,
) -> anyhow::Result<()> {
    anyhow::bail!(
        "this phr-mcp was built without Prometheus support (the `metrics` \
         feature, on by default); rebuild with `cargo install phronesis-mcp`"
    )
}

/// Print the per-rule activity summary.
pub(super) fn handle_stats(
    since: Option<String>,
    rule: Option<String>,
    json: bool,
    kalpa: Option<String>,
) -> anyhow::Result<()> {
    use phronesis_mcp::action_log::{self, ReadOpts};
    use phronesis_mcp::stats::{
        LifecycleOpts, StatsOpts, aggregate, aggregate_lifecycle, parse_since,
        render_json_with_lifecycle, render_lifecycle, render_table_with_lifecycle, retention_line,
    };

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let since_secs = match since.as_deref() {
        None => None,
        Some(raw) => match parse_since(raw) {
            Some(secs) => Some(secs),
            None => {
                eprintln!(
                    "phronesis: unrecognized --since `{}`, showing all time",
                    raw
                );
                None
            }
        },
    };

    let root = phronesis_mcp::security::project_root();
    let path = action_log::default_path(&root);
    let opts_log = ReadOpts {
        kind: Some("hook".to_string()),
        ..ReadOpts::default()
    };
    let entries = action_log::read_recent(&path, &opts_log).unwrap_or_default();

    let values_opts = StatsOpts {
        since_secs,
        rule_filter: rule,
        now_secs: now,
    };
    let values = aggregate(&entries, &values_opts);

    // Unfiltered: `aggregate_lifecycle` needs the `pre_check` / `post_check`
    // entries for the governed count and ignores everything else itself.
    let life_entries = action_log::read_recent(&path, &ReadOpts::default()).unwrap_or_default();
    let life = aggregate_lifecycle(
        &life_entries,
        &LifecycleOpts {
            since_secs,
            kalpa,
            now_secs: now,
        },
    );

    if json {
        println!("{}", render_json_with_lifecycle(&values, Some(&life)));
        return Ok(());
    }
    print!("{}", render_table_with_lifecycle(&values, &life));
    println!();
    if let Some(header) = phronesis_mcp::lifecycle::kalpa_cli::header_line(&root, now) {
        println!("{header}");
    }
    println!("lifecycle      {}", retention_line(life.oldest_entry_ts));
    print!("{}", render_lifecycle(&life));
    Ok(())
}

/// Print the confidence band for a work unit.
pub(super) fn handle_confidence(subject: Option<String>, json: bool) -> anyhow::Result<()> {
    let root = phronesis_mcp::security::project_root();
    match phronesis_mcp::outcomes::report(&root, subject.as_deref()) {
        Some(r) => {
            if json {
                let out = serde_json::json!({
                    "subject": r.subject,
                    "band": r.band.as_str(),
                    "signals": r.signals,
                });
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                let signals = if r.signals.is_empty() {
                    "(none)".to_string()
                } else {
                    r.signals.join(", ")
                };
                println!("subject:    {}", r.subject);
                println!("confidence: {}", r.band.as_str());
                println!("signals:    {signals}");
            }
        }
        None => {
            if json {
                println!("{}", serde_json::json!({ "subject": null }));
            } else {
                println!(
                    "No open work unit. Run a build/test under the hook first, or record one with `phr-mcp signal tests pass`."
                );
            }
        }
    }
    Ok(())
}

/// Record a bare confidence signal.
pub(super) fn handle_signal(name: &str, passed: bool) -> anyhow::Result<()> {
    let root = phronesis_mcp::security::project_root();
    let subject = phronesis_mcp::outcomes::record_signal(&root, name, passed)?;
    let outcome = if passed { "pass" } else { "fail" };
    println!("recorded {name}: {outcome} for subject {subject}");
    Ok(())
}

/// Parse and journal saved command output.
pub(super) fn handle_signal_ingest(
    command: &str,
    output: &Path,
    exit: Option<i32>,
) -> anyhow::Result<()> {
    let root = phronesis_mcp::security::project_root();
    let text = phronesis_mcp::security::read_file_capped(output)?;
    let (subject, tags) = phronesis_mcp::outcomes::record_from_output(&root, command, &text, exit)?;
    println!("recorded for subject {subject}: {}", tags.join(" "));
    Ok(())
}

/// List active toolchain definitions.
pub(super) fn handle_toolchains(json: bool) -> anyhow::Result<()> {
    let root = phronesis_mcp::security::project_root();
    let defs = phronesis_mcp::outcomes::toolchain::registry(&root);
    if json {
        let items: Vec<serde_json::Value> = defs
            .iter()
            .map(|d| {
                let mut v = serde_json::to_value(&d.def).unwrap_or_default();
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("source".to_string(), d.source.as_str().into());
                }
                v
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }
    if defs.is_empty() {
        println!("no toolchain definitions active");
        return Ok(());
    }
    println!("{:<12} {:<10} {:<40} SIGNALS", "ID", "SOURCE", "MATCHES");
    for d in &defs {
        let mut signals = vec!["exit"];
        if !d.def.compile_fail.is_empty() {
            signals.push("compile-fail");
        }
        if d.def.test_summary.is_some() {
            signals.push("summary");
        }
        if d.def.per_test.is_some() {
            signals.push("per-test");
        }
        println!(
            "{:<12} {:<10} {:<40} {}",
            d.def.id,
            d.source.as_str(),
            d.def.matches,
            signals.join("+")
        );
    }
    Ok(())
}

/// Render journey facts or lifecycle records.
pub(super) async fn handle_journey(
    json: bool,
    explain: Option<String>,
    lifecycle: bool,
    corrections: bool,
) -> anyhow::Result<()> {
    use phronesis_mcp::journey_cli;
    let root = phronesis_mcp::security::project_root();
    if corrections {
        let found = journey_cli::corrections(&root);
        if json {
            println!("{}", serde_json::to_string_pretty(&found.rows)?);
        } else {
            print!("{}", journey_cli::render_corrections(&found));
        }
        return Ok(());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Single source of truth for the sid — read-or-create at
    // `.phronesis/journey/session` (see `journey::current_sid`).
    let sid = phronesis_mcp::journey::current_sid(&root);

    let header = phronesis_mcp::lifecycle::kalpa_cli::header_line(&root, now);
    let rows_life = journey_cli::lifecycle_rows(&root, 50).unwrap_or_default();

    if lifecycle {
        if json {
            match journey_cli::render_lifecycle_json(&rows_life) {
                Ok(s) => println!("{s}"),
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
        } else {
            if let Some(h) = &header {
                println!("{h}");
            }
            print!("{}", journey_cli::render_lifecycle_table(&rows_life));
        }
        return Ok(());
    }

    let rows = match journey_cli::compute(&root, explain.as_deref(), now, &sid).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    };
    if json {
        match journey_cli::render_json(&rows) {
            Ok(s) => println!("{}", s),
            Err(e) => {
                eprintln!("error: {}", e);
                std::process::exit(1);
            }
        }
    } else {
        if let Some(h) = &header {
            println!("{h}");
        }
        print!("{}", journey_cli::render_table(&rows));
        if !rows_life.is_empty() {
            println!();
            print!("{}", journey_cli::render_lifecycle_table(&rows_life));
        }
    }
    Ok(())
}

/// Run the whole-tree audit.
pub(super) async fn handle_audit(
    rule: Option<String>,
    path: Option<PathBuf>,
    json: bool,
    fail_on: Option<String>,
) -> anyhow::Result<()> {
    use phronesis_mcp::audit::{AuditOpts, Level, render_json, render_table, run};
    use phronesis_mcp::rules_file::{self, RulesFile};

    let project_root = phronesis_mcp::security::project_root();

    let rules = {
        match phronesis_mcp::rule_layers::resolve(&project_root) {
            Ok(resolved) => RulesFile {
                rules: resolved.rules,
            },
            // Fail closed: a rules file the hooks refuse to load must not
            // produce a clean (exit 0) audit, or `--fail-on block` in CI
            // would pass on a file that governs nothing.
            Err(e) => anyhow::bail!("cannot read rules file: {}", e),
        }
    };
    if rules.rules.is_empty() {
        eprintln!("phronesis: no rules configured; run `phr-mcp init` first");
        return Ok(());
    }

    let (report, empty_diag, script_diags) = {
        // Convert Option<PathBuf> → Option<&str> at the call site so we can
        // use the shared `resolve_scan_root` (which takes `Option<&str>`).
        // CLI paths come from clap and are always valid UTF-8; `to_str()`
        // failing would mean a non-UTF8 path, which would fall back to
        // project_root — the same behavior as the old `unwrap_or_else`.
        let path_str = path.as_ref().and_then(|p| p.to_str());
        let scan_root = phronesis_mcp::audit::resolve_scan_root(path_str, &project_root);
        let opts = AuditOpts {
            project_root: project_root.clone(),
            scan_root,
            rule_filter: rule.clone(),
        };
        let mut report = run(&rules, &opts);
        if !report.incomplete.is_empty() {
            anyhow::bail!("audit incomplete: {}", report.incomplete.join("; "));
        }
        // Structural rules join relations across the whole repository, so the
        // file-scan loop above skips them. Evaluate them against the graph and
        // fold the findings in.
        {
            let engine_rules: Vec<phr::Rule> = rules
                .rules
                .iter()
                .filter(|r| r.audit == Some(true))
                .map(|r| rules_file::rule_from_disk(r).0)
                .collect();
            let hits =
                phronesis_mcp::graph::audit::audit_graph_rules(&project_root, &engine_rules).await;
            let scope = phronesis_mcp::audit::graph_scope_prefix(&project_root, &opts.scan_root);
            phronesis_mcp::audit::merge_graph_hits(
                &mut report,
                &hits,
                rule.as_deref(),
                scope.as_deref(),
            );
        }
        let report = report;
        let empty_diag = phronesis_mcp::audit::empty_result_diagnostic(
            &report,
            &rules,
            rule.as_deref(),
            &opts.scan_root,
        );
        let script_diags = phronesis_mcp::audit::script_diagnostics(&rules, rule.as_deref());
        (report, empty_diag, script_diags)
    };

    // Write a snapshot entry so `phr-mcp trend` can read it.
    // Shared helper keeps field names byte-identical to the MCP writer.
    {
        use phronesis_mcp::action_log::{self, LogEntry};
        let entry = phronesis_mcp::audit::audit_snapshot_entry(
            LogEntry::new("mcp", "audit_codebase"),
            &report,
        );
        let log_path = action_log::default_path(&project_root);
        let _ = action_log::append(&log_path, &entry);
    }
    if json {
        println!("{}", render_json(&report));
        if let Some(msg) = &empty_diag {
            eprintln!("{}", msg);
        }
    } else if let Some(msg) = &empty_diag {
        eprintln!("{}", msg);
    } else {
        print!("{}", render_table(&report, rule.is_some()));
    }
    for diagnostic in &script_diags {
        eprintln!("{diagnostic}");
    }

    // Exit code logic.
    let should_fail = match fail_on.as_deref() {
        Some("block") => report.per_rule.iter().any(|r| r.level == Level::Block),
        Some("warn") => {
            report.per_rule.iter().any(|r| r.level == Level::Block)
                || report.per_rule.iter().any(|r| r.level == Level::Warn)
        }
        Some(other) => {
            eprintln!(
                "phronesis: unrecognized --fail-on `{}` (expected `block` or `warn`)",
                other
            );
            false
        }
        None => false,
    };
    if should_fail {
        std::process::exit(1);
    }
    Ok(())
}

/// Print debt over time.
pub(super) fn handle_trend(
    last: Option<u32>,
    since: Option<String>,
    rule: Option<String>,
    json: bool,
) -> anyhow::Result<()> {
    use phronesis_mcp::action_log::{self, ReadOpts};
    use phronesis_mcp::audit::{TrendOpts, compute_trend, render_trend_json, render_trend_table};
    use phronesis_mcp::stats::parse_since;

    let path = action_log::default_path(&phronesis_mcp::security::project_root());
    let opts_log = ReadOpts {
        event: Some("audit_codebase".to_string()),
        ..ReadOpts::default()
    };
    let entries = action_log::read_recent(&path, &opts_log).unwrap_or_default();

    let since_secs = since.as_deref().and_then(parse_since);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let opts = TrendOpts {
        last: last.map(|n| n as usize).or(Some(5)),
        since_secs,
        rule_filter: rule,
        now_secs,
    };
    let trend = compute_trend(&entries, &opts);

    if json {
        println!("{}", render_trend_json(&trend));
    } else {
        print!("{}", render_trend_table(&trend));
    }
    Ok(())
}
