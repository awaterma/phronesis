//! The per-save and full-rebuild pipelines: extract, compact, derive,
//! persist, then stamp the index and reconcile bindings.

use super::extract::{
    ExtractOneParams, IncludedRustModule, compiler_evidence, extract_one,
    incremental_compiler_staleness, module_context_hash, module_targets_match,
    rust_path_inclusions,
};
use super::index::{
    admit_rust_buffer, builtin_pack_hashes, context_input_files, decision_input_files, is_tracked,
    load_index, pack_input_files, save_index, tracked_files,
};
use super::rules::{
    migrate_graph_rule_predicates, reconcile_bindings_best_effort, rule_predicate_edges,
};
use super::{
    GRAPH_FORMAT, Index, PerFileResolution, SaveOutcome, hash_content, index_path,
    load_resolution_stats, save_resolution_stats,
};
use crate as graph;
use crate::derive::{canonicalize_function_edges, derive_all};
use crate::model::Edge;
use crate::ownership;
use crate::store;
use crate::unit::UnitMap;
use crate::{NoopPackGraphProvider, PackGraphProvider, PackGraphSnapshot, PackSource};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Reject a `tested_by` edge whose target is not a canonical `defines_fn`
/// identity.
fn check_tested_by_targets(base: &[Edge]) -> std::io::Result<()> {
    let definition_ids = base
        .iter()
        .filter(|edge| !edge.d && edge.p == "defines_fn")
        .filter_map(|edge| edge.a.get(1))
        .collect::<BTreeSet<_>>();
    if let Some(invalid) = base.iter().find(|edge| {
        !edge.d
            && edge.p == "tested_by"
            && edge
                .a
                .first()
                .is_none_or(|target| !definition_ids.contains(target))
    }) {
        return Err(std::io::Error::other(format!(
            "tested_by target is not a canonical defines_fn identity: {:?}",
            invalid.a.first()
        )));
    }
    Ok(())
}

/// Read the graph back and confirm the counts written are the counts stored.
///
/// Returns the content hash of the bytes read back, which the caller records
/// in the index so freshness can later prove the graph file is still exactly
/// what this write produced.
fn verify_persisted(path: &Path, n_base: usize, n_derived: usize) -> std::io::Result<u64> {
    let body = std::fs::read_to_string(path)?;
    let persisted = graph::model::parse_jsonl(&body).0;
    let persisted_base = persisted.iter().filter(|edge| !edge.d).count();
    let persisted_derived = persisted.len().saturating_sub(persisted_base);
    if (persisted_base, persisted_derived) != (n_base, n_derived) {
        return Err(std::io::Error::other(format!(
            "graph persistence verification failed: wrote {n_base} base/{n_derived} derived, read {persisted_base} base/{persisted_derived} derived"
        )));
    }
    Ok(hash_content(&body))
}

/// What `persist` wrote: edge counts, call-resolution totals, and the graph
/// file's content hash for the index.
struct Persisted {
    base: usize,
    derived: usize,
    unresolved: usize,
    ambiguous: usize,
    per_file: PerFileResolution,
    graph_hash: u64,
}

/// Stamp the written graph's hash into `index`. Callers save the index only
/// after the graph write, so a crash between the two leaves the old hash —
/// which no longer matches — and the graph reads as stale, never as fresh.
fn record_graph_hash(index: &mut Index, graph_hash: u64) {
    index
        .entries
        .insert(store::GRAPH_REL_PATH.to_string(), graph_hash);
}

/// Recompute derived edges over `base` and persist both sets.
///
/// `saved_file` is the file an incremental save re-extracted. Its raw edges
/// are canonicalized afresh, so its breakdown replaces its sidecar entry.
/// Other files' stored edges were canonical at the last rebuild; they are
/// counted here only if the save removed their target (a stored edge that no
/// longer matches), so their counts are added to the entries kept from that
/// rebuild. The returned totals are the sums over the merged breakdown, as
/// they are after a rebuild.
fn persist(
    root: &Path,
    mut base: Vec<Edge>,
    saved_file: Option<&str>,
) -> std::io::Result<Persisted> {
    let (mut unresolved, mut ambiguous, mut per_file) = canonicalize_function_edges(&mut base);
    if let Some(saved_file) = saved_file {
        let mut merged = load_resolution_stats(root).unwrap_or_default();
        merged.remove(saved_file);
        for (file, (u, a)) in per_file {
            let entry = merged.entry(file).or_default();
            entry.0 += u;
            entry.1 += a;
        }
        unresolved = merged.values().map(|(u, _)| u).sum();
        ambiguous = merged.values().map(|(_, a)| a).sum();
        per_file = merged;
    }
    check_tested_by_targets(&base)?;
    let derived = derive_all(&base);
    let (n_base, n_derived) = (base.len(), derived.len());
    let all = {
        let mut all = base;
        all.extend(derived);
        all
    };
    let path = store::graph_path(root);
    store::write_atomic(&path, &all)?;
    let graph_hash = verify_persisted(&path, n_base, n_derived)?;
    save_resolution_stats(root, &per_file)?;
    Ok(Persisted {
        base: n_base,
        derived: n_derived,
        unresolved,
        ambiguous,
        per_file,
        graph_hash,
    })
}

/// Whether editing `file_path` invalidates the data-contract edges.
///
/// Those edges are attributed to `.phronesis/graph.toml`, not to the artifact,
/// so provenance-keyed compaction leaves them untouched by an ordinary save;
/// only a rebuild recomputes them. The trigger is therefore that the config
/// **names this file** as a generated artifact.
///
/// It deliberately is not "graph.toml exists and this is a `.rs`/`.json`/
/// `.yaml` file", which is what it used to be. Under that rule the mere
/// presence of the config turned every Rust save into a whole-repo rebuild —
/// and since opting into ownership enrichment means creating that file,
/// enabling the feature would silently blow the hook latency budget for every
/// edit in the repository (decision D17).
///
/// The cost of the narrowing: a `.rs` edit no longer refreshes *inferred*
/// bindings, which are heuristics recomputed at the next rebuild.
fn declared_artifact(root: &Path, file_path: &str) -> bool {
    graph::data_contracts::declares_artifact(root, file_path)
}

/// Whether this save cannot be applied incrementally and must rebuild.
fn forces_rebuild(
    root: &Path,
    file_path: &str,
    provider: &dyn PackGraphProvider,
) -> std::io::Result<bool> {
    let data_contract_input = declared_artifact(root, file_path);
    let in_pack_store = provider.store_dir().is_some_and(|dir| {
        file_path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
    });
    let pack_input = in_pack_store
        || match provider.load(root) {
            Err(_) => true,
            Ok(registry) => {
                registry
                    .context_files_for(file_path)
                    .map_or(true, |pack| pack.is_some())
                    || registry
                        .context_file_names()
                        .iter()
                        .any(|name| file_path == name || file_path.ends_with(&format!("/{name}")))
            }
        };
    let cargo_manifest = file_path == "Cargo.toml" || file_path.ends_with("/Cargo.toml");
    let canonical_decisions = phronesis_drift::wiki::CANONICAL_DECISIONS_REL;
    Ok(pack_input
        || file_path.ends_with(".cue")
        || cargo_manifest
        || file_path == ".phronesis/graph.toml"
        || file_path == ".phronesis/rules.json"
        || (file_path.starts_with(canonical_decisions)
            && file_path.len() > canonical_decisions.len())
        || file_path.starts_with(".phronesis/wiki/decisions/")
        || data_contract_input)
}

/// Load the index, rebuilding first if the graph on disk predates the
/// current identity scheme.
///
/// A graph written under an older identity scheme cannot be patched one
/// file at a time: compaction replaces only the edited file's edges, so
/// every other file would keep its old names and the two halves would
/// never join. Rebuild once, then record this edit on top of the result.
///
/// The same holds when the embedded packs differ from the ones the index
/// records (a binary upgrade that changed a bundled pack): an incremental
/// save re-extracts only its own file, so it would keep the old pack's edges
/// and then stamp this binary's digests over them, certifying stale
/// evidence fresh.
fn load_current_index(
    root: &Path,
    ipath: &Path,
    provider: &dyn PackGraphProvider,
) -> std::io::Result<(Index, bool)> {
    let index = load_index(ipath)?;
    if !index.entries.is_empty()
        && (index.format != GRAPH_FORMAT || embedded_packs_changed(&index, provider))
    {
        rebuild_with_provider(root, provider)?;
        return Ok((load_index(ipath)?, true));
    }
    Ok((index, false))
}

/// Whether the index's `@pack-builtin/*` digests differ from this binary's,
/// in either keys or values.
fn embedded_packs_changed(index: &Index, provider: &dyn PackGraphProvider) -> bool {
    let current = builtin_pack_hashes(provider);
    let stored = index
        .entries
        .iter()
        .filter(|(key, _)| key.starts_with(super::BUILTIN_PACK_KEY_PREFIX))
        .map(|(key, hash)| (key.clone(), *hash))
        .collect::<std::collections::BTreeMap<_, _>>();
    stored != current
}

/// Parse the edited file alone, with the per-save context it needs.
fn extract_for_save(
    root: &Path,
    file_path: &str,
    content: &str,
    files: &[String],
) -> (
    graph::extract::Extracted,
    ownership::config::OwnershipConfig,
    BTreeMap<String, IncludedRustModule>,
) {
    let units = UnitMap::discover(root);
    let overlay = file_path.ends_with(".rs").then_some((file_path, content));
    let rust_inclusions = rust_path_inclusions(root, files, &units, overlay);
    // One read of `.phronesis/graph.toml` for the save, not one per file.
    let ownership = ownership::config::load_or_disabled(root);
    let extracted = extract_one(ExtractOneParams {
        root,
        rel: file_path,
        content,
        units: &units,
        files,
        cue_index: None,
        java_project: None,
        rust_inclusions: &rust_inclusions,
        ownership: &ownership,
    });
    (extracted, ownership, rust_inclusions)
}

/// The outcome reported when a save leaves the graph untouched.
fn untouched_outcome(existing: &[Edge], skipped: usize) -> SaveOutcome {
    let base = existing.iter().filter(|e| !e.d).count();
    SaveOutcome {
        base,
        derived: existing.len() - base,
        skipped,
        migrated_rules: 0,
        diagnostics: Vec::new(),
        unresolved_calls: 0,
        ambiguous_calls: 0,
        per_file_resolution: PerFileResolution::new(),
    }
}

/// [`on_save_with_provider`] for a host without language packs.
pub fn on_save(root: &Path, file_path: &str, content: &str) -> std::io::Result<SaveOutcome> {
    on_save_with_provider(root, file_path, content, &NoopPackGraphProvider)
}

/// Apply one save: parse the edited file, compact by provenance, re-derive
/// over the whole graph, and write atomically.
///
/// Java saves refresh the project snapshot because changed declarations or
/// build metadata can alter imports in otherwise unchanged source files.
/// Other ordinary saves parse only the edited file before derivation.
pub fn on_save_with_provider(
    root: &Path,
    file_path: &str,
    content: &str,
    provider: &dyn PackGraphProvider,
) -> std::io::Result<SaveOutcome> {
    // Match full discovery for native links, including a regular source that
    // was replaced by a link since the last rebuild. Never index caller content
    // under an ignored link's provenance.
    let path = root.join(file_path);
    let Ok(relative) = path.strip_prefix(root) else {
        return rebuild_with_provider(root, provider);
    };
    if Path::new(file_path)
        .components()
        .any(|part| part == std::path::Component::ParentDir)
        || path
            .ancestors()
            .take_while(|path| path.starts_with(root) && *path != root)
            .any(|path| std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()))
    {
        return rebuild_with_provider(root, provider);
    }
    // Key a Rust save exactly as the walker does. Keep the traversal and
    // link checks above on the original path, before dropping safe ./ parts.
    let rust_path = file_path
        .ends_with(".rs")
        .then(|| relative.components().collect::<std::path::PathBuf>());
    let file_path = rust_path
        .as_deref()
        .and_then(Path::to_str)
        .unwrap_or(file_path);
    if file_path.ends_with(".java") || graph::java::project::is_manifest(file_path) {
        let Some(relative) = graph::java::project::overlay_path(root, file_path) else {
            return Ok(untouched_outcome(
                &store::load(&store::graph_path(root))?,
                0,
            ));
        };
        return rebuild_with_overlay(root, Some((&relative, content)), provider);
    }
    if forces_rebuild(root, file_path, provider)? {
        return rebuild_with_provider(root, provider);
    }
    if !is_tracked(file_path) {
        return Ok(SaveOutcome {
            base: 0,
            derived: 0,
            skipped: 0,
            migrated_rules: 0,
            diagnostics: Vec::new(),
            unresolved_calls: 0,
            ambiguous_calls: 0,
            per_file_resolution: PerFileResolution::new(),
        });
    }
    let mut files = tracked_files(root, provider);
    if file_path.ends_with(".rs") && !admit_rust_buffer(root, file_path, &mut files) {
        let existing = store::load(&store::graph_path(root))?;
        return Ok(untouched_outcome(&existing, 0));
    }
    let existing = store::load(&store::graph_path(root))?;
    let ipath = index_path(root);
    let (mut index, rebuilt_index) = load_current_index(root, &ipath, provider)?;
    // A stale index may have forced the loader to rebuild, so refresh this
    // snapshot only on that exceptional path. Ordinary saves read the graph
    // once and share it between module invalidation and compaction.
    let existing = if rebuilt_index {
        store::load(&store::graph_path(root))?
    } else {
        existing
    };

    let (extracted, ownership, rust_inclusions) =
        extract_for_save(root, file_path, content, &files);
    if extracted.parse_failed {
        // Leave the graph and the index exactly as they were. Compacting the
        // empty edge set would erase the file's evidence, and recording the
        // unparseable content's hash would report the result fresh — the
        // harness would then keep enforcing on facts it had just deleted.
        // Leaving the hash stale makes freshness report the file as drifted,
        // which demotes structural rules to warnings: the honest state.
        return Ok(untouched_outcome(&existing, extracted.skipped));
    }
    let module_context = module_context_hash(&rust_inclusions);
    let module_context_changed = index
        .entries
        .get(super::RUST_MODULE_CONTEXT_INDEX_KEY)
        .is_some_and(|previous| previous != &module_context)
        || (!index.entries.is_empty()
            && !index
                .entries
                .contains_key(super::RUST_MODULE_CONTEXT_INDEX_KEY));
    if !module_targets_match(&existing, &rust_inclusions) || module_context_changed {
        return if file_path.ends_with(".rs") {
            rebuild_with_overlay(root, Some((file_path, content)), provider)
        } else {
            rebuild_with_provider(root, provider)
        };
    }
    let base = {
        let mut base = store::compact(existing, file_path, extracted.edges);
        base.extend(
            rust_inclusions
                .iter()
                .filter(|(_, included)| included.owner == file_path)
                .flat_map(|(target, included)| {
                    [
                        Edge::base("includes_file", &[&included.owner, target], &included.owner),
                        Edge::base(
                            "rust_module_target",
                            &[
                                &included.owner,
                                &included.parent_module,
                                &included.name,
                                target,
                            ],
                            &included.owner,
                        ),
                    ]
                }),
        );
        // After compaction, so these supersede the previous rebuild's compiler
        // status for this file instead of being deleted alongside it (D9, D12).
        base.extend(incremental_compiler_staleness(&ownership, file_path));
        base
    };
    let persisted = persist(root, base, Some(file_path))?;

    index.generation = index.generation.saturating_add(1);
    index
        .entries
        .insert(file_path.to_string(), hash_content(content));
    index.entries.insert(
        super::RUST_MODULE_CONTEXT_INDEX_KEY.to_string(),
        module_context,
    );
    // Embedded pack bytes are part of the binary, not the source tree. A
    // native incremental save must stamp the same virtual inputs as rebuild.
    index.entries.extend(builtin_pack_hashes(provider));
    record_graph_hash(&mut index, persisted.graph_hash);
    save_index(&ipath, &index)?;
    reconcile_bindings_best_effort(root, index.generation);

    Ok(SaveOutcome {
        base: persisted.base,
        derived: persisted.derived,
        skipped: extracted.skipped,
        migrated_rules: 0,
        diagnostics: Vec::new(),
        unresolved_calls: persisted.unresolved,
        ambiguous_calls: persisted.ambiguous,
        per_file_resolution: persisted.per_file,
    })
}

/// [`record_from_disk_with_provider`] for a host without language packs.
pub fn record_from_disk(root: &Path, file_path: &str) {
    record_from_disk_with_provider(root, file_path, &NoopPackGraphProvider)
}

/// Hook entry point: regenerate the graph after a document save.
///
/// Best-effort and infallible by design. The sensor runs in `PostToolUse`,
/// after the edit has already happened; a graph write that fails must not
/// turn into a hook error that interrupts the user's work. A complete rebuild
/// is the default so edits outside the immediately reported file are folded in
/// at the next hooked save. Failures leave hashes stale, which the freshness
/// check will catch and report.
pub fn record_from_disk_with_provider(
    root: &Path,
    file_path: &str,
    provider: &dyn PackGraphProvider,
) {
    // Only maintain a graph the project actually opted into. The sensor runs
    // before rules are loaded — it has to, since the structural pack ships
    // `phase: "pre"` rules exclusively — so it cannot ask whether a graph
    // rule exists. The graph's own presence is the opt-in signal: `init
    // --packs structural` builds it, and `graph rebuild` restores it. Without
    // this, every phronesis project would start building and rewriting a code
    // graph on every save whether or not it has a single structural rule.
    if !store::graph_path(root).exists() && !index_path(root).exists() {
        return;
    }
    // Hosts send absolute paths while the graph is keyed repo-relative, so
    // relativize first. Rejecting an absolute path outright — as this guard
    // once did — turned the sensor off for every real host, and because the
    // sensor is best-effort it failed silently: the graph simply never
    // updated and the structural pack demoted itself to warnings forever.
    let Some(rel) = graph::hydrate::repo_relative(root, file_path) else {
        // Outside the project: `repo_relative` is the containment check.
        return;
    };
    // Never follow a path out of the project — the sensor reads whatever it
    // is handed, and a traversal would pull unrelated files into the graph.
    if rel.contains("..") || Path::new(&rel).is_absolute() {
        return;
    }
    if let Err(e) = rebuild_with_provider(root, provider) {
        tracing::debug!("graph sensor could not rebuild after saving {rel}: {e}");
    }
}

/// Project-wide inputs a rebuild resolves once, before walking files.
struct RebuildScan<'p> {
    units: UnitMap,
    cue_index: graph::cue::PackageIndex,
    files: Vec<String>,
    rust_inclusions: BTreeMap<String, IncludedRustModule>,
    ownership: ownership::config::OwnershipConfig,
    java: graph::java::project::Project,
    packs: Box<dyn PackGraphSnapshot + 'p>,
}

impl<'p> RebuildScan<'p> {
    fn discover(
        root: &Path,
        overlay: Option<(&str, &str)>,
        provider: &'p dyn PackGraphProvider,
    ) -> std::io::Result<Self> {
        let units = UnitMap::discover(root);
        let cue_index = graph::cue::build_package_index(root);
        let mut files = tracked_files(root, provider);
        if let Some((file, _)) = overlay {
            if file.ends_with(".rs") {
                admit_rust_buffer(root, file, &mut files);
            } else if file.ends_with(".java") && !files.iter().any(|existing| existing == file) {
                files.push(file.to_string());
                files.sort();
            }
        }
        let rust_overlay = overlay.filter(|(file, _)| file.ends_with(".rs"));
        let rust_inclusions = rust_path_inclusions(root, &files, &units, rust_overlay);
        // Loaded once for the whole rebuild. `.phronesis/graph.toml` is a single
        // file read; doing it per tracked file would repeat it thousands of times
        // to reach the same answer.
        let ownership = ownership::config::load_or_disabled(root);
        let packs = provider
            .load(root)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(Self {
            packs,
            units,
            cue_index,
            files,
            rust_inclusions,
            ownership,
            java: graph::java::project::Project::discover(root, overlay)?,
        })
    }
}

/// A fresh index whose generation follows the one on disk.
fn next_index(root: &Path) -> Index {
    let previous_generation = load_index(&index_path(root))
        .map(|index| index.generation)
        .unwrap_or(0);
    Index {
        generation: previous_generation.saturating_add(1),
        ..Index::default()
    }
}

/// Extract every tracked file, recording each one's hash in `index`.
/// Returns the base edges and the number of items the extractor declined
/// to name.
fn extract_tracked(
    root: &Path,
    scan: &RebuildScan<'_>,
    index: &mut Index,
    overlay: Option<(&str, &str)>,
) -> (Vec<Edge>, usize, Vec<String>) {
    let mut base = Vec::new();
    let mut skipped = 0;
    let mut diagnostics = Vec::new();
    for rel in &scan.files {
        match scan.packs.extract_source(root, rel) {
            Ok(Some(PackSource { content, edges })) => {
                base.extend(edges);
                index.entries.insert(rel.clone(), hash_content(&content));
                continue;
            }
            Ok(None) => {}
            Err(e) => {
                diagnostics.push(format!("{rel}: {e}"));
                skipped += 1;
                continue;
            }
        }
        // Java's snapshot already read and parsed these bytes. Re-reading
        // here could stamp a different edit's hash onto the extracted edges.
        let content = if rel.ends_with(".java") {
            String::new()
        } else if let Some((_, content)) = overlay.filter(|(file, _)| *file == rel) {
            content.to_string()
        } else {
            let Ok(content) = std::fs::read_to_string(root.join(rel)) else {
                continue;
            };
            content
        };
        let extracted = extract_one(ExtractOneParams {
            root,
            rel,
            content: &content,
            units: &scan.units,
            files: &scan.files,
            cue_index: Some(&scan.cue_index),
            java_project: Some(&scan.java),
            rust_inclusions: &scan.rust_inclusions,
            ownership: &scan.ownership,
        });
        skipped += extracted.skipped;
        if rel.ends_with(".java") {
            // An unreadable input has no snapshot hash. Leave it unindexed,
            // matching the read-failure `continue` taken above for every
            // other language.
            let Some(hash) = scan.java.input_hashes.get(rel) else {
                continue;
            };
            if !extracted.parse_failed {
                base.extend(extracted.edges);
            }
            // Record the hash even when the parse failed, for the same reason
            // the non-Java branch below does: a complete rebuild has observed
            // this exact content and intentionally excluded it, so status must
            // not misreport a permanently skipped input as post-build drift.
            // A later edit changes the hash and correctly becomes stale.
            index.entries.insert(rel.clone(), *hash);
            continue;
        }
        if extracted.parse_failed {
            // A complete rebuild has observed this exact content and
            // intentionally excluded it. Record the hash so status does not
            // misreport a permanently skipped input as post-build drift.
            // A later edit changes the hash and correctly becomes stale.
            index.entries.insert(rel.clone(), hash_content(&content));
            continue;
        }
        base.extend(extracted.edges);
        index.entries.insert(rel.clone(), hash_content(&content));
    }
    base.extend(scan.rust_inclusions.iter().flat_map(|(file, included)| {
        [
            Edge::base("includes_file", &[&included.owner, file], &included.owner),
            Edge::base(
                "rust_module_target",
                &[
                    &included.owner,
                    &included.parent_module,
                    &included.name,
                    file,
                ],
                &included.owner,
            ),
        ]
    }));
    // Build metadata, attributed to the manifest that declares it: the
    // targets `env!("CARGO_BIN_EXE_<name>")` resolves against.
    base.extend(scan.units.cargo_bins().iter().map(|bin| {
        Edge::base(
            "cargo_bin",
            &[&bin.package, &bin.name, &bin.target],
            &bin.manifest,
        )
    }));
    for (manifest, hash) in scan.units.cargo_manifests() {
        index.entries.insert(manifest.clone(), *hash);
    }
    (base, skipped, diagnostics)
}

/// Hash the non-source inputs (`graph.toml`, rules, decisions) into `index`.
fn record_auxiliary_inputs(root: &Path, index: &mut Index, provider: &dyn PackGraphProvider) {
    if let Ok(content) = std::fs::read_to_string(root.join(".phronesis/graph.toml")) {
        index
            .entries
            .insert(".phronesis/graph.toml".to_string(), hash_content(&content));
    }
    index.entries.extend(builtin_pack_hashes(provider));
    let guarded = pack_input_files(root, provider)
        .into_iter()
        .chain(context_input_files(root, provider));
    for rel in guarded {
        if let Some(bytes) = provider.read_input(root, &rel) {
            index.entries.insert(rel, super::hash_bytes(&bytes));
        }
    }
    for rel in decision_input_files(root) {
        if let Ok(content) = std::fs::read_to_string(root.join(&rel)) {
            index.entries.insert(rel, hash_content(&content));
        }
    }
}

/// [`rebuild_with_provider`] for a host without language packs.
pub fn rebuild(root: &Path) -> std::io::Result<SaveOutcome> {
    rebuild_with_provider(root, &NoopPackGraphProvider)
}

/// Full rescan of every tracked file (Rust, Python, TypeScript), pruning
/// `node_modules`. The recovery path after the graph has drifted, and the
/// only way edges for deleted files are cleared.
pub fn rebuild_with_provider(
    root: &Path,
    provider: &dyn PackGraphProvider,
) -> std::io::Result<SaveOutcome> {
    rebuild_with_overlay(root, None, provider)
}

fn rebuild_with_overlay(
    root: &Path,
    overlay: Option<(&str, &str)>,
    provider: &dyn PackGraphProvider,
) -> std::io::Result<SaveOutcome> {
    // Preflight the entire registry before any migration or persistence. A
    // transient pack failure must not purge other packs' or native evidence
    // from a previously complete snapshot. Freshness keeps it untrusted.
    let scan = RebuildScan::discover(root, overlay, provider)?;
    // Rules are graph consumers. Migrate their vocabulary before hashing
    // inputs so the rebuild cannot make its own index immediately stale.
    let migrated_rules = migrate_graph_rule_predicates(root)?;
    let mut index = next_index(root);
    if let Some((file, _)) = overlay
        && scan.java.failed_inputs.contains(file)
    {
        return Ok(untouched_outcome(
            &store::load(&store::graph_path(root))?,
            1,
        ));
    }
    let (mut base, skipped, mut pack_diagnostics) =
        extract_tracked(root, &scan, &mut index, overlay);
    index.entries.insert(
        super::RUST_MODULE_CONTEXT_INDEX_KEY.to_string(),
        module_context_hash(&scan.rust_inclusions),
    );
    base.extend(provider.resolve_references(&base));

    graph::data_contracts::augment(root, &mut base);
    // Compiler enrichment is rebuild-only (§8.2) and runs after AST extraction
    // because its subject list is read back off the extracted edges — the ids
    // must be the ones already in the graph, not a second reconstruction.
    let (compiler_edges, mut diagnostics) = compiler_evidence(root, &scan.ownership, &base);
    diagnostics.append(&mut pack_diagnostics);
    for (name, objects) in &scan.java.diagnostics.0 {
        diagnostics.push(format!("java.{name}={}", objects.len()));
    }
    if !scan.java.input_hashes.is_empty() {
        let units = scan
            .java
            .files
            .values()
            .map(|f| &f.owner.unit)
            .collect::<BTreeSet<_>>();
        let modules = scan
            .java
            .files
            .values()
            .map(|f| &f.owner.module)
            .collect::<BTreeSet<_>>();
        diagnostics.push(format!("java.units={}", units.len()));
        diagnostics.push(format!("java.modules={}", modules.len()));
    }
    base.extend(compiler_edges);
    base.extend(rule_predicate_edges(root)?);
    base.extend(graph::decisions::extract(root));
    record_auxiliary_inputs(root, &mut index, provider);
    for (file, hash) in &scan.java.input_hashes {
        if graph::java::project::is_manifest(file) && !scan.java.failed_inputs.contains(file) {
            index.entries.insert(file.clone(), *hash);
        }
    }

    let persisted = persist(root, base, None)?;
    record_graph_hash(&mut index, persisted.graph_hash);
    save_index(&index_path(root), &index)?;
    reconcile_bindings_best_effort(root, index.generation);
    for diagnostic in &diagnostics {
        tracing::info!("graph analysis diagnostic: {diagnostic}");
    }
    Ok(SaveOutcome {
        base: persisted.base,
        derived: persisted.derived,
        skipped,
        migrated_rules,
        diagnostics,
        unresolved_calls: persisted.unresolved,
        ambiguous_calls: persisted.ambiguous,
        per_file_resolution: persisted.per_file,
    })
}
