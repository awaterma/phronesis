//! Guidance-to-rule drift reports.

use std::path::PathBuf;

/// Options for `phr-mcp drift`, grouped into one `clap::Args` struct.
///
/// Six loose parameters tripped the project's own
/// `warn-rust-function-param-count-high` rule (threshold 5). Flattening
/// them here keeps the CLI surface identical — every flag is still
/// `--source`, `--limit`, and so on — while the handler takes one argument.
#[derive(clap::Args)]
pub(super) struct DriftArgs {
    /// claude_md | memory | wiki | code | all (default)
    #[arg(long, default_value = "all")]
    source: String,
    /// Max items per source (default 5, max 50).
    #[arg(long, default_value_t = 5)]
    limit: usize,
    /// Emit JSON instead of a table.
    #[arg(long)]
    json: bool,
    /// Override the auto-memory directory.
    #[arg(long)]
    memory_dir: Option<PathBuf>,
    /// Override the wiki decisions directory.
    #[arg(long)]
    wiki_dir: Option<PathBuf>,
    /// Include a draft rule per item (large; off by default).
    #[arg(long)]
    suggest: bool,
}

/// Report CLAUDE.md drift.
pub(super) fn handle_claude_md_drift(path: PathBuf, json: bool) -> anyhow::Result<()> {
    use phronesis_mcp::claude_md_drift::{DriftError, render_json, render_table, run};
    let root = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|p| p.join(&path))
            .unwrap_or(path)
    };
    match run(&root) {
        Ok(report) => {
            if json {
                println!("{}", render_json(&report));
            } else {
                print!("{}", render_table(&report));
            }
            Ok(())
        }
        Err(DriftError::ClaudeMdMissing(p)) => {
            eprintln!("error: CLAUDE.md not found at {}", p);
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    }
}

/// Report drift across all selected corpora.
pub(super) fn handle_drift(args: DriftArgs) -> anyhow::Result<()> {
    use phronesis_mcp::drift::{self, Source, SourceInputs};

    let DriftArgs {
        source,
        limit,
        json,
        memory_dir,
        wiki_dir,
        suggest,
    } = args;

    let root = phronesis_mcp::security::project_root();
    let sources: Vec<Source> = match source.as_str() {
        "all" => Source::ALL.to_vec(),
        "claude_md" => vec![Source::ClaudeMd],
        "memory" => vec![Source::Memory],
        "wiki" => vec![Source::Wiki],
        "code" => vec![Source::Code],
        other => anyhow::bail!(
            "unknown source {other:?} — expected one of: claude_md, memory, wiki, code, all"
        ),
    };

    let inputs = SourceInputs {
        project_root: &root,
        claude_md: None,
        memory_dir: memory_dir.as_deref(),
        wiki_dir: wiki_dir.as_deref(),
        suggest,
    };
    let agg = drift::run_all(&sources, &inputs, limit);
    if json {
        println!("{}", drift::render_json(&agg));
    } else {
        print!("{}", drift::render_table(&agg));
    }
    Ok(())
}

/// Report auto-memory drift.
pub(super) fn handle_memory_drift(
    path: PathBuf,
    memory_dir: Option<PathBuf>,
    json: bool,
    suggest: bool,
) -> anyhow::Result<()> {
    use phronesis_mcp::memory_drift::{
        DriftError, default_memory_dir, render_json, render_table, run_with_dir, suggest_rule,
    };
    let root = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|p| p.join(&path))
            .unwrap_or(path)
    };
    let dir = memory_dir.unwrap_or_else(|| default_memory_dir(&root));
    match run_with_dir(&root, &dir) {
        Ok(report) => {
            if json {
                println!("{}", render_json(&report));
            } else {
                print!("{}", render_table(&report));
            }
            if suggest {
                let drafts: Vec<String> = report.items.iter().filter_map(suggest_rule).collect();
                if !drafts.is_empty() {
                    eprintln!("\n--- draft rules for uncovered actionable memories ---\n");
                    for draft in drafts {
                        eprintln!("{}\n", draft);
                    }
                }
            }
            Ok(())
        }
        Err(DriftError::MemoryDirMissing(p)) => {
            eprintln!("error: memory directory not found at {}", p);
            eprintln!(
                "hint: Claude Code creates this directory on first save; \
                 try `--memory-dir <path>` to point elsewhere."
            );
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    }
}

/// Report decision-page drift.
pub(super) fn handle_wiki_drift(
    path: PathBuf,
    wiki_dir: Option<PathBuf>,
    json: bool,
    suggest: bool,
) -> anyhow::Result<()> {
    use phronesis_mcp::wiki_drift::{
        DriftError, render_json, render_table, run, run_with_dir, suggest_rule,
    };
    let root = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|p| p.join(&path))
            .unwrap_or(path)
    };
    // Private routing belongs to explicit CLI use, never automatic drift,
    // graph extraction, or hook-time provenance.
    let wiki_dir = match wiki_dir {
        Some(directory) => Some(directory),
        None => phronesis_mcp::decision_store::configured_directory(&root)?,
    };
    let result = match wiki_dir {
        Some(dir) => run_with_dir(&root, &dir),
        None => run(&root),
    };
    match result {
        Ok(report) => {
            if json {
                println!("{}", render_json(&report));
            } else {
                print!("{}", render_table(&report));
            }
            if suggest {
                let drafts: Vec<String> = report.items.iter().filter_map(suggest_rule).collect();
                if !drafts.is_empty() {
                    eprintln!("\n--- draft rules for uncovered decisions ---\n");
                    for draft in drafts {
                        eprintln!("{}\n", draft);
                    }
                }
            }
            Ok(())
        }
        Err(DriftError::Decisions(phronesis_mcp::wiki::DecisionsError::DirMissing(p))) => {
            eprintln!("error: wiki decisions directory not found at {}", p);
            eprintln!("hint: run `phr-mcp init` to create it, or pass `--wiki-dir <path>`.");
            std::process::exit(1);
        }
        Err(DriftError::Decisions(phronesis_mcp::wiki::DecisionsError::NoDecisionsDir(
            canonical,
            legacy,
        ))) => {
            eprintln!(
                "error: no decisions directory found (checked {} and {})",
                canonical, legacy
            );
            eprintln!(
                "hint: create docs/decisions/ for canonical decisions; `phr-mcp init` \
                 scaffolds the legacy location when canonical is absent. Use `--wiki-dir <path>` to override."
            );
            std::process::exit(1);
        }
        Err(DriftError::Decisions(phronesis_mcp::wiki::DecisionsError::DuplicateId {
            id,
            location,
            first,
            second,
        })) => {
            eprintln!(
                "error: duplicate decision id `{}` in {}: {} and {} both claim it; \
                 merge or remove one copy",
                id, location, first, second
            );
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("error: {}", e);
            std::process::exit(1);
        }
    }
}
