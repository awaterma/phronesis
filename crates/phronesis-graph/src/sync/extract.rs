//! Per-file extraction routing and the Rust-only ownership enrichment that
//! rides alongside it.

use crate as graph;
use crate::extract::{
    DEFAULT_WATCHLIST, RustExtractOptions, extract_rust_at_module_with_ownership,
    extract_rust_file_in_test_module, module_path,
};
use crate::helm3;
use crate::model::Edge;
use crate::ownership;
use crate::ownership::config::OwnershipConfig;
use crate::ownership::provider::{
    AnalysisTrigger, OwnershipEvidenceProvider, OwnershipFunction, RustAnalyzerProvider,
    failure_report, incremental_stale_report,
};
use crate::unit::{UnitContext, UnitMap};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub(super) struct IncludedRustModule {
    pub(super) module: String,
    pub(super) unit: UnitContext,
    pub(super) owner: String,
    pub(super) parent_module: String,
    pub(super) name: String,
    pub(super) test_only: bool,
}

/// Compare the saved external module edges with the current declarations.
pub(super) fn module_targets_match(
    existing: &[Edge],
    current: &BTreeMap<String, IncludedRustModule>,
) -> bool {
    let existing = existing
        .iter()
        .filter(|edge| edge.p == "rust_module_target")
        .filter_map(|edge| match edge.a.as_slice() {
            [owner, parent, name, target] => {
                Some((owner.clone(), parent.clone(), name.clone(), target.clone()))
            }
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let current = current
        .iter()
        .map(|(target, included)| {
            (
                included.owner.clone(),
                included.parent_module.clone(),
                included.name.clone(),
                target.clone(),
            )
        })
        .collect::<BTreeSet<_>>();
    existing == current
}

/// Preserve compilation context and test-only gates that the four columns
/// of `rust_module_target` cannot represent. Ordered maps keep the hash stable.
pub(super) fn module_context_hash(current: &BTreeMap<String, IncludedRustModule>) -> u64 {
    fn append(output: &mut String, value: &str) {
        output.push_str(&value.len().to_string());
        output.push(':');
        output.push_str(value);
        output.push(';');
    }

    let mut canonical = String::new();
    for (target, included) in current {
        for value in [
            target.as_str(),
            included.owner.as_str(),
            included.parent_module.as_str(),
            included.name.as_str(),
            included.module.as_str(),
            included.unit.id.as_str(),
            included.unit.module_base.as_str(),
        ] {
            append(&mut canonical, value);
        }
        append(
            &mut canonical,
            if included.test_only { "test" } else { "normal" },
        );
        for (name, unit) in &included.unit.siblings {
            append(&mut canonical, name);
            append(&mut canonical, unit);
        }
        append(&mut canonical, "end");
    }
    super::hash_content(&canonical)
}

/// Resolve external `#[path = "…"] mod name;` files to the module identity
/// Rust actually compiles them under. Only parser-confirmed module items and
/// tracked in-repository targets (including the buffer) participate.
/// Conflicting inclusions are omitted rather than assigned an arbitrary owner.
pub(super) fn rust_path_inclusions(
    root: &Path,
    files: &[String],
    units: &UnitMap,
    overlay: Option<(&str, &str)>,
) -> BTreeMap<String, IncludedRustModule> {
    let mut candidates: BTreeMap<String, Vec<IncludedRustModule>> = BTreeMap::new();
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    // Parse every owner once. Parent test-only context is propagated below
    // over this small inclusion map rather than reparsing the source tree.
    for owner in files.iter().filter(|file| file.ends_with(".rs")) {
        collect_owner_inclusions(
            root,
            &canonical_root,
            owner,
            units,
            files,
            overlay,
            &mut candidates,
        );
    }
    let mut included = candidates
        .into_iter()
        .filter_map(|(path, mut owners)| (owners.len() == 1).then(|| (path, owners.remove(0))))
        .collect::<BTreeMap<_, _>>();
    let mut test_only_files = included
        .iter()
        .filter(|(_, module)| module.test_only)
        .map(|(path, _)| path.clone())
        .collect::<BTreeSet<_>>();
    loop {
        let next = included
            .iter()
            .filter(|(_, module)| module.test_only || test_only_files.contains(&module.owner))
            .map(|(path, _)| path.clone())
            .collect::<BTreeSet<_>>();
        if next == test_only_files {
            break;
        }
        test_only_files = next;
    }
    for (path, module) in &mut included {
        module.test_only = test_only_files.contains(path);
    }
    included
}

/// Record external module declarations and their exact in-repository targets.
fn collect_owner_inclusions(
    root: &Path,
    canonical_root: &Path,
    owner: &str,
    units: &UnitMap,
    files: &[String],
    overlay: Option<(&str, &str)>,
    candidates: &mut BTreeMap<String, Vec<IncludedRustModule>>,
) {
    use phronesis_syntax::parsed::ParsedFile;

    let content = match overlay {
        Some((path, buffer)) if path == owner => std::borrow::Cow::Borrowed(buffer),
        _ => {
            let Ok(contents) = std::fs::read_to_string(root.join(owner)) else {
                return;
            };
            std::borrow::Cow::Owned(contents)
        }
    };
    let Some(ParsedFile::Rust { tree, source }) = ParsedFile::parse_rust(&content) else {
        return;
    };
    let unit = units.context_for(owner);
    let owner_module = module_path(owner, &unit);
    let owner_test_only =
        crate::extract::has_inner_test_cfg_attribute(tree.root_node(), source.as_bytes());

    struct InclusionContext<'a> {
        root: &'a Path,
        canonical_root: &'a Path,
        owner: &'a str,
        owner_module: &'a str,
        unit: &'a UnitContext,
        units: &'a UnitMap,
        files: &'a [String],
        buffer_parent: Option<&'a Path>,
        source: &'a str,
    }

    fn visit(
        context: &InclusionContext<'_>,
        node: tree_sitter::Node<'_>,
        inline_path: &mut Vec<String>,
        inherited_test: bool,
        candidates: &mut BTreeMap<String, Vec<IncludedRustModule>>,
    ) {
        if node.kind() == "mod_item" {
            let Some(name_node) = node.child_by_field_name("name") else {
                return;
            };
            let Ok(name) = name_node.utf8_text(context.source.as_bytes()) else {
                return;
            };
            let mut own_test = false;
            let mut previous = node.prev_named_sibling();
            while let Some(sibling) = previous {
                if sibling.kind() == "attribute_item" {
                    own_test |= sibling
                        .utf8_text(context.source.as_bytes())
                        .ok()
                        .is_some_and(crate::extract::is_test_cfg_attribute);
                    previous = sibling.prev_named_sibling();
                } else if matches!(sibling.kind(), "line_comment" | "block_comment") {
                    previous = sibling.prev_named_sibling();
                } else {
                    break;
                }
            }
            let body = node.child_by_field_name("body");
            let inner_test = body.is_some_and(|body| {
                crate::extract::has_inner_test_cfg_attribute(body, context.source.as_bytes())
            });
            let module_test = inherited_test || own_test || inner_test;
            if let Some(body) = body {
                inline_path.push(name.to_string());
                let mut cursor = body.walk();
                for child in body.named_children(&mut cursor) {
                    visit(context, child, inline_path, module_test, candidates);
                }
                inline_path.pop();
            } else {
                let path_literal = path_attribute_literal(node, context.source);
                let mut base = if path_literal.is_some() && inline_path.is_empty() {
                    Path::new(context.owner)
                        .parent()
                        .unwrap_or_else(|| Path::new(""))
                        .to_path_buf()
                } else {
                    module_directory(context.owner)
                };
                base.extend(inline_path.iter());
                let target = if let Some(literal) = path_literal {
                    resolve_module_path(
                        context.root,
                        context.canonical_root,
                        &base.join(literal),
                        context.files,
                        context.buffer_parent,
                    )
                } else {
                    resolve_module_file(context.files, &base, name)
                };
                if let Some(target) = target {
                    let parent_module = std::iter::once(context.owner_module)
                        .chain(inline_path.iter().map(String::as_str))
                        .collect::<Vec<_>>()
                        .join("::");
                    let (module, included_unit) = if path_literal.is_some() {
                        (format!("{parent_module}::{name}"), context.unit.clone())
                    } else {
                        let target_unit = context.units.context_for(&target);
                        (module_path(&target, &target_unit), target_unit)
                    };
                    candidates
                        .entry(target.clone())
                        .or_default()
                        .push(IncludedRustModule {
                            module,
                            unit: included_unit,
                            owner: context.owner.to_string(),
                            parent_module,
                            name: name.to_string(),
                            test_only: module_test,
                        });
                }
            }
            return;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            visit(context, child, inline_path, inherited_test, candidates);
        }
    }

    let context = InclusionContext {
        root,
        canonical_root,
        owner,
        owner_module: &owner_module,
        unit: &unit,
        units,
        files,
        buffer_parent: overlay.and_then(|(file, _)| Path::new(file).parent()),
        source: &source,
    };
    let mut cursor = tree.root_node().walk();
    for child in tree.root_node().named_children(&mut cursor) {
        visit(
            &context,
            child,
            &mut Vec::new(),
            owner_test_only,
            candidates,
        );
    }
}

fn module_directory(owner: &str) -> PathBuf {
    let path = Path::new(owner);
    let mut dir = path.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
    if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
        && !matches!(stem, "lib" | "main" | "mod" | "")
    {
        dir.push(stem);
    }
    dir
}

/// Both forms must compete against the same sorted discovery set, including
/// any first-save buffer. An extra disk check would drop that candidate.
fn resolve_module_file(files: &[String], base: &Path, name: &str) -> Option<String> {
    let candidates = [
        base.join(format!("{name}.rs")),
        base.join(name).join("mod.rs"),
    ];
    let mut found = candidates
        .into_iter()
        .filter_map(|candidate| candidate.to_str().map(|path| path.replace('\\', "/")))
        .filter(|candidate| files.binary_search(candidate).is_ok());
    let target = found.next()?;
    found.next().is_none().then_some(target)
}

/// Canonicalize the existing prefix so an explicit path can name a buffer
/// whose file (or enclosing directory) has yet to be created. Only a target
/// in the tracked set may contribute an inclusion or change test ownership.
fn resolve_module_path(
    root: &Path,
    canonical_root: &Path,
    path: &Path,
    files: &[String],
    buffer_parent: Option<&Path>,
) -> Option<String> {
    let path = root.join(path);
    let existing = path.ancestors().find(|p| p.exists())?;
    let mut target = existing.canonicalize().ok()?;
    for part in path.strip_prefix(existing).ok()?.components() {
        if part == std::path::Component::ParentDir {
            // Only the validated buffer's own parent directories are known
            // to appear on write. Never collapse an arbitrary missing/..
            // or let an unresolved path step above the repository.
            let dir = target.strip_prefix(canonical_root).ok()?;
            if dir.as_os_str().is_empty() || !buffer_parent?.starts_with(dir) {
                return None;
            }
            target.pop();
        } else {
            target.push(part);
        }
    }
    let relative = target
        .strip_prefix(canonical_root)
        .ok()?
        .to_str()?
        .replace('\\', "/");
    files.binary_search(&relative).ok()?;
    Some(relative)
}

/// The string literal of a `#[path = "…"]` attribute on a module item, from
/// either an outer attribute preceding it or an inner one.
fn path_attribute_literal<'s>(node: tree_sitter::Node<'_>, source: &'s str) -> Option<&'s str> {
    let mut attributes = Vec::new();
    let mut previous = node.prev_sibling();
    while let Some(sibling) = previous {
        match sibling.kind() {
            "attribute_item" => attributes.push(sibling),
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        previous = sibling.prev_sibling();
    }
    let mut children = node.walk();
    attributes.extend(
        node.named_children(&mut children)
            .filter(|child| child.kind() == "attribute_item"),
    );
    attributes.iter().find_map(|attribute| {
        attribute
            .utf8_text(source.as_bytes())
            .ok()?
            .strip_prefix("#[path")?
            .split_once('=')
            .map(|(_, value)| value)?
            .trim()
            .strip_suffix(']')?
            .trim()
            .strip_prefix('"')?
            .strip_suffix('"')
    })
}

fn chart_for(root: &Path, rel: &str, files: &[String]) -> Option<(String, String)> {
    files
        .iter()
        .filter(|file| file.ends_with("Chart.yaml") || file.ends_with("Chart.yml"))
        .filter_map(|file| {
            let directory = file.rsplit_once('/').map_or("", |(directory, _)| directory);
            if !rel.starts_with(directory) {
                return None;
            }
            let body = std::fs::read_to_string(root.join(file)).ok()?;
            let value: serde_norway::Value = serde_norway::from_str(&body).ok()?;
            let name = value.get("name")?.as_str()?.to_string();
            Some((directory.to_string(), name))
        })
        .max_by_key(|(directory, _)| directory.len())
}

/// Everything `extract_one` needs beyond the file itself, assembled once per
/// pass by the caller.
pub(super) struct ExtractOneParams<'a> {
    pub(super) root: &'a Path,
    pub(super) rel: &'a str,
    pub(super) content: &'a str,
    pub(super) units: &'a UnitMap,
    pub(super) files: &'a [String],
    pub(super) cue_index: Option<&'a graph::cue::PackageIndex>,
    pub(super) java_project: Option<&'a graph::java::project::Project>,
    pub(super) rust_inclusions: &'a BTreeMap<String, IncludedRustModule>,
    /// Loaded **once per pass** by the caller, never per file: it is one read
    /// of `.phronesis/graph.toml`, and re-reading it for every tracked file
    /// would turn a rebuild into thousands of redundant stats and reads. Only
    /// the Rust arm consumes it — the enrichment is Rust-only in Phase One.
    pub(super) ownership: &'a OwnershipConfig,
}

/// Stamp the Helm chart identity onto `unit`.
fn helm_unit_for(chart_root: &str, mut unit: UnitContext) -> UnitContext {
    let chart_identity = if chart_root.is_empty() {
        "project"
    } else {
        chart_root
    };
    unit.id = format!("helm3:{chart_identity}");
    unit
}

/// A CUE unit named after the module `rel` belongs to.
fn cue_unit_for(root: &Path, rel: &str) -> UnitContext {
    let mut cue_unit = UnitContext::unnamed_for(graph::unit::LANG_CUE);
    cue_unit.id = format!("cue:{}", graph::cue::discover_module(root, rel));
    cue_unit
}

/// `unit` with every tracked file attached, for extractors that resolve
/// cross-file references.
fn with_tracked_files(files: &[String], mut unit: UnitContext) -> UnitContext {
    unit.files = files.to_vec();
    unit
}

/// `unit` with every tracked file attached as Lua resolution candidates.
fn with_lua_files(files: &[String], mut unit: UnitContext) -> UnitContext {
    unit.lua_files = files.to_vec();
    unit
}

/// Route one file to the extractor for its language.
pub(super) fn extract_one(params: ExtractOneParams<'_>) -> graph::extract::Extracted {
    let ExtractOneParams {
        root,
        rel,
        content,
        units,
        files,
        cue_index,
        java_project,
        rust_inclusions,
        ownership,
    } = params;
    let inclusion = rust_inclusions.get(rel);
    let unit = inclusion
        .map(|included| included.unit.clone())
        .unwrap_or_else(|| units.context_for(rel));
    // Helm owns templated YAML beneath a chart's templates/ tree. Extension
    // alone is insufficient: routing such a file through generic YAML first
    // would either misparse Go actions or silently discard the file.
    if matches!(graph::unit::lang_of_path(rel), Some(graph::unit::LANG_YAML))
        && rel.contains("/templates/")
        && content.contains("{{")
        && let Some((chart_root, _chart_name)) = chart_for(root, rel, files)
    {
        let helm_unit = helm_unit_for(
            &chart_root,
            UnitContext::unnamed_for(graph::unit::LANG_HELM3),
        );
        return helm3::extract_helm3(rel, content, &helm_unit, Some(&chart_root));
    }
    match graph::unit::lang_of_path(rel) {
        Some(graph::unit::LANG_JAVA) => java_project
            .map_or_else(graph::extract::Extracted::unparseable, |project| {
                project.extract(rel)
            }),
        Some(graph::unit::LANG_PYTHON) => graph::python::extract_python(rel, content, &unit),
        Some(graph::unit::LANG_TYPESCRIPT) => {
            graph::typescript::extract_typescript(rel, content, &unit)
        }
        Some(graph::unit::LANG_SWIFT) => graph::swift::extract_swift(rel, content, &unit),
        Some(graph::unit::LANG_LUA) => {
            graph::lua::extract_lua(rel, content, &with_lua_files(files, unit))
        }
        Some(graph::unit::LANG_RHAI) => graph::rhai::extract_rhai(rel, content, &unit),
        Some(graph::unit::LANG_CUE) => {
            if let Some(index) = cue_index {
                graph::cue::extract_cue_with_index(
                    rel,
                    content,
                    &cue_unit_for(root, rel),
                    Some(index),
                )
            } else {
                graph::cue::extract_cue_at_root(root, rel, content)
            }
        }
        Some(graph::unit::LANG_HELM3) => {
            if let Some((chart_root, _chart_name)) = chart_for(root, rel, files) {
                let helm_unit = helm_unit_for(&chart_root, unit);
                helm3::extract_helm3(rel, content, &helm_unit, Some(&chart_root))
            } else {
                helm3::extract_helm3(rel, content, &unit, None)
            }
        }
        Some(graph::unit::LANG_JSON) => {
            graph::json_extractor::extract_json(rel, content, &with_tracked_files(files, unit))
        }
        Some(graph::unit::LANG_YAML) => {
            graph::yaml::extract_yaml(rel, content, &with_tracked_files(files, unit))
        }
        // Ownership enrichment rides the tree this call already parses (§7.1,
        // D13) and is gated inside the extractor on `enabled` plus
        // `matches(rel)`. `rel` comes from `tracked_files`, so include/exclude
        // filter that walk rather than performing one of their own (D16) — an
        // independent walk would index files the freshness check can never
        // match, which is drift nothing heals.
        _ if inclusion.is_some_and(|included| included.test_only) => {
            extract_rust_file_in_test_module(
                rel,
                content,
                &RustExtractOptions {
                    watchlist: DEFAULT_WATCHLIST,
                    unit: &unit,
                    module_override: inclusion.map(|included| included.module.as_str()),
                    ownership,
                },
            )
        }
        _ => extract_rust_at_module_with_ownership(
            rel,
            content,
            DEFAULT_WATCHLIST,
            &unit,
            inclusion.map(|included| included.module.as_str()),
            ownership,
        ),
    }
}

/// The functions a compiler-aware provider would be asked about.
///
/// Read back off the freshly extracted base set rather than recomputed, so the
/// ids are byte-identical to the ones `ownership_site_in_function` embeds and
/// `defines_fn` declares — reconstructing them here would be the second
/// identity scheme §5.1 forbids. Only site-bearing functions are included:
/// a status edge for a function the query surface never groups is invisible
/// evidence, and the volume would otherwise scale with the whole repository.
fn ownership_subjects(base: &[Edge]) -> Vec<OwnershipFunction> {
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut out = Vec::new();
    for edge in base
        .iter()
        .filter(|edge| !edge.d && edge.p == ownership::OWNERSHIP_SITE_IN_FUNCTION)
    {
        let Some(function) = edge.a.get(1) else {
            continue;
        };
        if seen.insert((function.clone(), edge.src.clone())) {
            out.push(OwnershipFunction::new(function, &edge.src));
        }
    }
    out
}

/// Run the compiler-aware provider, if this run may have one at all.
///
/// Returns the status edges to append and the run's diagnostics. A provider
/// failure is turned into explicit `failed` observations rather than an error:
/// §8.1 requires the AST extractor to stay usable with no working provider,
/// and a rebuild that aborted on a missing optional tool would make opting in
/// strictly worse than staying out.
pub(super) fn compiler_evidence(
    root: &Path,
    ownership: &OwnershipConfig,
    base: &[Edge],
) -> (Vec<Edge>, Vec<String>) {
    // `for_rebuild` yields `None` for every trigger but this one, so the hook,
    // hydration, and incremental paths have no provider value to call at all
    // (§8.2). Naming the trigger here is the whole enforcement mechanism.
    let Some(provider) =
        RustAnalyzerProvider::for_rebuild(ownership, AnalysisTrigger::ExplicitRebuild)
    else {
        return (Vec::new(), Vec::new());
    };
    let functions = ownership_subjects(base);
    let report = match provider.analyze(root, &functions) {
        Ok(report) => report,
        Err(error) => {
            tracing::warn!("ownership provider failed, recording explicit status: {error}");
            failure_report(&functions, &error)
        }
    };
    (report.to_edges(), report.diagnostics())
}

/// D9: mark this file's compiler evidence stale after an incremental edit.
///
/// The AST edges for the file are re-extracted normally by the same save; only
/// the compiler generation is invalidated, because no provider may run on this
/// path (§8.2) and carrying the previous rebuild's conclusions forward would
/// present them as describing bytes they never saw.
///
/// The edges are appended *after* compaction and carry the file as `src`, so
/// they replace whatever compiler status the last rebuild left for it.
pub(super) fn incremental_compiler_staleness(
    ownership: &OwnershipConfig,
    file_path: &str,
) -> Vec<Edge> {
    if !file_path.ends_with(".rs") || !ownership.enabled || !ownership.matches(file_path) {
        return Vec::new();
    }
    incremental_stale_report(file_path).to_edges()
}
