use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};

use phronesis_coverage::HitRecord;

use crate::graph::{self, Edge};

use super::{CoverageReport, CoverageStatus};

struct ParsedObservationSites {
    sites: Vec<(phronesis_coverage::region_map::FunctionSite, Option<String>)>,
    branches: Vec<phronesis_coverage::region_map::BranchSite>,
    async_items: HashSet<String>,
}

fn parse_observation_sites(
    root: &Path,
    file: &str,
    source: &str,
) -> anyhow::Result<ParsedObservationSites> {
    if file.ends_with(".rs") {
        let parsed = phronesis_coverage::region_map::extract_rust_observation_sites(source)?;
        return Ok(ParsedObservationSites {
            sites: parsed
                .functions
                .into_iter()
                .map(|site| (site.region, Some(site.graph_item_path)))
                .collect(),
            branches: parsed.branches,
            async_items: parsed.async_items,
        });
    }
    let sites = if file.ends_with(".go") {
        crate::coverage::language::go::function_sites(root, file, source)?
    } else {
        phronesis_coverage::region_map::extract_function_sites_for(file, source)?
    };
    Ok(ParsedObservationSites {
        sites: sites.into_iter().map(|site| (site, None)).collect(),
        branches: Vec::new(),
        async_items: HashSet::new(),
    })
}

/// Resolve parsed source sites to graph identities once per file. Counts are
/// made before inspecting coverage hits so an ordinal sibling cannot leave
/// one source site looking like the unique graph definition.
pub(super) fn map_site_targets(
    file: &str,
    module: &str,
    sites: &[(phronesis_coverage::region_map::FunctionSite, Option<String>)],
    functions: &BTreeSet<String>,
) -> BTreeMap<String, String> {
    let mut target_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut candidates = Vec::with_capacity(sites.len());
    let mut go_identities = BTreeMap::new();
    if file.ends_with(".go") {
        for function in functions {
            let key = crate::coverage::language::go::region_item(function);
            match go_identities.entry(key) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(Some(function.clone()));
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    entry.insert(None);
                }
            }
        }
    }
    for (site, graph_item_path) in sites {
        let candidate = graph_item_path.as_ref().map_or_else(
            || source_site_identity(file, module, &site.item_path),
            |item_path| format!("{module}::{item_path}"),
        );
        let function = if file.ends_with(".go") {
            go_identities.get(&candidate).and_then(Clone::clone)
        } else {
            functions
                .contains(&candidate)
                .then_some(candidate.clone())
                .or_else(|| {
                    let base = strip_region_ordinal(&candidate)?;
                    functions.contains(&base).then_some(base)
                })
        };
        if let Some(function) = function {
            *target_counts.entry(function.clone()).or_default() += 1;
            candidates.push((site.item_path.clone(), function));
        }
    }
    candidates
        .into_iter()
        .filter(|(_, function)| target_counts.get(function) == Some(&1))
        .collect()
}

fn source_site_identity(file: &str, module: &str, item_path: &str) -> String {
    if file.ends_with(".go") {
        return item_path.to_string();
    }
    if file.ends_with(".lua") {
        return format!("{module}.{}", item_path.replace("::", "."));
    }
    format!("{module}::{item_path}")
}

fn strip_region_ordinal(identity: &str) -> Option<String> {
    let (parent, leaf) = identity.rsplit_once("::").unwrap_or(("", identity));
    let (name, ordinal) = leaf.rsplit_once('.')?;
    if name.is_empty() || !ordinal.parse::<u32>().is_ok_and(|value| value >= 2) {
        return None;
    }
    let mut base = String::with_capacity(identity.len() - ordinal.len() - 1);
    if !parent.is_empty() {
        base.push_str(parent);
        base.push_str("::");
    }
    base.push_str(name);
    Some(base)
}

pub(super) fn observations_for_functions(
    root: &Path,
    targets: &BTreeSet<String>,
    edges: &[Edge],
    index: Option<&graph::sync::Index>,
    mut coverage: CoverageReport,
    hits: &[HitRecord],
    head: Option<&str>,
) -> (CoverageStatus, BTreeMap<String, BTreeSet<(String, String)>>) {
    if coverage.status != CoverageStatus::Current {
        return (coverage.status, BTreeMap::new());
    }
    let Some(revision) = head else {
        return (CoverageStatus::Unavailable, BTreeMap::new());
    };
    let mut modules_by_file: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for edge in edges
        .iter()
        .filter(|edge| edge.p == "declares_module" && edge.a.len() == 2)
    {
        modules_by_file
            .entry(&edge.a[0])
            .or_default()
            .insert(&edge.a[1]);
    }
    let mut definitions: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for edge in edges
        .iter()
        .filter(|edge| edge.p == "defines_fn" && edge.a.len() == 2)
    {
        if targets.contains(&edge.a[1]) {
            definitions.entry(&edge.a[1]).or_default().push(&edge.a[0]);
        }
    }
    let mut functions_by_file: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (function, files) in definitions {
        if files.len() == 1 {
            functions_by_file
                .entry(files[0].to_string())
                .or_default()
                .insert(function.to_string());
        }
    }
    let hits_by_file: BTreeMap<&str, Vec<&HitRecord>> =
        hits.iter().fold(BTreeMap::new(), |mut map, hit| {
            map.entry(hit.file.as_str()).or_default().push(hit);
            map
        });
    functions_by_file.retain(|file, _| hits_by_file.contains_key(file.as_str()));
    let changed_files = source_content_differs_from_head(
        root,
        &functions_by_file.keys().cloned().collect::<Vec<_>>(),
        revision,
    );
    let mut matches: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for (file, functions) in functions_by_file {
        if !index.is_some_and(|index| index.entries.contains_key(&file)) {
            coverage.status = CoverageStatus::Unavailable;
            continue;
        }
        if changed_files.contains(&file) {
            coverage.status = CoverageStatus::Stale;
            continue;
        }
        let Ok(path) = crate::security::resolve_safe_path(&file, root) else {
            coverage.status = CoverageStatus::Unavailable;
            continue;
        };
        let Ok(metadata) = std::fs::metadata(&path) else {
            coverage.status = CoverageStatus::Unavailable;
            continue;
        };
        if !metadata.is_file() || metadata.len() > crate::security::max_file_bytes() {
            coverage.status = CoverageStatus::Unavailable;
            continue;
        }
        let Ok(source) = crate::security::read_file_capped(&path) else {
            coverage.status = CoverageStatus::Unavailable;
            continue;
        };
        if source.len() as u64 != metadata.len() {
            coverage.status = CoverageStatus::Unavailable;
            continue;
        }
        if !index.is_some_and(|index| {
            index.entries.get(&file) == Some(&graph::sync::hash_bytes(source.as_bytes()))
        }) {
            coverage.status = CoverageStatus::Stale;
            continue;
        }
        let parsed = parse_observation_sites(root, &file, &source);
        let Ok(ParsedObservationSites {
            sites,
            branches,
            async_items,
        }) = parsed
        else {
            coverage.status = CoverageStatus::Unavailable;
            continue;
        };
        let Some(modules) = modules_by_file.get(file.as_str()) else {
            coverage.status = CoverageStatus::Unavailable;
            continue;
        };
        let Some(module) = (modules.len() == 1)
            .then(|| modules.iter().next().copied())
            .flatten()
        else {
            coverage.status = CoverageStatus::Unavailable;
            continue;
        };
        let site_targets = map_site_targets(&file, module, &sites, &functions);
        let async_targets: HashSet<_> = async_items
            .iter()
            .filter_map(|item| site_targets.get(item))
            .collect();

        let mut regions: BTreeMap<String, Option<(String, u64, u64)>> = BTreeMap::new();
        for (site, _) in &sites {
            if let Some(function) = site_targets.get(&site.item_path) {
                insert_region(
                    &mut regions,
                    site.region_id(&file),
                    function,
                    site.start_line,
                    site.end_line,
                );
            }
        }
        for branch in &branches {
            if let Some(function) = site_targets.get(&branch.function) {
                insert_region(
                    &mut regions,
                    branch.region_id(&file),
                    function,
                    branch.start_line,
                    branch.end_line,
                );
            }
        }
        if let Some(file_hits) = hits_by_file.get(file.as_str()) {
            for hit in file_hits {
                if !observation_record_eligible(hit) || head != Some(hit.revision.as_str()) {
                    continue;
                }
                if let Some(Some((function, start_line, end_line))) = regions.get(&hit.region)
                    && hit.start_line <= *end_line
                    && hit.end_line >= *start_line
                {
                    // Old cargo-llvm-cov hits may describe only the constructor.
                    // A current revision and matching span cannot disambiguate
                    // that case, including for branches in a one-line method.
                    if async_targets.contains(function)
                        && hit.tool.split('+').next() == Some("cargo-llvm-cov")
                        && hit.tool != "cargo-llvm-cov+body-v1"
                    {
                        continue;
                    }
                    matches
                        .entry(hit.test.clone())
                        .or_default()
                        .insert((function.clone(), hit.region.clone()));
                }
            }
        }
    }
    (coverage.status, matches)
}

pub(super) fn observation_record_eligible(record: &HitRecord) -> bool {
    matches!(record.hit_kind.as_str(), "region" | "branch") && !record.tool.contains("+unverified")
}

fn insert_region(
    regions: &mut BTreeMap<String, Option<(String, u64, u64)>>,
    region: String,
    function: &str,
    start_line: u64,
    end_line: u64,
) {
    match regions.entry(region) {
        std::collections::btree_map::Entry::Vacant(entry) => {
            entry.insert(Some((function.to_string(), start_line, end_line)));
        }
        std::collections::btree_map::Entry::Occupied(mut entry) => {
            entry.insert(None);
        }
    }
}

fn source_content_differs_from_head(
    root: &Path,
    paths: &[String],
    revision: &str,
) -> BTreeSet<String> {
    let mut changed = BTreeSet::new();
    for batch in path_batches(paths) {
        if batch.is_empty() {
            continue;
        }
        let mut tree_args = vec!["--literal-pathspecs", "ls-tree", "-rz", revision, "--"];
        tree_args.extend(batch.iter().map(String::as_str));
        let Some(tree_bytes) = git_output_bounded(root, &tree_args) else {
            changed.extend(batch.iter().cloned());
            continue;
        };
        let mut head_blobs = BTreeMap::new();
        for entry in tree_bytes
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
        {
            let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
                continue;
            };
            let metadata = &entry[..tab];
            let path = &entry[tab + 1..];
            let fields: Vec<&[u8]> = metadata.split(|byte| *byte == b' ').collect();
            if fields.len() == 3 && fields[1] == b"blob" {
                head_blobs.insert(
                    String::from_utf8_lossy(path).into_owned(),
                    String::from_utf8_lossy(fields[2]).into_owned(),
                );
            }
        }
        let mut hash_args = vec!["hash-object", "--no-filters", "--"];
        hash_args.extend(batch.iter().map(String::as_str));
        let Some(worktree_bytes) = git_output_bounded(root, &hash_args) else {
            changed.extend(batch.iter().cloned());
            continue;
        };
        let worktree_text = String::from_utf8_lossy(&worktree_bytes);
        let worktree_hashes: Vec<&str> = worktree_text.lines().collect();
        if worktree_hashes.len() != batch.len() {
            changed.extend(batch.iter().cloned());
            continue;
        }
        for (path, worktree_hash) in batch.iter().zip(worktree_hashes) {
            if head_blobs.get(path).map(String::as_str) != Some(worktree_hash) {
                changed.insert(path.clone());
            }
        }
    }
    changed
}

pub(super) fn path_batches(paths: &[String]) -> Vec<&[String]> {
    const MAX_ARGUMENTS: usize = 8;
    const MAX_PATH_BYTES: usize = 1024;
    let mut batches = Vec::new();
    let mut start = 0;
    while start < paths.len() {
        let mut end = start;
        let mut bytes = 0usize;
        while end < paths.len() && end - start < MAX_ARGUMENTS {
            let next = paths[end].len();
            if end > start && bytes.saturating_add(next) > MAX_PATH_BYTES {
                break;
            }
            bytes = bytes.saturating_add(next);
            end += 1;
        }
        batches.push(&paths[start..end]);
        start = end;
    }
    batches
}

fn git_output_bounded(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut child = Command::new("git")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Err(_) => break None,
        }
    };
    if !status.is_some_and(|status| status.success()) {
        return None;
    }
    let mut output = Vec::new();
    std::io::Read::read_to_end(&mut child.stdout.take()?, &mut output).ok()?;
    Some(output)
}
