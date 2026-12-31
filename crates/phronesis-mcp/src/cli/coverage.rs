//! `phr-mcp coverage`: collect, import, and select.

use super::coverage_args::CoverageCmd;

fn mark_unverified(tool: &mut String) {
    if !tool.ends_with("+unverified") {
        tool.push_str("+unverified");
    }
}

/// Run one `coverage` subcommand.
pub(super) fn handle_coverage(cmd: CoverageCmd) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use phronesis_mcp::coverage::collect;
    match cmd {
        CoverageCmd::Collect {
            tool,
            runner,
            emit_script,
            out,
            from_dir,
            bins,
            allow_dirty,
            path,
        } => {
            let root = std::env::current_dir()?.join(&path);
            let root = root.canonicalize().unwrap_or(root);
            if runner.is_some() && !matches!(tool.as_deref(), Some("java-cov") | Some("js-cov")) {
                anyhow::bail!("--runner is only valid with --tool java-cov or --tool js-cov");
            }
            if tool.as_deref() == Some("js-cov") {
                use phronesis_mcp::coverage::collect_js::{self, JsRunner};
                use phronesis_mcp::coverage::language::typescript;
                let runner = match runner.as_deref() {
                    Some("vitest") => JsRunner::Vitest,
                    Some("jest") => JsRunner::Jest,
                    Some("node") => JsRunner::NodeTest,
                    _ => collect_js::detect_runner(&root)?,
                };
                let graph = phronesis_mcp::graph::store::load(
                    &phronesis_mcp::graph::store::graph_path(&root),
                )
                .unwrap_or_default();
                let mut entries = Vec::new();
                for edge in graph
                    .iter()
                    .filter(|e| e.p == "defines_test" && e.a.len() == 2)
                {
                    let (file, id) = (&edge.a[0], &edge.a[1]);
                    if phronesis_mcp::coverage::language::language_for_path(file)
                        .is_none_or(|l| l.id != "typescript")
                    {
                        continue;
                    }
                    let name = typescript::runner_name(id, file).ok_or_else(|| {
                        anyhow::anyhow!(
                            "graph test id {id} does not carry the module marker of {file}"
                        )
                    })?;
                    entries.push((id.clone(), file.clone(), name));
                }
                if entries.is_empty() {
                    anyhow::bail!(
                        "the graph indexes no vitest/jest tests; run `phr-mcp graph rebuild` first"
                    );
                }
                let out = out.unwrap_or_else(|| root.join(".phronesis/js-coverage"));
                let script = collect_js::collection_script(runner, &entries, &out);
                if emit_script {
                    print!("{script}");
                    return Ok(());
                }
                let status = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(script)
                    .current_dir(&root)
                    .status()
                    .context("running js coverage collection script")?;
                if !status.success() {
                    anyhow::bail!("js coverage collection script failed ({status})");
                }
                return Ok(());
            }
            if tool.as_deref() == Some("java-cov") {
                let selected = runner
                    .as_deref()
                    .map(phronesis_mcp::coverage::collect_java::read_runner_arg)
                    .transpose()?;
                let selected =
                    phronesis_mcp::coverage::collect_java::detect_runner(&root, selected)?;
                let graph = phronesis_mcp::graph::store::load(
                    &phronesis_mcp::graph::store::graph_path(&root),
                )
                .unwrap_or_default();
                let mut entries = Vec::new();
                for edge in graph.iter().filter(|edge| {
                    edge.p == "defines_test"
                        && edge.a.get(1).is_some_and(|id| id.starts_with("java:"))
                }) {
                    let id = edge.a.get(1).expect("filtered test id");
                    let Some((_unit, tail)) =
                        id.strip_prefix("java:").and_then(|id| id.split_once("::"))
                    else {
                        continue;
                    };
                    let mut parts: Vec<&str> = tail.split("::").collect();
                    if parts.len() < 2 {
                        continue;
                    }
                    let method = parts.pop().expect("method segment");
                    let class = parts.pop().expect("class segment");
                    let qualified = if parts.is_empty() {
                        class.to_string()
                    } else {
                        format!("{}.{}", parts.join("."), class)
                    };
                    let native =
                        if selected == phronesis_mcp::coverage::collect_java::JavaRunner::Mvn {
                            format!("{qualified}#{method}")
                        } else {
                            format!("{qualified}.{method}")
                        };
                    let file = edge
                        .a
                        .first()
                        .context("Java test edge missing source path")?;
                    let module = if let Some((module, _)) = file.split_once("/src/test/java/") {
                        module
                    } else if file.starts_with("src/test/java/") {
                        "."
                    } else {
                        anyhow::bail!("Java test {file} is outside a supported src/test/java root");
                    };
                    entries.push((module.to_string(), native, id.to_string()));
                }
                if entries.is_empty() {
                    anyhow::bail!("Java graph has no defines_test ids; rebuild the graph after J0");
                }
                let out = out.unwrap_or_else(|| {
                    phronesis_mcp::coverage::collect_java::default_output(&root)
                });
                let script = phronesis_mcp::coverage::collect_java::collection_script(
                    selected, &entries, &out,
                );
                if emit_script {
                    print!("{script}");
                    return Ok(());
                }
                let status = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(script)
                    .current_dir(&root)
                    .status()
                    .context("running Java coverage collection script")?;
                if !status.success() {
                    anyhow::bail!("Java coverage collection script failed ({status})");
                }
                return Ok(());
            }
            if tool.as_deref() == Some("swift-cov") {
                let graph = phronesis_mcp::graph::store::load(
                    &phronesis_mcp::graph::store::graph_path(&root),
                )
                .unwrap_or_default();
                let entries = phronesis_mcp::coverage::collect_swift::collection_entries(&graph);
                if entries.is_empty() {
                    anyhow::bail!(
                        "graph lists no swift defines_test ids; run `phr-mcp graph rebuild`"
                    );
                }
                let out = out.unwrap_or_else(|| root.join(".phronesis/swift-coverage"));
                let script =
                    phronesis_mcp::coverage::collect_swift::collection_script(&entries, &out);
                if emit_script {
                    print!("{script}");
                    return Ok(());
                }
                let status = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(script)
                    .current_dir(&root)
                    .status()
                    .context("running swift coverage collection script")?;
                if !status.success() {
                    anyhow::bail!("swift coverage collection script failed ({status})");
                }
                return Ok(());
            }
            if tool.as_deref() == Some("lua-cov") {
                use phronesis_mcp::coverage::collect_lua;
                use phronesis_mcp::coverage::language::{language_for_path, lua};
                let graph = phronesis_mcp::graph::store::load(
                    &phronesis_mcp::graph::store::graph_path(&root),
                )
                .unwrap_or_default();
                let mut entries = Vec::new();
                for edge in graph
                    .iter()
                    .filter(|e| e.p == "defines_test" && e.a.len() == 2)
                {
                    let (file, id) = (&edge.a[0], &edge.a[1]);
                    if language_for_path(file).is_none_or(|l| l.id != "lua") {
                        continue;
                    }
                    let name = lua::runner_name(id, file).ok_or_else(|| {
                        anyhow::anyhow!(
                            "graph test id {id} does not carry the module marker of {file}"
                        )
                    })?;
                    entries.push((id.clone(), file.clone(), name));
                }
                if entries.is_empty() {
                    anyhow::bail!(
                        "the graph indexes no busted tests; run `phr-mcp graph rebuild` first"
                    );
                }
                let out = out.unwrap_or_else(|| root.join(".phronesis/lua-coverage"));
                let script = collect_lua::collection_script(&entries, &out);
                if emit_script {
                    print!("{script}");
                    return Ok(());
                }
                let status = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(script)
                    .current_dir(&root)
                    .status()
                    .context("running lua coverage collection script")?;
                if !status.success() {
                    anyhow::bail!("lua coverage collection script failed ({status})");
                }
                return Ok(());
            }
            if tool.as_deref() == Some("pytest-cov") {
                let output = std::process::Command::new("python3")
                    .args(["-m", "pytest", "--collect-only", "-q"])
                    .current_dir(&root)
                    .output()
                    .context("running python3 -m pytest --collect-only -q")?;
                if !output.status.success() {
                    anyhow::bail!(
                        "pytest collection failed: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                let nodes = phronesis_mcp::coverage::pytest::parse_collect_only(
                    &String::from_utf8_lossy(&output.stdout),
                );
                let graph = phronesis_mcp::graph::store::load(
                    &phronesis_mcp::graph::store::graph_path(&root),
                )
                .unwrap_or_default();
                let mut entries = Vec::new();
                for node in nodes {
                    let file = node.split("::").next().unwrap_or("");
                    let module = file.strip_suffix(".py").unwrap_or(file).replace('/', "::");
                    let marker = format!("::{module}::");
                    let namespace = graph
                        .iter()
                        .find(|e| e.p == "defines_test" && e.a.first().is_some_and(|f| f == file))
                        .and_then(|e| e.a.get(1))
                        .and_then(|id| id.rsplit_once(&marker).map(|x| x.0))
                        .unwrap_or("python:project");
                    if let Some(id) =
                        phronesis_mcp::coverage::pytest::graph_test_id(namespace, &node)
                    {
                        entries.push((node, id));
                    }
                }
                if entries.is_empty() {
                    anyhow::bail!("pytest collected no graph-indexed test_* functions");
                }
                let out = out.unwrap_or_else(|| root.join(".phronesis/python-coverage"));
                let script = phronesis_mcp::coverage::pytest::collection_script(&entries, &out);
                if emit_script {
                    print!("{script}");
                    return Ok(());
                }
                let status = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(script)
                    .current_dir(&root)
                    .status()
                    .context("running pytest coverage collection script")?;
                if !status.success() {
                    anyhow::bail!("pytest coverage collection script failed ({status})");
                }
                return Ok(());
            }
            let (revision, unverified) = match phronesis_mcp::lifecycle::outcome::git_head(&root) {
                // Checked before any test runs or store write: a dirty tree
                // would put HEAD on evidence HEAD did not produce.
                Some(head) => {
                    let warning = collect::check_clean_tree(&root, &head, allow_dirty)?;
                    if let Some(warning) = &warning {
                        eprintln!("{warning}");
                    }
                    (head, warning.is_some())
                }
                // No HEAD to misattribute to: the evidence says so.
                None => ("unknown".to_string(), false),
            };
            let docs: Vec<(String, collect::LlvmCovDocument)> = match &from_dir {
                Some(dir) => {
                    let mut out = Vec::new();
                    for entry in std::fs::read_dir(dir)
                        .with_context(|| format!("reading {}", dir.display()))?
                    {
                        let p = entry?.path();
                        if p.extension().and_then(|e| e.to_str()) == Some("json") {
                            let stem = p
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or("llvm-cov:unknown")
                                .to_string();
                            let label = stem.strip_prefix("cov-").unwrap_or(&stem).to_string();
                            out.push((label, collect::read_document(&p)?));
                        }
                    }
                    println!(
                        "normalizing {} collected export(s) from {}",
                        out.len(),
                        dir.display()
                    );
                    out
                }
                None => {
                    let tmp = std::env::temp_dir().join(format!(
                        "phronesis-collect-{}",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_nanos())
                            .unwrap_or(0)
                    ));
                    std::fs::create_dir_all(&tmp)
                        .with_context(|| format!("creating {}", tmp.display()))?;
                    let bins: Vec<String> = if bins.is_empty() {
                        [
                            "coverage_store",
                            "coverage_import",
                            "coverage_region_map",
                            "coverage_hydrate",
                            "coverage_gap_rules",
                            "coverage_golden",
                            "coverage_select",
                            "properties_hydrate",
                        ]
                        .iter()
                        .map(|s| s.to_string())
                        .collect()
                    } else {
                        bins.clone()
                    };
                    let mut out = Vec::new();
                    for bin in &bins {
                        for test in collect::list_tests(bin)? {
                            println!("collecting {bin}::{test}");
                            let doc_path = tmp.join(format!("cov-{bin}-{test}.json"));
                            collect::run_isolated(bin, &test, &doc_path)?;
                            let label = test.clone();
                            out.push((label, collect::read_document(&doc_path)?));
                        }
                    }
                    out
                }
            };
            let mut records = collect::collect_from_documents(&root, &revision, &docs)?;
            if unverified {
                for record in &mut records {
                    mark_unverified(&mut record.tool);
                }
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let summary = phronesis_mcp::coverage::import::import_records(&root, records, now)?;
            println!(
                "imported {} records across {} tests at revision {}",
                summary.records, summary.tests, summary.revision
            );
            Ok(())
        }
        CoverageCmd::Import {
            export,
            path,
            format,
            tool,
            allow_dirty,
            no_manifest,
            test_id,
            workspace_prefix,
        } => {
            let root = std::env::current_dir()?.join(&path);
            let root = root.canonicalize().unwrap_or(root);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if format != "lcov-dir" && (test_id.is_some() || workspace_prefix.is_some()) {
                anyhow::bail!("--test-id and --workspace-prefix require --format lcov-dir");
            }
            let lcov_options = phronesis_mcp::coverage::lcov::LcovOptions {
                test_id,
                workspace_prefix,
            };
            lcov_options.validate()?;
            let summary = if format == "jsonl" {
                if tool.is_some() || no_manifest {
                    anyhow::bail!("--tool and --no-manifest are only valid with --format lcov-dir");
                }
                phronesis_mcp::coverage::import::import_export(&root, &export, now)?
            } else if format == "jacoco-dir" {
                let mut tool = tool.context("--tool is required with --format jacoco-dir")?;
                let dir = root.join(&export);
                let revision = phronesis_mcp::lifecycle::outcome::git_head(&root)
                    .unwrap_or_else(|| "unknown".into());
                let dirty_warning = phronesis_mcp::coverage::collect::check_clean_tree(
                    &root,
                    &revision,
                    allow_dirty,
                )?;
                if let Some(warning) = &dirty_warning {
                    eprintln!("{warning}");
                }
                let manifest = if no_manifest {
                    mark_unverified(&mut tool);
                    None
                } else {
                    let manifest = phronesis_mcp::coverage::lcov::Manifest::read(&dir)?;
                    if manifest.revision != revision {
                        anyhow::bail!(
                            "manifest revision {} differs from host HEAD {}",
                            manifest.revision,
                            revision
                        );
                    }
                    for (file, expected) in &manifest.files {
                        let bytes = std::fs::read(
                            phronesis_mcp::coverage::lcov::manifest_source_path(&root, file)?,
                        )
                        .with_context(|| format!("manifest file missing on host: {file}"))?;
                        let actual = phronesis_mcp::properties::execute::artifact_sha256(&bytes);
                        if &actual != expected {
                            anyhow::bail!("manifest digest mismatch for {file}");
                        }
                    }
                    Some(manifest)
                };
                if dirty_warning.is_some() {
                    mark_unverified(&mut tool);
                }
                let (sources, details) =
                    phronesis_mcp::coverage::jacoco::read_jacoco_dir(&root, &dir)?;
                if let Some(manifest) = manifest {
                    for (_, files) in &sources {
                        for source in files {
                            if let phronesis_mcp::coverage::lcov::Relativized::Path(file) =
                                lcov_options.relativize(&root, &source.path)
                                && !manifest.files.contains_key(&file)
                            {
                                anyhow::bail!("manifest has no digest for covered source {file}");
                            }
                        }
                    }
                }
                let (records, record_details) =
                    phronesis_mcp::coverage::lcov::records_from_sources(
                        &root, sources, &tool, &revision,
                    )?;
                eprintln!(
                    "JaCoCo: {} ambiguous paths, {} skipped Kotlin sources",
                    details.ambiguous.len(),
                    details.kotlin_skipped.len()
                );
                let summary = phronesis_mcp::coverage::import::import_records(&root, records, now)?;
                println!(
                    "jacoco: {} files, {} tests",
                    record_details.files, record_details.tests
                );
                summary
            } else {
                let tool = tool.context("--tool is required with --format lcov-dir")?;
                let dir = root.join(&export);
                let revision = phronesis_mcp::lifecycle::outcome::git_head(&root)
                    .unwrap_or_else(|| "unknown".into());
                let dirty_warning = phronesis_mcp::coverage::collect::check_clean_tree(
                    &root,
                    &revision,
                    allow_dirty,
                )?;
                if let Some(warning) = &dirty_warning {
                    eprintln!("{warning}");
                }
                let mut tool = tool;
                if no_manifest {
                    eprintln!("warning: importing lcov without manifest; evidence is unverified");
                    mark_unverified(&mut tool);
                } else {
                    let manifest = phronesis_mcp::coverage::lcov::Manifest::read(&dir)?;
                    if manifest.revision != revision {
                        anyhow::bail!(
                            "manifest revision {} differs from host HEAD {}",
                            manifest.revision,
                            revision
                        );
                    }
                    for (file, expected) in &manifest.files {
                        let bytes = std::fs::read(
                            phronesis_mcp::coverage::lcov::manifest_source_path(&root, file)?,
                        )
                        .with_context(|| format!("manifest file missing on host: {file}"))?;
                        let actual = phronesis_mcp::properties::execute::artifact_sha256(&bytes);
                        if &actual != expected {
                            anyhow::bail!("manifest digest mismatch for {file}");
                        }
                    }
                    for entry in phronesis_mcp::coverage::lcov::report_paths(&dir)? {
                        let lcov = phronesis_mcp::coverage::lcov::parse_lcov(
                            &std::fs::read_to_string(entry)?,
                        )?;
                        for source in lcov.files {
                            if let phronesis_mcp::coverage::lcov::Relativized::Path(file) =
                                lcov_options.relativize(&root, &source.path)
                                && !manifest.files.contains_key(&file)
                            {
                                anyhow::bail!("manifest has no digest for covered source {file}");
                            }
                        }
                    }
                }
                if dirty_warning.is_some() {
                    mark_unverified(&mut tool);
                }
                let (records, details) =
                    phronesis_mcp::coverage::lcov::records_from_lcov_dir_with_options(
                        &root,
                        &dir,
                        &tool,
                        &revision,
                        &lcov_options,
                    )?;
                let summary = phronesis_mcp::coverage::import::import_records(&root, records, now)?;
                println!(
                    "lcov: {} files, {} tests, {} unresolved SF, {} ambiguous SF, {} filtered SF, {} without regions, {} unattributable",
                    details.files,
                    details.tests,
                    details.unresolved_sf.len(),
                    details.ambiguous_sf.len(),
                    details.filtered_sf.len(),
                    details.no_regions.len(),
                    details.unattributable.len()
                );
                for (label, items) in [
                    ("unresolved SF", &details.unresolved_sf),
                    ("ambiguous SF", &details.ambiguous_sf),
                    ("filtered SF", &details.filtered_sf),
                    ("files without regions", &details.no_regions),
                    ("unattributable functions", &details.unattributable),
                ] {
                    if !items.is_empty() {
                        eprintln!(
                            "{label}: {} ({})",
                            items.len(),
                            items
                                .iter()
                                .take(5)
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(" | ")
                        );
                    }
                }
                summary
            };
            println!(
                "imported {} hits across {} tests at revision {}",
                summary.records, summary.tests, summary.revision
            );
            Ok(())
        }
        CoverageCmd::Select { change, path, json } => {
            let root = std::env::current_dir()?.join(&path);
            let root = root.canonicalize().unwrap_or(root);
            let sel = phronesis_mcp::coverage::select::select(&root, change.as_deref())?;
            if json {
                println!("{}", phronesis_mcp::coverage::select::render_json(&sel));
            } else {
                print!("{}", phronesis_mcp::coverage::select::render_table(&sel));
            }
            Ok(())
        }
    }
}
