//! Project setup and upkeep: packs, doctor, state, init, install.

use std::path::PathBuf;

use phronesis_mcp::init;

use super::args::TestFirstArg;

#[derive(clap::Subcommand, Debug)]
pub(super) enum PackCmd {
    /// List built-in and project-installed language packs. Never executes a
    /// query, script, or fixture.
    List {
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit JSON instead of a human-readable summary.
        #[arg(long)]
        json: bool,
    },
    /// Validate a pack source directory (manifest shape, asset safety,
    /// ownership, compilation, fixtures) without installing anything.
    Validate {
        /// Pack source directory containing `pack.json`.
        dir: PathBuf,
        /// Emit JSON instead of a human-readable summary.
        #[arg(long)]
        json: bool,
    },
    /// Validate and atomically publish a pack directory as
    /// `.phronesis/packs/<id>/`. Identical reinstall is a no-op; a
    /// different digest under the same id is refused.
    Install {
        /// Pack source directory containing `pack.json`.
        dir: PathBuf,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Preview without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Emit JSON instead of a human-readable summary.
        #[arg(long)]
        json: bool,
    },
    /// Remove the installed pack `<id>` from `.phronesis/packs/`. The repair
    /// for a broken install (an installed pack cannot be edited back into
    /// shape) and the first step of an upgrade. Built-in packs cannot be
    /// removed. Supported on Unix only; other platforms refuse until
    /// directory-anchored removal is available.
    Remove {
        /// Pack identifier (the directory name under `.phronesis/packs/`).
        id: String,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
}

/// Run one `pack` subcommand.
pub(super) fn handle_pack(cmd: PackCmd) -> anyhow::Result<()> {
    use phronesis_mcp::language_packs::cli;

    match cmd {
        PackCmd::List { path, json } => {
            cli::run_list(&path, json);
            Ok(())
        }
        PackCmd::Validate { dir, json } => {
            if !cli::run_validate(&dir, json) {
                std::process::exit(1);
            }
            Ok(())
        }
        PackCmd::Install {
            dir,
            path,
            dry_run,
            json,
        } => {
            if !cli::run_install(&path, &dir, dry_run, json) {
                std::process::exit(1);
            }
            Ok(())
        }
        PackCmd::Remove { id, path } => {
            if !cli::run_remove(&path, &id) {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

/// Diagnose hook wiring and rules.
pub(super) fn handle_doctor(
    path: PathBuf,
    host: String,
    probe: bool,
    json: bool,
) -> anyhow::Result<()> {
    use phronesis_mcp::doctor;
    let opts = doctor::DoctorOptions { path, host, probe };
    let report = doctor::run(&opts);
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        doctor::render_table(&report);
    }
    std::process::exit(report.exit_code());
}

/// Classify `.phronesis` state.
pub(super) fn handle_state(path: PathBuf, json: bool) -> anyhow::Result<()> {
    let entries = phronesis_mcp::state::inspect(&path);
    if json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
        return Ok(());
    }
    if entries.is_empty() {
        println!("No .phronesis state found.");
        return Ok(());
    }
    println!("{:<36} {:<10} {:>10}  FLAGS", "PATH", "CLASS", "SIZE");
    for entry in &entries {
        let mut flags = Vec::new();
        flags.push(if entry.tracked { "tracked" } else { "local" });
        if entry.sensitive {
            flags.push("sensitive");
        }
        println!(
            "{:<36} {:<10} {:>10}  {}",
            entry.path,
            entry.class,
            phronesis_mcp::state::format_bytes(entry.bytes),
            flags.join(", ")
        );
    }
    if entries.iter().any(|entry| entry.sensitive) {
        println!("\nSensitive captures are diagnostic input; scrub or remove them after use.");
    }
    println!("Rebuildable caches only: `phr-mcp clean --cache`.");
    Ok(())
}

/// Remove rebuildable state.
pub(super) fn handle_clean(cache: bool, path: PathBuf) -> anyhow::Result<()> {
    if !cache {
        anyhow::bail!("no cleanup class selected; use --cache");
    }
    let removed = phronesis_mcp::state::clean_cache(&path)?;
    if removed.is_empty() {
        println!("No rebuildable graph cache found.");
    } else {
        println!("Removed rebuildable graph cache:");
        for path in removed {
            println!("  {path}");
        }
        println!(
            "Run `phr-mcp graph rebuild --path {}` to recreate it.",
            path.display()
        );
    }
    Ok(())
}

/// Write `.phronesis/` state from tracked presets.
pub(super) fn handle_provision(path: PathBuf, dry_run: bool) -> anyhow::Result<()> {
    use phronesis_mcp::local_state;

    let root = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|p| p.join(&path))
            .unwrap_or(path)
    };
    let report = local_state::setup(&root, dry_run)?;
    print!("{}", local_state::render_report(&report));
    Ok(())
}

/// Context for the `init` subcommand. Bundled so the handler stays at one
/// parameter instead of seven.
pub(super) struct InitCtx {
    pub(super) path: PathBuf,
    pub(super) packs: String,
    pub(super) language: Option<String>,
    pub(super) force: bool,
    pub(super) dry_run: bool,
    pub(super) rules_only: bool,
    pub(super) hooks_only: bool,
    pub(super) test_first: Option<TestFirstArg>,
}

/// Set up a project.
pub(super) fn handle_init(ctx: InitCtx) -> anyhow::Result<()> {
    let packs_str = match &ctx.language {
        Some(lang) if ctx.packs == "base" => match lang.to_lowercase().as_str() {
            "none" => "none".to_string(),
            "minimal" => "base".to_string(),
            other => format!("base,{}", other),
        },
        _ => ctx.packs,
    };
    let pack_list = init::parse_packs(&packs_str).map_err(|e| anyhow::anyhow!("{}", e))?;
    let opts = init::InitOpts {
        project_root: ctx.path,
        packs: pack_list,
        force: ctx.force,
        dry_run: ctx.dry_run,
        rules_only: ctx.rules_only,
        hooks_only: ctx.hooks_only,
        test_first: ctx.test_first.map(|choice| match choice {
            TestFirstArg::Block => init::TestFirst::Block,
            TestFirstArg::Warn => init::TestFirst::Warn,
            TestFirstArg::Off => init::TestFirst::Off,
        }),
    };
    let report = init::run(opts).map_err(|e| anyhow::anyhow!("{}", e))?;
    for step in &report.steps {
        println!("{}", step);
    }
    for warning in &report.warnings {
        eprintln!("⚠ {}", warning);
    }
    if ctx.dry_run {
        println!("\n(dry-run: nothing was written)");
    } else {
        println!(
            "\nNext: restart Claude Code / Gemini CLI, or review project hooks with Codex `/hooks`."
        );
    }
    Ok(())
}

/// Register the MCP server at user scope.
pub(super) fn handle_install(dry_run: bool) -> anyhow::Result<()> {
    let report = init::install_globally(dry_run).map_err(|e| anyhow::anyhow!("{}", e))?;
    for step in &report.steps {
        println!("{}", step);
    }
    for warning in &report.warnings {
        eprintln!("⚠ {}", warning);
    }
    if dry_run {
        println!("\n(dry-run: nothing was written)");
    } else {
        println!(
            "\nNext: restart Claude Code / Gemini CLI to pick up the user-level MCP server. \
             Codex setup is project-local; run `phr-mcp init --hooks-only` in each Codex project, \
             then review the generated hooks with `/hooks`."
        );
    }
    Ok(())
}

/// Remove the user-scope registration.
pub(super) fn handle_uninstall(dry_run: bool) -> anyhow::Result<()> {
    let report = init::uninstall_globally(dry_run).map_err(|e| anyhow::anyhow!("{}", e))?;
    for step in &report.steps {
        println!("{}", step);
    }
    if dry_run {
        println!("\n(dry-run: nothing was written)");
    }
    Ok(())
}
