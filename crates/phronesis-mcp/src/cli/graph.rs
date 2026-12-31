//! `phr-mcp graph`: rebuild, query, status, ownership.

use std::path::PathBuf;

#[derive(clap::Subcommand, Debug)]
pub(super) enum GraphCmd {
    /// Rescan every tracked source file and rewrite the graph from scratch.
    Rebuild {
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit JSON instead of a human-readable summary.
        #[arg(long)]
        json: bool,
    },
    /// Query the graph by relation and positional arguments.
    ///
    /// `*` is a wildcard in any position; omitting the relation lists the
    /// vocabulary. A bare argument (no `*` or `?`) also matches a suffix of a
    /// fully qualified ID that starts right after a `:` (a `::` separator or
    /// a prefix such as `rust:`), so `fire_all_consequences` finds
    /// `rust:phronesis::network::ReteNetwork::fire_all_consequences`.
    ///
    /// Examples:
    ///   graph query                                     # what relations exist
    ///   graph query tested_by fire_all_consequences     # which tests cover it
    ///   graph query calls '*' fire_all_consequences     # who calls it
    ///   graph query imports '*' phronesis::wme          # what depends on wme
    ///   graph query no_direct_test                      # functions with no attributed direct test
    #[command(verbatim_doc_comment)]
    Query {
        /// Relation, then positional argument constraints. `*` matches any.
        #[arg(value_name = "RELATION [ARG...]")]
        pattern: Vec<String>,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Maximum rows to print. 0 means no limit.
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Report whether the graph still matches what is on disk.
    Status {
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit JSON instead of a human-readable summary.
        #[arg(long)]
        json: bool,
    },
    /// Report static and observed test evidence for one canonical function identity.
    Evidence {
        /// Exact canonical function identity, such as `rust:crate::module::function`.
        #[arg(value_name = "FUNCTION")]
        function: String,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit the versioned evidence report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Explain the indexed Rust ownership evidence for a function, grouped by
    /// function and site: source location, observed operation, structural
    /// relationships, evidence level and provider, type/MIR availability, and
    /// the limits of each claim.
    ///
    /// Opt-in via `[ownership.rust]` in `.phronesis/graph.toml`. An empty
    /// result means no indexed evidence matched — never that the code is
    /// clean.
    ///
    /// Examples:
    ///   graph ownership 'rust:mycrate::llm::Scheduler::acquire'
    ///   graph ownership 'rust:mycrate::llm::*'
    Ownership {
        /// Canonical function ID, a bare trailing name (`acquire`,
        /// `Scheduler::acquire`), or a glob over one. `*` matches any run of
        /// characters and `?` any single one, exactly as `graph query` does.
        #[arg(value_name = "FUNCTION")]
        function: String,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Maximum functions to render. 0 means no limit.
        #[arg(long, default_value_t = phronesis_mcp::graph::ownership::query::DEFAULT_FUNCTION_LIMIT)]
        limit: usize,
        /// Emit JSON instead of the grouped explanation.
        #[arg(long)]
        json: bool,
    },
}

/// Sort the per-file resolution map by unresolved (desc) then ambiguous (desc)
/// then file path (asc), returning the top `n` entries.
fn top_offenders(
    per_file: &std::collections::BTreeMap<String, (usize, usize)>,
    n: usize,
) -> Vec<(String, (usize, usize))> {
    let mut entries: Vec<_> = per_file.iter().map(|(k, v)| (k.clone(), *v)).collect();
    entries.sort_by(|a, b| {
        b.1.0
            .cmp(&a.1.0)
            .then_with(|| b.1.1.cmp(&a.1.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    entries.truncate(n);
    entries
}

/// Run one `graph` subcommand.
pub(super) fn handle_graph(cmd: GraphCmd) -> anyhow::Result<i32> {
    use phronesis_mcp::graph::sync;

    match cmd {
        GraphCmd::Rebuild { path, json } => {
            let out = sync::rebuild(&path)?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "base_edges": out.base,
                        "derived_edges": out.derived,
                        "skipped_items": out.skipped,
                        "migrated_rules": out.migrated_rules,
                        "unresolved_calls": out.unresolved_calls,
                        "ambiguous_calls": out.ambiguous_calls,
                        "per_file_resolution": out.per_file_resolution,
                        "diagnostics": out.diagnostics,
                    })
                );
            } else {
                println!(
                    "Rebuilt graph: {} base edges, {} derived, {} items skipped, {} rules migrated.",
                    out.base, out.derived, out.skipped, out.migrated_rules
                );
                println!(
                    "Resolution: {} calls unresolved, {} ambiguous (dropped, not guessed).",
                    out.unresolved_calls, out.ambiguous_calls
                );
                // Compact top-3 offenders by unresolved then ambiguous.
                let top = top_offenders(&out.per_file_resolution, 3);
                if !top.is_empty() {
                    println!("Top files by unresolved/ambiguous:");
                    for (file, (u, a)) in &top {
                        println!("  {file}: {u} unresolved, {a} ambiguous");
                    }
                }
                // Analysis the run did not perform (spec §8.2). Printed only
                // when a provider actually ran, so the ordinary rebuild line
                // is unchanged for every project that has not opted in.
                for diagnostic in &out.diagnostics {
                    println!("  limitation: {diagnostic}");
                }
            }
            Ok(0)
        }
        GraphCmd::Query {
            pattern,
            path,
            limit,
            json,
        } => {
            use phronesis_mcp::graph::{query as q, store};
            let edges = store::load(&store::graph_path(&path))?;
            if edges.is_empty() {
                eprintln!(
                    "phronesis: no graph at {}. Run `phr-mcp graph rebuild` first.",
                    store::graph_path(&path).display()
                );
                return Ok(0);
            }
            // No pattern is a discovery request, not an empty result set.
            if pattern.is_empty() {
                let summary = q::relation_summary(&edges);
                if json {
                    println!(
                        "{}",
                        serde_json::json!({ "relations": summary
                        .iter()
                        .map(|(r, n)| serde_json::json!({"relation": r, "edges": n}))
                        .collect::<Vec<_>>() })
                    );
                } else {
                    println!("{:<18} {:>7}", "Relation", "Edges");
                    for (r, n) in &summary {
                        println!("{r:<18} {n:>7}");
                    }
                    println!("\nQuery with: phr-mcp graph query <relation> [arg...]  ('*' = any)");
                }
                return Ok(0);
            }

            let pat = q::Pattern::parse(&pattern);
            let total = q::count(&edges, &pat);
            let rows = q::query(&edges, &pat, limit);
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "total": total,
                        "returned": rows.len(),
                        "results": rows
                            .iter()
                            .map(|e| serde_json::json!({
                                "relation": e.p, "args": e.a, "derived": e.d,
                            }))
                            .collect::<Vec<_>>(),
                    })
                );
            } else {
                for e in &rows {
                    println!("{:<18} {}", e.p, e.a.join("  "));
                }
                // Always state the total: a capped list that reported only its
                // own length would read as a complete answer.
                if rows.len() < total {
                    println!(
                        "\n{} of {total} match(es); raise --limit for more.",
                        rows.len()
                    );
                } else {
                    println!("\n{total} match(es).");
                }
                // Same hints the MCP tool returns as `diagnostics`; stderr so
                // the result rows on stdout stay pipeable.
                if total == 0
                    && let Some(diag) = q::query_diagnostics(&edges, &pat)
                {
                    for hint in &diag.suggestions {
                        eprintln!("hint: {hint}");
                    }
                    // A suggestion may point at `sample_argument_patterns`,
                    // which only the JSON envelope would otherwise carry.
                    for sample in &diag.sample_argument_patterns {
                        eprintln!("hint: sample arguments: {}", sample.join("  "));
                    }
                }
            }
            Ok(0)
        }
        GraphCmd::Evidence {
            function,
            path,
            json,
        } => {
            use phronesis_mcp::test_evidence::{
                CoverageStatus, EvidenceKind, FunctionStatus, GraphStatus,
            };

            let report = phronesis_mcp::test_evidence::query(&path, &function);
            if json {
                println!("{}", serde_json::to_string(&report)?);
            } else {
                let graph_status = match report.graph.status {
                    GraphStatus::Current => "current",
                    GraphStatus::Stale => "stale",
                    GraphStatus::Outdated => "outdated",
                    GraphStatus::Unavailable => "unavailable",
                };
                let coverage_status = match report.coverage.status {
                    CoverageStatus::Current => "current",
                    CoverageStatus::Stale => "stale",
                    CoverageStatus::Missing => "missing",
                    CoverageStatus::Busy => "busy",
                    CoverageStatus::Corrupt => "corrupt",
                    CoverageStatus::Unavailable => "unavailable",
                };
                println!(
                    "Function: {} ({:?})",
                    report.function, report.function_status
                );
                println!("Graph: {graph_status}");
                let coverage_revision = report
                    .coverage
                    .revision
                    .as_deref()
                    .map(|revision| format!(" {revision}"))
                    .unwrap_or_default();
                println!("Coverage: {coverage_status}{coverage_revision}");
                if report.coverage.status == CoverageStatus::Corrupt {
                    println!("coverage store failed validation");
                }
                if report.evidence.is_empty() {
                    println!("No evidence rows were found under available sources.");
                } else {
                    for row in &report.evidence {
                        let kind = match row.kind {
                            EvidenceKind::Direct => "direct",
                            EvidenceKind::StaticReach => "static_reach",
                            EvidenceKind::BinaryReach => "binary_reach",
                            EvidenceKind::Observed => "observed",
                        };
                        print!("{}  {kind}", row.test);
                        if row.kind == EvidenceKind::Observed {
                            if let Some(revision) = &row.revision {
                                print!("  {revision}");
                            }
                            if let Some(regions) = &row.regions {
                                for region in regions {
                                    print!("  {region}");
                                }
                            }
                        }
                        println!();
                    }
                }
            }

            let exit_code = if report.graph.status != GraphStatus::Current {
                2
            } else if report.function_status == FunctionStatus::Unknown {
                4
            } else {
                0
            };
            Ok(exit_code)
        }
        GraphCmd::Status { path, json } => {
            let index = sync::load_index(&sync::index_path(&path))?;
            let freshness = sync::check_freshness(&path, &index);
            let outdated = matches!(freshness, sync::Freshness::Outdated { .. });
            let drifted = match freshness {
                sync::Freshness::Fresh | sync::Freshness::Outdated { .. } => Vec::new(),
                sync::Freshness::Stale(files) => files,
            };
            let per_file = sync::load_resolution_stats(&path).unwrap_or_default();
            let top = top_offenders(&per_file, 10);
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "fresh": !outdated && drifted.is_empty(),
                        "outdated_format": outdated,
                        "graph_format": index.format,
                        "expected_format": sync::GRAPH_FORMAT,
                        "drifted_files": drifted,
                        "per_file_resolution": per_file,
                        "top_offenders": top,
                    })
                );
            } else if outdated {
                println!(
                    "Graph was built under identity format {} (current is {}). Structural rules will warn, not block.",
                    index.format,
                    sync::GRAPH_FORMAT
                );
                println!("Run `phr-mcp graph rebuild` to resync.");
            } else if drifted.is_empty() {
                println!("Graph is fresh.");
            } else if sync::graph_file_unverified(&drifted) {
                println!(
                    "Graph is unverified: {} does not match the index (missing, truncated, altered, or indexed by an older phronesis). Structural rules will warn, not block.",
                    phronesis_mcp::graph::store::GRAPH_REL_PATH
                );
                for f in drifted.iter().take(10) {
                    println!("  {f}");
                }
                println!("Run `phr-mcp graph rebuild` to resync.");
            } else {
                println!(
                    "Graph is stale: {} file(s) drifted. Structural rules will warn, not block.",
                    drifted.len()
                );
                for f in drifted.iter().take(10) {
                    println!("  {f}");
                }
                println!("Run `phr-mcp graph rebuild` to resync.");
            }
            if !json && !top.is_empty() {
                println!("Resolution hotspots (unresolved then ambiguous):");
                for (file, (u, a)) in &top {
                    println!("  {file}: {u} unresolved, {a} ambiguous");
                }
            }
            Ok(0)
        }
        // Deliberately thin: every scrap of result shaping lives in the
        // library so the MCP tool renders the same bytes (§13.2). `graph
        // query` grew two divergent JSON envelopes precisely because each
        // surface built its own.
        GraphCmd::Ownership {
            function,
            path,
            limit,
            json,
        } => {
            use phronesis_mcp::graph::ownership::query as ownership;
            let report = ownership::load(&path, &function, limit)?;
            if json {
                println!("{}", ownership::render_json(&report));
            } else {
                print!("{}", ownership::render_table(&report));
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod evidence_cli_tests {
    use super::{GraphCmd, handle_graph};

    #[test]
    fn untrusted_graph_exit_precedes_unknown_function() {
        let root = tempfile::tempdir().expect("project root");
        let code = handle_graph(GraphCmd::Evidence {
            function: "rust:demo::missing".to_string(),
            path: root.path().to_path_buf(),
            json: true,
        })
        .expect("evidence query");
        assert_eq!(code, 2);
    }
}
