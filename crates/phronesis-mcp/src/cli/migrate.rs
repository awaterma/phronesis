//! Rule-file, durable-file, and catalogue rewrites.

use std::path::PathBuf;

use phronesis_mcp::migrate_extracted;

/// Upgrade a shipped durable.md template.
pub(super) fn handle_migrate_durable(path: Option<PathBuf>, dry_run: bool) -> anyhow::Result<()> {
    use phronesis_mcp::durable_migrate::{self, Outcome};

    let path = match path {
        Some(p) => p,
        None => durable_migrate::durable_path(&phronesis_mcp::security::project_root()),
    };
    let shown = path.display();
    match durable_migrate::migrate(&path, dry_run)? {
        Outcome::Migrated => {
            println!("migrated {shown} to the current template (prior content at durable.md.bak)")
        }
        Outcome::WouldMigrate => println!(
            "{shown} matches a prior shipped template and would be migrated (dry run: nothing written)"
        ),
        Outcome::AlreadyCurrent => println!("{shown} already matches the current template"),
        Outcome::SkippedCustomized => println!(
            "{shown} has been edited — left unchanged. Compare it against the current \
             template and port anything you want by hand."
        ),
        Outcome::SkippedAbsent => println!("{shown} does not exist — nothing to migrate"),
    }
    Ok(())
}

/// Convert rules.json from v1 to v2.
pub(super) fn handle_migrate_rules(
    path: PathBuf,
    dry_run: bool,
    check: bool,
) -> anyhow::Result<()> {
    use phronesis_mcp::rules_file::{self, SourceRule};

    // Read raw to detect shape: a rule with "conditions" is v1.
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| anyhow::anyhow!("cannot read {}: {}", path.display(), e))?;
    let parsed: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| anyhow::anyhow!("malformed rules file: {}", e))?;
    let is_v1 = parsed
        .get("rules")
        .and_then(|r| r.as_array())
        .map(|arr| arr.iter().any(|r| r.get("conditions").is_some()))
        .unwrap_or(false);

    if check {
        if is_v1 {
            eprintln!(
                "{}: pre-v2 schema — run `phr-mcp migrate-rules` to convert",
                path.display()
            );
            std::process::exit(1);
        } else {
            eprintln!("{}: already v2", path.display());
            std::process::exit(0);
        }
    }

    // Parse to SourceRules (preserves OR), re-emit as v2.
    let sources: Vec<SourceRule> =
        rules_file::read_source(&path).map_err(|e| anyhow::anyhow!("{}", e))?;

    if dry_run {
        #[derive(serde::Serialize)]
        struct Wrapper<'a> {
            rules: &'a [SourceRule],
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&Wrapper { rules: &sources })?
        );
        return Ok(());
    }

    rules_file::write_source(&path, &sources).map_err(|e| anyhow::anyhow!("{}", e))?;
    println!(
        "migrated {} ({} rule(s)) to v2",
        path.display(),
        sources.len()
    );
    Ok(())
}

/// Regenerate the rule catalogue page.
pub(super) fn handle_catalogue(out: PathBuf) -> anyhow::Result<()> {
    use phronesis_mcp::catalogue;

    let page = match std::fs::read_to_string(&out) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", out.display());
            std::process::exit(1);
        }
    };
    let generated = catalogue::render_rules_html();
    let spliced = match catalogue::splice(&page, &generated) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {} in {}", e, out.display());
            std::process::exit(1);
        }
    };
    std::fs::write(&out, &spliced)?;
    let rules = generated.matches("<article class=\"rule\"").count();
    println!(
        "regenerated {} ({} rules) at v{}",
        out.display(),
        rules,
        env!("CARGO_PKG_VERSION")
    );
    Ok(())
}

/// Salvage old `extract_rules` output.
pub(super) fn handle_migrate_extracted_rules(path: PathBuf, dry_run: bool) -> anyhow::Result<()> {
    use phronesis_mcp::rules_file::{self, SourceRule};

    let mut sources: Vec<SourceRule> =
        rules_file::read_source(&path).map_err(|e| anyhow::anyhow!("{}", e))?;
    let summary = migrate_extracted::migrate_extracted(&mut sources);

    if summary.examined == 0 {
        println!("no extracted rules found in {}", path.display());
        return Ok(());
    }
    if summary.changed == 0 {
        println!(
            "{} extracted rule(s) already migrated in {}; nothing to do",
            summary.examined,
            path.display()
        );
        return Ok(());
    }

    if dry_run {
        #[derive(serde::Serialize)]
        struct Wrapper<'a> {
            rules: &'a [SourceRule],
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&Wrapper { rules: &sources })?
        );
        return Ok(());
    }

    rules_file::write_source(&path, &sources).map_err(|e| anyhow::anyhow!("{}", e))?;
    println!(
        "migrated {} extracted rule(s) in {} ({} prefix(es) stripped, {} demoted to warn, {} demoted to log)",
        summary.changed,
        path.display(),
        summary.prefixes_stripped,
        summary.demoted_to_warn,
        summary.demoted_to_log
    );
    Ok(())
}
