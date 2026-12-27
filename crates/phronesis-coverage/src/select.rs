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

/// Run `git diff` to get the unstaged working-tree changes for tracked files.
/// Returns `(path, old_content, new_content)` triples. Files with no tracked
/// version use `None` for old content (treated as a new file).
pub fn working_tree_diffs(root: &Path) -> Result<Vec<FileDiff>> {
    let tracked = git_diff_names(root)?;
    let mut diffs = Vec::new();
    for path in &tracked {
        let old = git_show_head(root, path).ok();
        let new = match std::fs::read_to_string(root.join(path)) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error).context(format!("reading working tree file: {path}")),
        };
        if old.as_deref() != Some(new.as_str()) {
            diffs.push(FileDiff {
                path: path.clone(),
                old,
                new,
            });
        }
    }
    Ok(diffs)
}

fn git_diff_names(root: &Path) -> Result<Vec<String>> {
    let output = Command::new("git")
        .args(["diff", "--name-only"])
        .current_dir(root)
        .output()
        .context("running git diff --name-only")?;
    if !output.status.success() {
        return Ok(Vec::new());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

fn git_show_head(root: &Path, path: &str) -> Result<String> {
    let output = Command::new("git")
        .args(["show", &format!("HEAD:{path}")])
        .current_dir(root)
        .output()
        .context(format!("running git show HEAD:{path}"))?;
    if !output.status.success() {
        return Err(anyhow::anyhow!("git show failed for {path}"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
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

    let diffs = working_tree_diffs(root).unwrap_or_default();
    let regions = changed_regions_from_diffs_with(&diffs, |diff| {
        crate::region_map::changed_regions_in_with_provider(
            root,
            &diff.path,
            diff.old.as_deref().unwrap_or(""),
            &diff.new,
            packs,
        )
    })?;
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
