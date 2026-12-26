//! `phr-mcp decision`: ADR store configuration and scaffolding.

use std::path::PathBuf;

#[derive(clap::Subcommand, Debug)]
pub(super) enum DecisionCmd {
    /// Configure a private external ADR directory in ignored local state.
    /// Saves locally only; never commits, pushes, or changes Git remotes.
    Configure {
        /// Existing absolute directory outside the project, usually a
        /// project-specific subdirectory in a private spec checkout.
        #[arg(long)]
        directory: PathBuf,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// List ADRs from the configured store or the project defaults.
    List {
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Explicit directory override, relative to the project root.
        #[arg(long)]
        decisions_dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Scaffold a decision in the configured store, or in `docs/decisions/`
    /// when present, otherwise the legacy `.phronesis/wiki/decisions/`.
    New {
        /// Kebab-case slug for the decision. Must match `[a-z0-9-]+`.
        slug: String,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Explicit directory override, relative to the project root.
        #[arg(long)]
        decisions_dir: Option<PathBuf>,
    },
}

/// ISO-8601 date string for the local clock (YYYY-MM-DD). Uses chrono,
/// which is already a phronesis-mcp dep (clock_facts).
fn today_iso() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// Run one `decision` subcommand.
pub(super) fn handle_decision(cmd: DecisionCmd) -> anyhow::Result<()> {
    use phronesis_mcp::{decision_store, wiki};
    match cmd {
        DecisionCmd::Configure { directory, path } => {
            let root = std::path::absolute(path)?;
            let directory = decision_store::configure(&root, &directory)?;
            println!(
                "configured local decision directory: {}",
                directory.display()
            );
            Ok(())
        }
        DecisionCmd::List {
            path,
            decisions_dir,
            json,
        } => {
            let root = std::path::absolute(path)?;
            let directory = decision_store::override_directory(&root, decisions_dir.as_deref())?;
            let set = wiki::resolve_decisions(
                &root,
                directory.as_deref(),
                wiki::DuplicatePolicy::Reject,
            )?;
            if json {
                let decisions: Vec<_> = set
                    .decisions
                    .iter()
                    .map(|decision| {
                        serde_json::json!({
                            "id": decision.frontmatter.id,
                            "date": decision.frontmatter.date,
                            "status": decision.frontmatter.status.as_str(),
                            "path": decision.path,
                        })
                    })
                    .collect();
                let conflicts: Vec<_> = set
                    .conflicts
                    .iter()
                    .map(|conflict| {
                        serde_json::json!({
                            "id": conflict.id,
                            "canonical": conflict.canonical,
                            "legacy": conflict.legacy,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "decisions": decisions,
                        "conflicts": conflicts,
                    }))?
                );
            } else {
                for decision in set.decisions {
                    println!(
                        "{}\t{}\t{}",
                        decision.frontmatter.id,
                        decision.frontmatter.status.as_str(),
                        decision.path.display()
                    );
                }
                for conflict in set.conflicts {
                    eprintln!("conflicting legacy copy of decision {}", conflict.id);
                }
            }
            Ok(())
        }
        DecisionCmd::New {
            slug,
            path,
            decisions_dir,
        } => {
            let root = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()
                    .map(|p| p.join(&path))
                    .unwrap_or(path)
            };
            // Validate slug: kebab-case, alphanumeric + hyphen, non-empty.
            let valid = !slug.is_empty()
                && slug
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            if !valid {
                eprintln!(
                    "error: invalid slug `{}`. Slugs must match `[a-z0-9-]+` (kebab-case).",
                    slug
                );
                std::process::exit(1);
            }

            let date = today_iso();
            let dir = decision_store::creation_directory(&root, decisions_dir.as_deref())?;
            let filename = format!("{}-{}.md", date, slug);
            let dest = dir.join(&filename);
            if dest.exists() {
                eprintln!(
                    "error: {} already exists; refusing to overwrite.",
                    dest.display()
                );
                std::process::exit(1);
            }
            std::fs::create_dir_all(&dir)
                .map_err(|e| anyhow::anyhow!("create {}: {}", dir.display(), e))?;

            let template = format!(
                "---\n\
                 id: {slug}\n\
                 date: {date}\n\
                 status: proposed\n\
                 enforces: []\n\
                 superseded_by: null\n\
                 tags: []\n\
                 ---\n\
                 \n\
                 # {slug}\n\
                 \n\
                 ## Context\n\
                 \n\
                 What problem are we solving / what observations led here?\n\
                 \n\
                 ## Decision\n\
                 \n\
                 What we decided.\n\
                 \n\
                 ## Enforcement\n\
                 \n\
                 - (none yet — add `enforces:` rule ids in frontmatter when a rule lands)\n\
                 \n\
                 ## Consequences\n\
                 \n\
                 What follows from this.\n",
                slug = slug,
                date = date,
            );
            // create_new also rejects dangling symlinks and concurrent creation.
            use std::io::Write;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dest)?
                .write_all(template.as_bytes())
                .map_err(|e| anyhow::anyhow!("write {}: {}", dest.display(), e))?;
            println!("created {}", dest.display());
            Ok(())
        }
    }
}
