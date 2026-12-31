//! Relevant-test selection — a host query, not a rule head (SPEC §7).
//!
//! Union of:
//! - tests hitting changed regions (dynamic, from the coverage store)
//! - tests statically reaching changed functions (`tested_by` / `test_reaches`
//!   edges from the graph store, when fresh, joined through `bin_reaches` for
//!   a test that runs a Cargo binary)
//!
//! Each entry is labeled by evidence kind (`coverage_observation` vs
//! `static_reach`), deduplicated, and carries its justifying regions. A test
//! with both kinds of evidence yields one entry per kind, so a statically
//! reached region is never reported as observed. Hits from a store imported
//! at a revision other than HEAD are labeled `coverage_observation_stale`;
//! a corrupt store contributes nothing and says so in `coverage_note`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

pub use crate::pack_provider::{
    FileDiff, NoopPackSelectionProvider, PackChangedSymbol, PackSelectionProvider,
    PackSelectionSnapshot,
};
use crate::region_map::{
    ChangedRegions, changed_regions, file_region_id, file_segment, is_qualified_region_id,
};
use crate::store::{RECOLLECT_HINT, StoreState, is_stale, load_store};
use phronesis_graph::model::Edge;
use phronesis_graph::store as graph_store;
use phronesis_graph::sync::{self, Freshness};

/// Evidence label for a region the coverage store observed a test hitting.
const COVERAGE_OBSERVATION: &str = "coverage_observation";
/// Evidence label for a hit recorded at a revision other than HEAD: the
/// test once executed the region, but nothing says it still does.
const COVERAGE_OBSERVATION_STALE: &str = "coverage_observation_stale";
/// Evidence label for a region a test reaches only via a graph edge.
const STATIC_REACH: &str = "static_reach";

/// Remove the evidence trust marker only for rendering a runner command.
/// Trust checks must continue to inspect the original tool string.
fn command_tool(tool: &str) -> &str {
    tool.strip_suffix("+unverified").unwrap_or(tool)
}

/// One selected test with its evidence kind and justifying regions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedTest {
    pub test: String,
    pub command: Option<String>,
    /// `coverage_observation` (dynamic hit), `coverage_observation_stale`
    /// (dynamic hit imported at a revision other than HEAD), or
    /// `static_reach` (graph edge).
    pub evidence: String,
    /// Region IDs that justify this test's selection.
    pub regions: Vec<String>,
}

/// The full selection result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// Change id used for this selection (`head:<short-sha>` or `--change` value).
    pub change: String,
    /// Changed function region IDs (e.g. `fn:src/lib.rs::safe_divide`).
    pub changed_functions: Vec<String>,
    /// Changed branch region IDs (e.g. `branch:src/lib.rs::safe_divide:cd6054b02dde`).
    pub changed_branches: Vec<String>,
    /// Changed paths for which a text comparison was unavailable (e.g. binary
    /// or unreadable files). Tests selected for other paths remain useful,
    /// but this is an incomplete plan: run the declared full suite.
    pub unmapped_files: Vec<String>,
    /// Selected tests, sorted by name then evidence kind. A test may appear
    /// twice: once per evidence kind.
    pub tests: Vec<SelectedTest>,
    /// Whether the static (graph) half was available.
    pub static_reach_available: bool,
    /// Human-readable note when the static half was skipped.
    pub static_note: Option<String>,
    /// Human-readable note when the dynamic half cannot be trusted: the
    /// store is stale (imported at another revision), carries region ids
    /// from before per-site qualification (SPEC-coverage-evidence §3.2,
    /// matching no changed region), or is corrupt. `None` for a fresh or
    /// absent store.
    pub coverage_note: Option<String>,
    /// Edited files whose graph language is evaluated rather than executed
    /// (cue, json, yaml/yml, tpl→helm3, rhai — plan Part L decision 2): they
    /// carry no function regions, so no test is ever selected for them and
    /// no `region_without_dynamic_evidence` fact exists for them; their
    /// confidence signal is the validating tool run instead. Unknown
    /// extensions stay unclassified.
    pub no_coverage_semantics: Vec<String>,
    /// Executable pack sources for which no dynamic collector exists.
    pub dynamic_coverage_unsupported: Vec<String>,
    /// Changed functions with no fresh dynamic hit (static reach does not fill a gap).
    pub functions_without_dynamic_evidence: Vec<String>,
}

/// Compare tracked working-tree text against HEAD, including staged edits.
/// This is the source on disk, not a snapshot of the Git index.
/// Returns `(path, old_content, new_content)` triples. Files with no tracked
/// version use `None` for old content (treated as a new file).
///
/// This compatibility helper cannot express gaps in its return type, so it
/// errors rather than silently returning a partial diff. Selection uses the
/// partitioned comparison to retain readable files and expose every gap.
pub fn working_tree_diffs(root: &Path) -> Result<Vec<FileDiff>> {
    let comparison = compare_working_tree(root)?;
    anyhow::ensure!(
        comparison.unmapped_files.is_empty(),
        "cannot compare tracked file(s) as text: {}",
        comparison.unmapped_files.join(", ")
    );
    Ok(comparison.diffs)
}

#[derive(Default)]
struct WorkingTreeComparison {
    diffs: Vec<FileDiff>,
    unmapped_files: Vec<String>,
}

fn compare_working_tree(root: &Path) -> Result<WorkingTreeComparison> {
    // Enumeration failure is a global error, not evidence of a clean tree.
    let tracked = crate::collect::dirty_tracked_paths(root)?;
    let canonical_root = root.canonicalize().context("resolving project root")?;
    let mut comparison = WorkingTreeComparison::default();
    for path in tracked {
        match (
            git_show_head(root, &path),
            read_worktree_text(root, &canonical_root, &path),
        ) {
            (Ok(old), Ok(new)) => {
                if old.as_deref() != Some(new.as_str()) {
                    comparison.diffs.push(FileDiff { path, old, new });
                }
            }
            // An unreadable or binary side is a whole-file change. Never
            // decode it lossily, drop the path, or abort other text diffs.
            _ => comparison.unmapped_files.push(path),
        }
    }
    comparison.unmapped_files.sort();
    comparison.unmapped_files.dedup();
    Ok(comparison)
}

fn decode_text(bytes: Vec<u8>) -> Result<String> {
    anyhow::ensure!(!bytes.contains(&0), "binary content contains NUL");
    String::from_utf8(bytes).context("content is not UTF-8")
}

fn read_worktree_text(root: &Path, canonical_root: &Path, path: &str) -> Result<String> {
    let file = root.join(path);
    let meta = match file.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(error).context(format!("reading working tree file: {path}")),
    };
    // A symlink, directory (including a submodule), or path escaping the
    // project through a symlink is not a readable text source.
    anyhow::ensure!(meta.is_file(), "non-regular working tree file: {path}");
    let canonical = file.canonicalize()?;
    anyhow::ensure!(
        canonical.starts_with(canonical_root),
        "working tree file escapes project: {path}"
    );
    decode_text(std::fs::read(canonical)?)
}

fn git_show_head(root: &Path, path: &str) -> Result<Option<String>> {
    // `dirty_tracked_paths` returns project-relative paths; git revision
    // syntax `HEAD:./...` resolves against the invocation directory, not
    // the repository top. This matters for a project nested in a repo.
    let output = Command::new("git")
        .args(["show", &format!("HEAD:./{path}")])
        .current_dir(root)
        .output()
        .context(format!("running git show HEAD:./{path}"))?;
    if output.status.success() {
        return decode_text(output.stdout).map(Some);
    }

    // A failed blob read is not in itself a new path: the HEAD object can
    // also be missing or inaccessible. Confirm absence in the HEAD tree.
    let entry = Command::new("git")
        .args(["--literal-pathspecs", "ls-tree", "-z", "HEAD", "--", path])
        .current_dir(root)
        .output()
        .context(format!("looking up HEAD entry: {path}"))?;
    anyhow::ensure!(
        entry.status.success() && entry.stdout.is_empty(),
        "cannot read HEAD entry: {path}"
    );
    Ok(None)
}

/// Compute changed regions from a set of file diffs.
pub fn changed_regions_from_diffs(diffs: &[FileDiff]) -> Result<ChangedRegions> {
    changed_regions_from_diffs_with(diffs, |diff| {
        changed_regions(&diff.path, diff.old.as_deref().unwrap_or(""), &diff.new)
    })
}

fn changed_regions_from_diffs_with(
    diffs: &[FileDiff],
    map: impl Fn(&FileDiff) -> Result<ChangedRegions>,
) -> Result<ChangedRegions> {
    let mut functions = std::collections::BTreeSet::new();
    let mut branches = std::collections::BTreeSet::new();
    let mut files = std::collections::BTreeSet::new();
    for diff in diffs {
        let regions = map(diff)?;
        for f in regions.functions {
            functions.insert(f);
        }
        for b in regions.branches {
            branches.insert(b);
        }
        files.extend(regions.files);
    }
    Ok(ChangedRegions {
        functions: functions.into_iter().collect(),
        branches: branches.into_iter().collect(),
        files: files.into_iter().collect(),
    })
}

/// Run selection against the coverage store, the graph store, and the
/// working-tree diff.
///
/// `change_override` is the `--change <id>` value; when `None`, the change id
/// is `head:<short-sha>` from `git rev-parse HEAD`.
pub fn select(root: &Path, change_override: Option<&str>) -> Result<Selection> {
    select_with_provider(root, change_override, &NoopPackSelectionProvider)
}

/// [`select`] with the host's language packs.
pub fn select_with_provider(
    root: &Path,
    change_override: Option<&str>,
    packs: &dyn PackSelectionProvider,
) -> Result<Selection> {
    let head = git_head(root);
    let change = match change_override {
        Some(id) => id.to_string(),
        None => {
            let sha = head.as_deref().unwrap_or_default();
            let short = &sha[..sha.len().min(12)];
            format!("head:{short}")
        }
    };

    // An unavailable comparison is not proof of a clean tree.
    let WorkingTreeComparison {
        diffs,
        unmapped_files,
    } = compare_working_tree(root).context("enumerating tracked working-tree changes")?;
    let mut regions = changed_regions_from_diffs_with(&diffs, |diff| {
        crate::region_map::changed_regions_in_with_provider(
            root,
            &diff.path,
            diff.old.as_deref().unwrap_or(""),
            &diff.new,
            packs,
        )
    })?;
    // Existing whole-file joins over-select any known hits/edges in those
    // paths. Unknown resource dependencies still cannot be inferred: the
    // explicit unmapped list tells callers the plan is incomplete.
    regions
        .files
        .extend(unmapped_files.iter().map(|path| file_region_id(path)));
    regions.files.sort();
    regions.files.dedup();
    let no_coverage_semantics = evaluated_no_coverage_files(&diffs);

    // --- Dynamic half: coverage store ---
    let (hits, observation, coverage_note) = match load_store(root) {
        StoreState::Loaded { index, hits } => {
            if hits.iter().any(|h| !is_qualified_region_id(&h.region)) {
                let note = format!(
                    "coverage store predates per-site region ids and matches no changed region; {RECOLLECT_HINT}"
                );
                (hits, COVERAGE_OBSERVATION_STALE, Some(note))
            } else if is_stale(&index, head.as_deref()) {
                let short = &index.revision[..index.revision.len().min(12)];
                let note = format!(
                    "coverage evidence is stale (imported at {short}, HEAD has moved); {RECOLLECT_HINT}"
                );
                (hits, COVERAGE_OBSERVATION_STALE, Some(note))
            } else {
                (hits, COVERAGE_OBSERVATION, None)
            }
        }
        StoreState::Missing => (Vec::new(), COVERAGE_OBSERVATION, None),
        StoreState::Busy => (
            Vec::new(),
            COVERAGE_OBSERVATION,
            Some(
                "coverage store is being replaced by an import in progress; dynamic evidence skipped — re-run select when the import finishes"
                    .to_string(),
            ),
        ),
        StoreState::Corrupt(c) => (
            Vec::new(),
            COVERAGE_OBSERVATION,
            Some(format!("{c}; dynamic evidence ignored; {RECOLLECT_HINT}")),
        ),
    };
    let changed_region_set: std::collections::BTreeSet<&str> = regions
        .functions
        .iter()
        .chain(regions.branches.iter())
        .map(|s| s.as_str())
        .collect();

    // (test, evidence) -> entry. Keyed by evidence kind too, so a test with
    // both a store hit and a static edge gets one entry per kind: a region
    // is only ever labeled `coverage_observation` when the store holds a hit
    // for that (test, region) pair.
    let mut by_test: BTreeMap<(String, &'static str), SelectedTest> = BTreeMap::new();

    // A file too large to map per site changed as a whole: every hit in it
    // is relevant (over-select rather than miss).
    let whole_files: std::collections::BTreeSet<&str> =
        regions.files.iter().map(String::as_str).collect();
    for hit in &hits {
        if changed_region_set.contains(hit.region.as_str())
            || whole_files.contains(file_region_id(&hit.file).as_str())
        {
            add_entry(&mut by_test, &hit.test, observation, &hit.region);
        }
    }

    // --- Static half: graph store ---
    let graph_path = graph_store::graph_path(root);
    let edges = graph_store::load(&graph_path).unwrap_or_default();
    let (static_available, mut static_note) = graph_freshness_status(root, &edges, packs);
    let registry = packs.load(root);
    let dynamic_coverage_unsupported = registry
        .as_ref()
        .map(|registry| {
            diffs
                .iter()
                .filter(|diff| registry.owns_path(&diff.path) && !diff.path.ends_with(".go"))
                .map(|diff| diff.path.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    if static_available {
        let rust_test_helpers: BTreeSet<String> = edges
            .iter()
            .filter(|edge| edge.p == "rust_test_helper" && edge.a.len() == 1)
            .map(|edge| edge.a[0].clone())
            .collect();
        // A graph function reaches a changed region only when the graph
        // defines it in the region's own file under the same name. Leaf
        // name alone would pair `other.rs::gamma` with a test of
        // `unrelated.rs::gamma`; a function the graph never resolved to a
        // definition (no `defines_fn`) pairs with nothing.
        let defined_in: BTreeMap<&str, &str> = edges
            .iter()
            .filter(|e| e.p == "defines_fn" && e.a.len() == 2)
            .map(|e| (e.a[1].as_str(), e.a[0].as_str()))
            .collect();
        let pack_symbols: BTreeSet<&str> = edges
            .iter()
            .filter(|edge| edge.p == "pack_declaration" && edge.a.len() >= 2)
            .map(|edge| edge.a[1].as_str())
            .collect();
        let reached = |func: &str| -> Vec<&String> {
            if pack_symbols.contains(func) {
                return Vec::new();
            }
            let Some(file) = defined_in.get(func) else {
                return Vec::new();
            };
            let leaf = func.rsplit("::").next().unwrap_or(func);
            // A function in a file that changed as a whole is reached
            // through that file's region: over-select rather than miss.
            let whole_file = file_region_id(file);
            regions
                .functions
                .iter()
                .filter(|region| static_region_matches(region, file, leaf))
                .chain(regions.files.iter().filter(|region| **region == whole_file))
                .collect()
        };

        // A Cargo binary's `main` stands for its whole closure, stored once
        // as `bin_reaches(main, function)` rather than per test: a test that
        // reaches `main` reaches every region `main` does.
        let mut main_regions: BTreeMap<&str, BTreeSet<&String>> = BTreeMap::new();
        for edge in edges
            .iter()
            .filter(|e| e.p == "bin_reaches" && e.a.len() == 2)
        {
            main_regions
                .entry(edge.a[0].as_str())
                .or_default()
                .extend(reached(&edge.a[1]));
        }

        for edge in &edges {
            let Some((test, func)) = static_test_entry(edge, &rust_test_helpers) else {
                continue;
            };
            let through_main = main_regions.get(func).into_iter().flatten();
            for region in reached(func).into_iter().chain(through_main.copied()) {
                add_entry(&mut by_test, test, STATIC_REACH, region);
            }
        }

        // Pack symbols use exact scope-qualified identities and source
        // spans. They do not participate in the native leaf-name join above.
        match registry {
            Ok(ref registry) => match registry.changed_pack_symbols(root, &diffs) {
                Ok(changes) => {
                    let current: BTreeSet<(&str, &str)> = edges
                        .iter()
                        .filter(|edge| edge.p == "pack_declaration" && edge.a.len() >= 2)
                        .map(|edge| (edge.src.as_str(), edge.a[1].as_str()))
                        .collect();
                    let reaches: BTreeMap<&str, BTreeSet<&str>> = {
                        let mut map: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
                        for edge in edges.iter().filter(|edge| edge.p == "test_reaches") {
                            if let Some((test, symbol)) =
                                static_test_entry(edge, &rust_test_helpers)
                            {
                                map.entry(symbol).or_default().insert(test);
                            }
                        }
                        map
                    };
                    for change in changes {
                        if !current.contains(&(change.file.as_str(), change.symbol.as_str())) {
                            continue;
                        }
                        for test in reaches.get(change.symbol.as_str()).into_iter().flatten() {
                            add_entry(&mut by_test, test, STATIC_REACH, &change.region);
                        }
                    }
                }
                Err(error) => static_note = Some(format!("pack static selection omitted: {error}")),
            },
            Err(error) => static_note = Some(format!("pack static selection omitted: {error}")),
        }
    }

    // BTreeMap order is (test, evidence kind): deterministic, no re-sort.
    let mut tests: Vec<SelectedTest> = by_test.into_values().collect();
    let test_files: BTreeMap<&str, &str> = edges
        .iter()
        .filter(|e| e.p == "defines_test" && e.a.len() == 2)
        .map(|e| (e.a[1].as_str(), e.a[0].as_str()))
        .collect();
    // The imported record's tool string (`c8+vitest`) names the runner a
    // language's command rendering needs; without a record there is no
    // evidence to name one.
    let tools: BTreeMap<&str, &str> = hits
        .iter()
        .map(|h| (h.test.as_str(), h.tool.as_str()))
        .collect();
    for test in &mut tests {
        if let Some(edge) = edges.iter().find(|edge| {
            edge.p == "pack_test_command" && edge.a.len() == 4 && edge.a[0] == test.test
        }) {
            if let Ok(args) = serde_json::from_str::<Vec<String>>(&edge.a[3]) {
                test.command = packs.render_test_command(&edge.a[1], &edge.a[2], &args);
            }
            continue;
        }
        if let Some(file) = test_files.get(test.test.as_str()) {
            test.command = crate::language::language_for_test_id(&test.test).and_then(|l| match l
                .render_command_with_tool
            {
                Some(with_tool) => with_tool(
                    &test.test,
                    file,
                    command_tool(tools.get(test.test.as_str()).copied().unwrap_or("")),
                ),
                None => (l.render_command)(&test.test, file),
            });
        }
    }

    let functions_without_dynamic_evidence = regions
        .functions
        .iter()
        .filter(|region| {
            !hits.iter().any(|hit| {
                hit.region == **region
                    && observation == COVERAGE_OBSERVATION
                    && coverage_note.is_none()
                    && !hit.tool.contains("+unverified")
            })
        })
        .cloned()
        .collect();
    Ok(Selection {
        functions_without_dynamic_evidence,
        change,
        changed_functions: regions.functions,
        changed_branches: regions.branches,
        unmapped_files,
        tests,
        static_reach_available: static_available,
        static_note,
        coverage_note,
        no_coverage_semantics,
        dynamic_coverage_unsupported,
    })
}

/// Edited files whose graph language is evaluated rather than executed
/// (plan Part L decision 2, Revision 2 scope): classification goes through
/// `graph::unit::lang_of_path`, so an unknown extension stays unclassified
/// and is never named here. Sorted for a deterministic key.
fn evaluated_no_coverage_files(diffs: &[FileDiff]) -> Vec<String> {
    use phronesis_graph::unit::{
        LANG_CUE, LANG_HELM3, LANG_JSON, LANG_RHAI, LANG_YAML, lang_of_path,
    };
    diffs
        .iter()
        .filter(|d| {
            lang_of_path(&d.path).is_some_and(|lang| {
                matches!(
                    lang,
                    LANG_CUE | LANG_JSON | LANG_YAML | LANG_HELM3 | LANG_RHAI
                )
            })
        })
        .map(|d| d.path.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The table footer for evaluated files: one line per file, naming the
/// validating tools instead of pretending at coverage.
fn no_coverage_footer(files: &[String]) -> String {
    files
        .iter()
        .map(|file| {
            format!(
                "{file}: evaluated, not executed; the compile signal comes from \
                 `cue vet` / `helm lint` / the hook's Rhai evaluation.\n"
            )
        })
        .collect()
}

fn unsupported_dynamic_footer(files: &[String]) -> String {
    files.iter().map(|file| format!("{file}: executable language-pack source; dynamic coverage collection is unsupported, so selected tests have static reach evidence only.\n")).collect()
}

/// Return a statically attributed `(test, function)` pair only when its
/// origin is not a Rust helper. Dynamic coverage observations are assembled
/// separately and are intentionally outside this filter.
fn static_test_entry<'a>(
    edge: &'a Edge,
    rust_test_helpers: &BTreeSet<String>,
) -> Option<(&'a str, &'a str)> {
    let (test, function) = match edge.p.as_str() {
        // tested_by: [function, test]
        "tested_by" if edge.a.len() == 2 => (&edge.a[1], &edge.a[0]),
        // test_reaches: [test, function]
        "test_reaches" if edge.a.len() == 2 => (&edge.a[0], &edge.a[1]),
        _ => return None,
    };
    (!rust_test_helpers.contains(test)).then_some((test.as_str(), function.as_str()))
}

/// Whether the changed function region `region` is the function named
/// `leaf` defined in `file`: the region's file segment must be `file`'s and
/// its last item-path segment (ordinal dropped) must be `leaf`.
fn static_region_matches(region: &str, file: &str, leaf: &str) -> bool {
    let Some(item_path) = region
        .strip_prefix("fn:")
        .and_then(|rest| rest.strip_prefix(file_segment(file).as_str()))
        .and_then(|rest| rest.strip_prefix("::"))
    else {
        return false;
    };
    let last = item_path.rsplit("::").next().unwrap_or(item_path);
    last.split('.').next() == Some(leaf)
}

/// Add or merge a region into the entry for `(test, evidence)`.
fn add_entry(
    by_test: &mut BTreeMap<(String, &'static str), SelectedTest>,
    test: &str,
    evidence: &'static str,
    region: &str,
) {
    let entry = by_test
        .entry((test.to_string(), evidence))
        .or_insert_with(|| SelectedTest {
            test: test.to_string(),
            command: None,
            evidence: evidence.to_string(),
            regions: Vec::new(),
        });
    if !entry.regions.contains(&region.to_string()) {
        entry.regions.push(region.to_string());
    }
}

/// `git rev-parse HEAD` in `root`, or `None` when it fails or takes more than
/// two seconds.
fn git_head(root: &Path) -> Option<String> {
    let mut child = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    let sha = out.trim();
    // 40 hex digits for SHA-1, 64 under `--object-format=sha256`.
    (matches!(sha.len(), 40 | 64) && sha.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| sha.to_string())
}

fn graph_freshness_status(
    root: &Path,
    edges: &[Edge],
    packs: &dyn PackSelectionProvider,
) -> (bool, Option<String>) {
    if edges.is_empty() {
        return (
            false,
            Some("no graph found; run `phr-mcp graph rebuild`".to_string()),
        );
    }
    let index = match sync::load_index(&sync::index_path(root)) {
        Ok(idx) => idx,
        Err(_) => {
            return (
                false,
                Some("graph index unreadable; run `phr-mcp graph rebuild`".to_string()),
            );
        }
    };
    match sync::check_freshness_with_provider(root, &index, packs.graph_provider()) {
        Freshness::Fresh => (true, None),
        Freshness::Outdated { .. } => (
            false,
            Some(
                "graph outdated (identity format mismatch); run `phr-mcp graph rebuild`"
                    .to_string(),
            ),
        ),
        Freshness::Stale(files) => {
            let note = format!(
                "graph stale ({} file(s) drifted); static reach omitted. Run `phr-mcp graph rebuild`",
                files.len()
            );
            (false, Some(note))
        }
    }
}

/// Render the selection as a human-readable table.
pub fn render_table(sel: &Selection) -> String {
    let mut out = String::new();
    if !sel.unmapped_files.is_empty() {
        out.push_str(&format!(
            "Unmapped changed files (binary or unreadable): {}. Selection is incomplete; run the declared full suite.\n",
            sel.unmapped_files.join(", ")
        ));
    }
    if !sel.functions_without_dynamic_evidence.is_empty() {
        out.push_str(&format!(
            "Functions without fresh dynamic evidence: {}\n",
            sel.functions_without_dynamic_evidence.join(", ")
        ));
    }

    if sel.tests.is_empty() {
        match &sel.coverage_note {
            Some(note) => out.push_str(&format!("No tests selected: {note}\n")),
            None => out.push_str(
                "No tests selected: the coverage store is empty or no hits match changed regions.\n",
            ),
        }
        if let Some(note) = &sel.static_note {
            out.push_str(&format!("  static reach: {note}\n"));
        }
        out.push_str(&no_coverage_footer(&sel.no_coverage_semantics));
        out.push_str(&unsupported_dynamic_footer(
            &sel.dynamic_coverage_unsupported,
        ));
        return out;
    }

    out.push_str(&format!("Change: {}\n", sel.change));
    if !sel.changed_functions.is_empty() {
        out.push_str(&format!(
            "Changed functions: {}\n",
            sel.changed_functions.join(", ")
        ));
    }
    if !sel.changed_branches.is_empty() {
        out.push_str(&format!(
            "Changed branches: {}\n",
            sel.changed_branches.join(", ")
        ));
    }
    out.push('\n');

    // Split by evidence kind for the spec's "listed separately" requirement.
    let coverage_entries: Vec<&SelectedTest> = sel
        .tests
        .iter()
        .filter(|t| t.evidence == COVERAGE_OBSERVATION)
        .collect();
    let stale_entries: Vec<&SelectedTest> = sel
        .tests
        .iter()
        .filter(|t| t.evidence == COVERAGE_OBSERVATION_STALE)
        .collect();
    let static_entries: Vec<&SelectedTest> = sel
        .tests
        .iter()
        .filter(|t| t.evidence == STATIC_REACH)
        .collect();

    if !coverage_entries.is_empty() {
        out.push_str("coverage_observation (dynamic):\n");
        out.push_str(&format!("{:<40} {}\n", "TEST", "REGIONS"));
        for entry in &coverage_entries {
            out.push_str(&format!(
                "{:<40} {}\n",
                entry.test,
                entry.regions.join(", ")
            ));
            if let Some(command) = &entry.command {
                out.push_str(&format!("  COMMAND: {command}\n"));
            }
        }
        out.push('\n');
    }

    if !stale_entries.is_empty() {
        out.push_str("coverage_observation_stale (dynamic, recorded at an older revision):\n");
        out.push_str(&format!("{:<40} {}\n", "TEST", "REGIONS"));
        for entry in &stale_entries {
            out.push_str(&format!(
                "{:<40} {}\n",
                entry.test,
                entry.regions.join(", ")
            ));
            if let Some(command) = &entry.command {
                out.push_str(&format!("  COMMAND: {command}\n"));
            }
        }
        out.push('\n');
    }

    if !static_entries.is_empty() {
        out.push_str("static_reach (graph edges):\n");
        out.push_str(&format!("{:<40} {}\n", "TEST", "REGIONS"));
        for entry in &static_entries {
            out.push_str(&format!(
                "{:<40} {}\n",
                entry.test,
                entry.regions.join(", ")
            ));
            if let Some(command) = &entry.command {
                out.push_str(&format!("  COMMAND: {command}\n"));
            }
        }
        out.push('\n');
    }

    if let Some(note) = &sel.coverage_note {
        out.push_str(&format!("coverage: {note}\n"));
    }
    if let Some(note) = &sel.static_note {
        out.push_str(&format!("static reach: {note}\n"));
    }

    // Count distinct tests: one with both evidence kinds has two entries.
    let distinct: std::collections::BTreeSet<&str> =
        sel.tests.iter().map(|t| t.test.as_str()).collect();
    out.push_str(&format!("\n{} test(s) selected.\n", distinct.len()));
    out.push_str(&no_coverage_footer(&sel.no_coverage_semantics));
    out.push_str(&unsupported_dynamic_footer(
        &sel.dynamic_coverage_unsupported,
    ));

    out
}

/// Render the selection as JSON. `coverage_note` is `null` for a fresh or
/// absent store.
pub fn render_json(sel: &Selection) -> String {
    to_json(sel).to_string()
}

/// The selection as a JSON object — the one shape shared by
/// `coverage select --json` and the `select_tests` MCP tool.
pub fn to_json(sel: &Selection) -> serde_json::Value {
    serde_json::json!({
        "change": sel.change,
        "changed_functions": sel.changed_functions,
        "functions_without_dynamic_evidence": sel.functions_without_dynamic_evidence,
        "changed_branches": sel.changed_branches,
        "unmapped_files": sel.unmapped_files,
        "no_coverage_semantics": sel.no_coverage_semantics,
        "dynamic_coverage_unsupported": sel.dynamic_coverage_unsupported,
        "static_reach_available": sel.static_reach_available,
        "static_note": sel.static_note,
        "coverage_note": sel.coverage_note,
        "tests": sel.tests.iter().map(|t| serde_json::json!({
            "test": t.test,
            "command": t.command,
            "evidence": t.evidence,
            "regions": t.regions,
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod evaluated_tests {
    use super::*;

    fn diff(path: &str) -> FileDiff {
        FileDiff {
            path: path.to_string(),
            old: None,
            new: String::new(),
        }
    }

    #[test]
    fn evaluated_languages_cover_cue_json_yaml_tpl_rhai_but_not_rs_or_md() {
        let diffs = vec![
            diff("config/model.cue"),
            diff("settings/a.json"),
            diff("settings/b.yml"),
            diff("settings/c.yaml"),
            diff("templates/t.tpl"),
            diff("hooks/h.rhai"),
            diff("src/lib.rs"),
            diff("docs/notes.md"),
        ];
        assert_eq!(
            evaluated_no_coverage_files(&diffs),
            [
                "config/model.cue",
                "hooks/h.rhai",
                "settings/a.json",
                "settings/b.yml",
                "settings/c.yaml",
                "templates/t.tpl",
            ],
            "sorted evaluated set; .rs and .md stay unclassified"
        );
    }

    #[test]
    fn footer_names_the_file_and_the_validating_tools() {
        assert_eq!(
            no_coverage_footer(&["config/model.cue".to_string()]),
            "config/model.cue: evaluated, not executed; the compile signal comes from \
             `cue vet` / `helm lint` / the hook's Rhai evaluation.\n"
        );
        assert_eq!(no_coverage_footer(&[]), "");
    }
}

#[cfg(test)]
mod static_helper_selection_tests {
    use super::*;
    use std::process::Command;

    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=selector-test",
                "-c",
                "user.email=selector-test@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .expect("git command");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn static_selection_excludes_helper_origins_and_keeps_real_test_paths() {
        let root = tempfile::tempdir().expect("fixture root");
        std::fs::create_dir_all(root.path().join("src")).expect("src dir");
        std::fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname = \"selection\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .expect("manifest");
        let initial = "pub fn checked() -> u32 { Some(1).expect(\"present\") }\n\
                       pub fn uncalled() -> u32 { Some(3).expect(\"not called\") }\n\
                       #[cfg(test)]\n\
                       mod checks {\n\
                           fn bridge() { super::checked(); }\n\
                           fn dead() { super::uncalled(); }\n\
                           #[test]\n\
                           fn real() { self::bridge(); }\n\
                           #[test]\n\
                           fn bridge_control() { super::checked(); }\n\
                       }\n";
        let source_path = root.path().join("src/lib.rs");
        std::fs::write(&source_path, initial).expect("initial source");
        git(root.path(), &["init", "-q"]);
        git(root.path(), &["add", "Cargo.toml", "src/lib.rs"]);
        git(root.path(), &["commit", "-qm", "initial source"]);

        let changed = initial
            .replace("Some(1)", "Some(2)")
            .replace("Some(3)", "Some(4)");
        std::fs::write(&source_path, &changed).expect("changed source");
        phronesis_graph::sync::rebuild(root.path()).expect("fresh test graph");

        let graph = graph_store::load(&graph_store::graph_path(root.path())).expect("graph");
        assert!(graph.iter().any(|edge| {
            edge.p == "tested_by"
                && edge.a == ["rust:selection::checked", "rust:selection::checks::bridge"]
        }));
        assert!(graph.iter().any(|edge| {
            edge.p == "test_reaches"
                && edge.a == ["rust:selection::checks::real", "rust:selection::checked"]
        }));
        assert!(graph.iter().any(|edge| {
            edge.p == "rust_test_helper" && edge.a == ["rust:selection::checks::dead"]
        }));

        let selection = select(root.path(), None).expect("select changed functions");
        assert!(
            selection.static_reach_available,
            "{:?}",
            selection.static_note
        );
        let static_tests = selection
            .tests
            .iter()
            .filter(|test| test.evidence == STATIC_REACH)
            .map(|test| test.test.as_str())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            static_tests,
            BTreeSet::from([
                "rust:selection::checks::bridge_control",
                "rust:selection::checks::real",
            ])
        );
    }
}

#[cfg(test)]
#[path = "select/unverified_runner_selection_tests.rs"]
mod unverified_runner_selection_tests;

#[cfg(test)]
mod selection_diff_regression {
    use super::*;

    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=selector-test",
                "-c",
                "user.email=selector-test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    const BASE_FEE: &str = "pub fn fee() -> i32 { 5 }\n\
                           #[cfg(test)]\n\
                           mod checks {\n\
                               #[test]\n\
                               fn exact_fee() { let actual = super::fee(); assert_eq!(actual, 5); }\n\
                           }\n";

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("fixture");
        let root = dir.path();
        std::fs::create_dir(root.join("src")).expect("source directory");
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"selector-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .expect("manifest");
        std::fs::write(root.join("src/lib.rs"), BASE_FEE).expect("source");
        std::fs::write(
            root.join("src/quote space.rs"),
            "pub fn quote() -> i32 { 2 }\n",
        )
        .expect("other source");
        git(root, &["init", "-q"]);
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        dir
    }

    fn edit_fee(root: &Path, value: i32) {
        std::fs::write(
            root.join("src/lib.rs"),
            BASE_FEE.replace("{ 5 }", &format!("{{ {value} }}")),
        )
        .expect("edit source");
    }

    #[test]
    fn selection_diff_staging_same_edit_keeps_changed_functions_and_tests() {
        let dir = project();
        let root = dir.path();
        edit_fee(root, 7);
        // Refresh from the edited source, then keep its bytes fixed through staging.
        phronesis_graph::sync::rebuild(root).expect("fresh graph");
        let unstaged = select(root, None).expect("unstaged selection");
        assert_eq!(unstaged.changed_functions, ["fn:src/lib.rs::fee"]);
        assert!(
            unstaged.tests.iter().any(|test| {
                test.test.ends_with("::checks::exact_fee") && test.evidence == STATIC_REACH
            }),
            "expected a nonempty static selection: {:?}",
            unstaged.tests
        );
        git(root, &["add", "src/lib.rs"]);
        let staged = select(root, None).expect("staged selection");
        assert_eq!(staged, unstaged);
    }

    #[test]
    fn selection_diff_mixed_changes_keep_both_paths_and_original_head() {
        let dir = project();
        let root = dir.path();
        edit_fee(root, 7);
        git(root, &["add", "src/lib.rs"]);
        edit_fee(root, 9);
        std::fs::write(
            root.join("src/quote space.rs"),
            "pub fn quote() -> i32 { 3 }\n",
        )
        .expect("other edit");
        let diffs = working_tree_diffs(root).expect("working tree diffs");
        let fee = diffs
            .iter()
            .find(|d| d.path == "src/lib.rs")
            .expect("fee path");
        let quote = diffs
            .iter()
            .find(|d| d.path == "src/quote space.rs")
            .expect("quote path");
        assert_eq!(diffs.len(), 2);
        assert_eq!(fee.old.as_deref(), Some(BASE_FEE));
        assert!(
            fee.new.contains("{ 9 }"),
            "compare on-disk content, not index"
        );
        assert_eq!(quote.old.as_deref(), Some("pub fn quote() -> i32 { 2 }\n"));
        assert_eq!(quote.new, "pub fn quote() -> i32 { 3 }\n");
    }

    #[test]
    fn selection_diff_staged_only_and_unstaged_paths_are_both_present() {
        let dir = project();
        let root = dir.path();
        edit_fee(root, 7);
        git(root, &["add", "src/lib.rs"]);
        std::fs::write(
            root.join("src/quote space.rs"),
            "pub fn quote() -> i32 { 3 }\n",
        )
        .expect("other edit");
        let diffs = working_tree_diffs(root).expect("working tree diffs");
        assert_eq!(
            diffs
                .iter()
                .map(|d| d.path.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["src/lib.rs", "src/quote space.rs"]),
        );
    }

    #[test]
    fn selection_diff_staged_rename_has_old_and_new_path() {
        let dir = project();
        let root = dir.path();
        git(root, &["mv", "src/lib.rs", "src/fee.rs"]);
        let diffs = working_tree_diffs(root).expect("working tree diffs");
        assert_eq!(diffs.len(), 2);
        let old = diffs
            .iter()
            .find(|d| d.path == "src/lib.rs")
            .expect("old path");
        let new = diffs
            .iter()
            .find(|d| d.path == "src/fee.rs")
            .expect("new path");
        assert_eq!(old.old.as_deref(), Some(BASE_FEE));
        assert!(old.new.is_empty());
        assert!(new.old.is_none());
        assert_eq!(new.new, BASE_FEE);
        let regions = changed_regions_from_diffs(&diffs).expect("changed regions");
        assert!(regions.functions.contains(&"fn:src/lib.rs::fee".into()));
        assert!(regions.functions.contains(&"fn:src/fee.rs::fee".into()));
    }

    #[test]
    fn selection_diff_clean_final_tree_even_with_staged_intermediate() {
        let dir = project();
        let root = dir.path();
        edit_fee(root, 7);
        git(root, &["add", "src/lib.rs"]);
        std::fs::write(root.join("src/lib.rs"), BASE_FEE).expect("restore");
        assert!(
            working_tree_diffs(root)
                .expect("working tree diffs")
                .is_empty()
        );
        assert!(
            select(root, None)
                .expect("selection")
                .changed_functions
                .is_empty()
        );
    }

    #[test]
    fn selection_diff_unborn_head_is_not_a_clean_selection() {
        let dir = tempfile::tempdir().expect("fixture");
        git(dir.path(), &["init", "-q"]);
        let error = select(dir.path(), None).expect_err("missing comparison base");
        assert!(format!("{error:#}").contains("git diff HEAD"));
    }

    #[test]
    fn selection_diff_unreadable_changed_file_is_not_a_clean_selection() {
        let dir = project();
        let root = dir.path();
        edit_fee(root, 7);
        std::fs::write(root.join("src/quote space.rs"), [0xff, 0xfe]).expect("non-UTF8 source");
        let selection = select(root, None).expect("readable source must still be selected");
        assert_eq!(selection.changed_functions, ["fn:src/lib.rs::fee"]);
        assert_eq!(
            to_json(&selection)["unmapped_files"],
            serde_json::json!(["src/quote space.rs"])
        );
        assert!(render_table(&selection).contains("run the declared full suite"));
    }

    #[test]
    fn selection_diff_png_keeps_source_selection_and_reports_gap_after_stage() {
        let dir = project();
        let root = dir.path();
        let image = root.join("diagram.png");
        std::fs::write(&image, [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 1]).expect("old image");
        git(root, &["add", "diagram.png"]);
        git(root, &["commit", "-qm", "binary resource"]);
        edit_fee(root, 7);
        std::fs::write(&image, [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 2]).expect("changed image");
        phronesis_graph::sync::rebuild(root).expect("fresh graph");

        let selection = select(root, None).expect("mixed selection");
        assert_eq!(selection.changed_functions, ["fn:src/lib.rs::fee"]);
        assert!(selection.tests.iter().any(|test| {
            test.test.ends_with("::checks::exact_fee") && test.evidence == STATIC_REACH
        }));
        assert_eq!(
            to_json(&selection)["unmapped_files"],
            serde_json::json!(["diagram.png"])
        );
        assert!(render_table(&selection).contains("run the declared full suite"));
        git(root, &["add", "diagram.png", "src/lib.rs"]);
        assert_eq!(select(root, None).expect("staged selection"), selection);
    }

    #[test]
    fn selection_diff_deleted_binary_and_old_binary_side_are_explicit_gaps() {
        let dir = project();
        let root = dir.path();
        std::fs::write(root.join("deleted.png"), [0xff, 0xfe]).expect("binary");
        std::fs::write(root.join("src/binary.rs"), [0xff, 0xfe]).expect("binary source");
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "binary inputs"]);
        git(root, &["rm", "deleted.png"]);
        std::fs::write(root.join("src/binary.rs"), "pub fn now_text() {}").expect("text");
        let selection = select(root, None).expect("old opaque bytes");
        assert_eq!(
            to_json(&selection)["unmapped_files"],
            serde_json::json!(["deleted.png", "src/binary.rs"])
        );
        assert!(render_table(&selection).contains("run the declared full suite"));
    }

    #[test]
    fn selection_diff_binary_valid_utf8_with_nul_is_explicit_gap() {
        let dir = project();
        let root = dir.path();
        let data = root.join("binary.dat");
        std::fs::write(&data, b"a\0b").expect("old binary");
        git(root, &["add", "binary.dat"]);
        git(root, &["commit", "-qm", "binary with nul"]);
        std::fs::write(&data, b"a\0c").expect("new binary");
        let selection = select(root, None).expect("binary-only selection");
        assert_eq!(
            to_json(&selection)["unmapped_files"],
            serde_json::json!(["binary.dat"])
        );
        assert!(render_table(&selection).contains("run the declared full suite"));
    }

    #[test]
    fn selection_diff_nested_project_uses_project_relative_paths_and_head_blobs() {
        let dir = project();
        let repo = dir.path();
        let root = repo.join("app");
        std::fs::create_dir(&root).expect("nested project");
        std::fs::rename(repo.join("src"), root.join("src")).expect("nested source");
        std::fs::rename(repo.join("Cargo.toml"), root.join("Cargo.toml")).expect("nested manifest");
        std::fs::write(repo.join("outside.txt"), "before").expect("outside path");
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-qm", "nested project"]);

        edit_fee(&root, 7);
        std::fs::write(repo.join("outside.txt"), "after").expect("outside edit");
        let diffs = working_tree_diffs(&root).expect("nested project diff");
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].path, "src/lib.rs");
        assert_eq!(diffs[0].old.as_deref(), Some(BASE_FEE));
        assert!(diffs[0].new.contains("{ 7 }"));
        let selection = select(&root, None).expect("nested selection");
        assert_eq!(selection.changed_functions, ["fn:src/lib.rs::fee"]);
        git(&root, &["add", "src/lib.rs"]);
        assert_eq!(
            select(&root, None).expect("nested staged selection"),
            selection
        );
    }
}
