//! Coverage collector (SPEC-coverage-evidence §2/§8): normalize cargo-llvm-cov
//! JSON exports into per-test `HitRecord`s, validated against the region map.
//!
//! Design constraint — one source of truth for region identity: function
//! idents and branch anchors come from `region_map` itself (tree-sitter over
//! the covered source), never from a reimplementation. A record is emitted
//! only when the region map independently produces that identity, so the
//! collector cannot drift from what hydration will join against. An LLVM
//! branch region covers an individual sub-condition (`x` in `if x && y`)
//! while the region map anchors the whole condition expression, so branch
//! hits are attributed to the enclosing `if_expression` site by span
//! containment (tightest match wins) and dropped when no site contains them.
//!
//! Input: one llvm-cov JSON export per test (per-test isolation — each test
//! ran alone under coverage, so every executed region in that run is
//! attributable to that test). `test` labels come from the caller.

use crate::{NoopPackSelectionProvider, PackSelectionProvider};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use crate::region_map::{
    AsyncFunctionBodySite, BranchSite, FunctionSite, extract_async_function_body_sites,
    extract_branch_sites, function_region_id,
};
use crate::store::HitRecord;

/// One llvm-cov JSON export: `{"data": [{files, functions, totals}]}`.
#[derive(Debug, Deserialize)]
pub struct LlvmCovDocument {
    data: Vec<LlvmCovData>,
}

#[derive(Debug, Deserialize)]
struct LlvmCovData {
    #[serde(default)]
    functions: Vec<LlvmCovFunction>,
}

#[derive(Debug, Deserialize)]
struct LlvmCovFunction {
    name: String,
    #[serde(default)]
    count: u64,
    /// Lines and columns are one-based. The zero-based file ID follows
    /// the count at index 5. Only primary source regions are attributable.
    #[serde(default)]
    regions: Vec<Vec<u64>>,
    /// Branches have two counts (true and false) before the file ID at 6.
    #[serde(default)]
    branches: Vec<Vec<u64>>,
    #[serde(default)]
    filenames: Vec<String>,
}

impl LlvmCovFunction {
    /// Expansion coordinates are relative to their own file. Older five-field
    /// rows have an implicit primary file only in a single-file document.
    fn in_primary_file(&self, row: &[u64], file_id_slot: usize) -> bool {
        row.get(file_id_slot) == Some(&0) || (row.len() == 5 && self.filenames.len() == 1)
    }
}

/// Leaf identifier from a demangled path, filtered to what tree-sitter would
/// name a function. It only narrows the candidate sites in the covered file;
/// the qualified site is chosen by span (see `collect_from_documents`).
/// Plain identifiers only — closures (`{closure#0}`),
/// generic wrappers (`<impl ...>`), and anonymous items are dropped.
/// Public because the leaf-ident contract is part of the collector's
/// testable surface (impl methods pass; closures do not).
pub fn leaf_ident(demangled: &str) -> Option<String> {
    let mut parts = path_segments(demangled)?;
    if parts.last().is_some_and(|part| is_generic_arguments(part)) {
        parts.pop();
    }
    if parts
        .iter()
        .any(|part| part.starts_with("<impl ") || part.starts_with("{closure#"))
    {
        return None;
    }
    let leaf = parts.last()?.trim();
    let mut chars = leaf.chars();
    if !chars
        .next()
        .map(|c| c.is_ascii_alphabetic() || c == '_')
        .unwrap_or(false)
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    Some(leaf.to_string())
}

/// Split a rustc-demangled path at a delimiter only when it is outside
/// nested type, tuple, array, and anonymous-item groups. Reject malformed
/// group structure instead of recovering a suffix from the inside of a type.
fn split_top_level<'a>(input: &'a str, delimiter: &str) -> Option<Vec<&'a str>> {
    if delimiter.is_empty() {
        return None;
    }
    let bytes = input.as_bytes();
    let mut pieces = Vec::new();
    let mut groups = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'<' | b'(' | b'[' | b'{' => groups.push(bytes[i]),
            b'>' if i == 0 || bytes[i - 1] != b'-' => {
                if groups.pop() != Some(b'<') {
                    return None;
                }
            }
            b')' => {
                if groups.pop() != Some(b'(') {
                    return None;
                }
            }
            b']' => {
                if groups.pop() != Some(b'[') {
                    return None;
                }
            }
            b'}' => {
                if groups.pop() != Some(b'{') {
                    return None;
                }
            }
            _ => {}
        }
        if groups.is_empty() && bytes[i..].starts_with(delimiter.as_bytes()) {
            pieces.push(input.get(start..i)?);
            i += delimiter.len();
            start = i;
        } else {
            i += 1;
        }
    }
    if !groups.is_empty() {
        return None;
    }
    pieces.push(input.get(start..)?);
    Some(pieces)
}

fn path_segments(path: &str) -> Option<Vec<&str>> {
    let parts = split_top_level(path, "::")?;
    if parts.iter().any(|part| part.trim().is_empty()) {
        return None;
    }
    Some(parts.into_iter().map(str::trim).collect())
}

/// True for a complete final `::<...>` component with at least one
/// non-empty argument. Path splitting has already checked its delimiters.
fn is_generic_arguments(part: &str) -> bool {
    let Some(inner) = part
        .strip_prefix('<')
        .and_then(|value| value.strip_suffix('>'))
    else {
        return false;
    };
    if inner.trim().is_empty() {
        return false;
    }
    let Some(args) = split_top_level(inner, ",") else {
        return false;
    };
    args.iter()
        .enumerate()
        .all(|(index, arg)| !arg.trim().is_empty() || index + 1 == args.len())
}

/// llvm-cov path -> repo-root-relative source path. Anchored on the last
/// `/crates/` component, which holds for the main checkout and for
/// `phronesis-wt/<name>/` worktrees alike. Relative paths pass through.
pub fn repo_rel(path: &str) -> Option<String> {
    if let Some(i) = path.rfind("/crates/") {
        return Some(path[i + 1..].to_string());
    }
    let rel = path.trim_start_matches("./");
    if rel.starts_with("crates/") {
        return Some(rel.to_string());
    }
    None
}

/// Which source files a record may target. Coverage of test binaries,
/// benches, and build scripts is not production evidence.
pub(super) fn is_wanted_source(rel: &str) -> bool {
    crate::language::language_for_path(rel).is_some_and(|l| (l.is_wanted_source)(rel))
}

/// Compare nominal type names. The source spells generic parameters while
/// rustc emits concrete arguments and may include crate disambiguators.
fn nominal_type(path: &str) -> Option<&str> {
    let mut parts = path_segments(path)?;
    if parts.last().is_some_and(|part| is_generic_arguments(part)) {
        parts.pop();
    }
    let name = parts.last()?.split('<').next()?.trim();
    (!name.is_empty()).then_some(name)
}

/// A plain module path says nothing about the receiver. Only rustc's
/// explicit `<Type>` or `<Type as Trait>` can contradict the parsed method.
fn matches_async_qualifier(symbol: &str, body: &AsyncFunctionBodySite) -> bool {
    let symbol = symbol.trim();
    if !symbol.starts_with('<') {
        return true;
    }
    let Some(qualifier) = path_segments(symbol)
        .and_then(|parts| parts.first().copied())
        .and_then(|part| part.strip_prefix('<')?.strip_suffix('>'))
        .and_then(|part| split_top_level(part, " as "))
    else {
        return false;
    };
    let receiver = body.receiver.as_deref().and_then(nominal_type);
    let source_trait = body.trait_name.as_deref().and_then(nominal_type);
    match qualifier.as_slice() {
        [ty] => receiver.is_some() && receiver == nominal_type(ty),
        // A trait's default method has no concrete receiver in the source.
        [ty, tr] => {
            source_trait.is_some()
                && source_trait == nominal_type(tr)
                && (body.receiver.is_none() || (receiver.is_some() && receiver == nominal_type(ty)))
        }
        _ => false,
    }
}

/// The shortest span on a line may belong to a different method. Keep a
/// plain symbol on a shared signature line only if both its position and
/// its explicit method qualifier rule out the async constructor.
fn could_be_constructor(
    body: &AsyncFunctionBodySite,
    site: &FunctionSite,
    symbol: &str,
    point: (u64, u64),
) -> bool {
    if body.item_path == site.item_path {
        return true;
    }
    if body.name != site.name() || !(body.declaration.0..=body.start_line).contains(&point.0) {
        return false;
    }
    point.1 == 0
        || (body.declaration..=(body.start_line, body.start_column)).contains(&point)
        || matches_async_qualifier(symbol, body)
}

/// Convert already-collected llvm-cov JSON exports into per-test hit
/// records. `docs` pairs a test label with the parsed export; `root` resolves
/// the repo-relative source paths. Self-validating: every fn hit must land on
/// a function site tree-sitter names in that exact file (same leaf name, span
/// holding the function's first region), and branch hits must fall inside an
/// `extract_branch_sites` span for that same site. Region ids are the sites'
/// qualified ids (`region_map` grammar), never rebuilt here.
pub fn collect_from_documents(
    root: &Path,
    revision: &str,
    docs: &[(String, LlvmCovDocument)],
) -> Result<Vec<HitRecord>> {
    collect_from_documents_with_provider(root, revision, docs, &NoopPackSelectionProvider)
}

/// [`collect_from_documents`] with the host's language packs.
pub fn collect_from_documents_with_provider(
    root: &Path,
    revision: &str,
    docs: &[(String, LlvmCovDocument)],
    packs: &dyn PackSelectionProvider,
) -> Result<Vec<HitRecord>> {
    let mut out: Vec<HitRecord> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut fn_maps: HashMap<String, Vec<FunctionSite>> = HashMap::new();
    let mut async_body_maps: HashMap<String, Vec<AsyncFunctionBodySite>> = HashMap::new();
    let mut branch_maps: HashMap<String, Vec<BranchSite>> = HashMap::new();

    for (test, doc) in docs {
        let Some(data) = doc.data.first() else {
            bail!("llvm-cov export has no data[0]");
        };
        for f in &data.functions {
            if f.count == 0 || f.filenames.is_empty() {
                continue;
            }
            let Some(rel) = repo_rel(&f.filenames[0]) else {
                continue;
            };
            if !is_wanted_source(&rel) {
                continue;
            }
            let Some(first_region) = f
                .regions
                .first()
                .filter(|region| f.in_primary_file(region, 5))
            else {
                continue;
            };
            let start = first_region[0];
            let end = f
                .regions
                .iter()
                .rfind(|region| f.in_primary_file(region, 5))
                .and_then(|region| region.get(2))
                .copied()
                .unwrap_or(start);
            let dem = rustc_demangle::demangle(&f.name).to_string();
            let (region, item_path) = if let Some(ident) = leaf_ident(&dem) {
                let fns = fn_map(root, &mut fn_maps, &rel, packs)?;
                // Async function symbols cover only future construction. Their
                // body is attributed below from the compiler's closure#0 token.
                let Some(site) = fns
                    .iter()
                    .filter(|site| site.name() == ident)
                    .filter(|site| start >= site.start_line && start <= site.end_line)
                    .min_by_key(|site| {
                        (
                            site.end_line.saturating_sub(site.start_line),
                            site.start_line,
                        )
                    })
                else {
                    continue;
                };
                if rel.ends_with(".rs")
                    && async_body_map(root, &mut async_body_maps, &rel)?
                        .iter()
                        .any(|body| {
                            could_be_constructor(body, site, &dem, (start, first_region[1]))
                        })
                {
                    continue;
                }
                (site.region_id(&rel), site.item_path.as_str())
            } else if let Some(ident) = async_closure_parent_ident(&dem) {
                // A closure token is eligible only when its first positive
                // region starts at the exact opening brace of one named async
                // function in this same file. Nested/ordinary closures cannot
                // satisfy both the terminal symbol shape and source position.
                if !rel.ends_with(".rs") || first_region.get(5) != Some(&0) || first_region[4] == 0
                {
                    continue;
                }
                let start_column = first_region[1];
                let matching_bodies: Vec<&AsyncFunctionBodySite> =
                    async_body_map(root, &mut async_body_maps, &rel)?
                        .iter()
                        .filter(|body| {
                            body.name == ident
                                && body.start_line == start
                                && body.start_column == start_column
                                && matches_async_qualifier(&dem, body)
                        })
                        .collect();
                let [body] = matching_bodies.as_slice() else {
                    continue;
                };
                (
                    function_region_id(&rel, &body.item_path),
                    body.item_path.as_str(),
                )
            } else {
                continue;
            };
            let rec = HitRecord {
                v: crate::store::COVERAGE_FORMAT,
                kind: "hit".into(),
                test: test.clone(),
                region,
                file: rel.clone(),
                start_line: start,
                end_line: end,
                hit_kind: "region".into(),
                revision: revision.to_string(),
                tool: "cargo-llvm-cov".into(),
            };
            if seen.insert((test.clone(), rec.region.clone(), rec.file.clone())) {
                out.push(rec);
            }
            let sites = branch_map(root, &mut branch_maps, &rel)?;
            for br in &f.branches {
                if !f.in_primary_file(br, 6) || br[4] == 0 {
                    continue;
                }
                let (line, _col, eline, _ecol, _count) = (br[0], br[1], br[2], br[3], br[4]);
                let best = sites
                    .iter()
                    .filter(|s| s.function == item_path)
                    .filter(|s| line >= s.start_line && line <= s.end_line)
                    .min_by_key(|s| (s.end_line.saturating_sub(s.start_line), s.start_line));
                let Some(site) = best else { continue };
                let rec = HitRecord {
                    v: crate::store::COVERAGE_FORMAT,
                    kind: "hit".into(),
                    test: test.clone(),
                    region: site.region_id(&rel),
                    file: rel.clone(),
                    start_line: line,
                    end_line: eline,
                    hit_kind: "branch".into(),
                    revision: revision.to_string(),
                    tool: "cargo-llvm-cov".into(),
                };
                if seen.insert((test.clone(), rec.region.clone(), rec.file.clone())) {
                    out.push(rec);
                }
            }
        }
    }
    // A valid pre-upgrade store at this same revision may count construction
    // of a future. Label the batch only if it includes an async body hit.
    // Every branch already has a function hit, and imports require one tool.
    let async_regions: BTreeSet<_> = async_body_maps
        .iter()
        .flat_map(|(file, bodies)| {
            bodies
                .iter()
                .map(move |body| function_region_id(file, &body.item_path))
        })
        .collect();
    if !async_regions.is_empty() && out.iter().any(|hit| async_regions.contains(&hit.region)) {
        for hit in &mut out {
            hit.tool.push_str("+body-v1");
        }
    }
    Ok(out)
}

/// Extract a closure parent only for the compiler-generated outer async
/// body token. Preserve the public leaf_ident rule that rejects closures.
fn async_closure_parent_ident(demangled: &str) -> Option<String> {
    let mut parts = path_segments(demangled)?;
    if parts.pop()? != "{closure#0}" {
        return None;
    }
    leaf_ident(&parts.join("::"))
}

fn async_body_map<'m>(
    root: &Path,
    cache: &'m mut HashMap<String, Vec<AsyncFunctionBodySite>>,
    rel: &str,
) -> Result<&'m [AsyncFunctionBodySite]> {
    if !cache.contains_key(rel) {
        let source = std::fs::read_to_string(root.join(rel))
            .with_context(|| format!("reading covered source: {rel}"))?;
        cache.insert(rel.to_string(), extract_async_function_body_sites(&source)?);
    }
    cache
        .get(rel)
        .map(Vec::as_slice)
        .context("Rust async body sites missing after insertion")
}

fn fn_map<'m>(
    root: &Path,
    cache: &'m mut HashMap<String, Vec<FunctionSite>>,
    rel: &str,
    packs: &dyn PackSelectionProvider,
) -> Result<&'m Vec<FunctionSite>> {
    if !cache.contains_key(rel) {
        let src = std::fs::read_to_string(root.join(rel))
            .with_context(|| format!("reading covered source: {rel}"))?;
        cache.insert(
            rel.to_string(),
            crate::region_map::extract_function_sites_in_with_provider(root, rel, &src, packs)?,
        );
    }
    Ok(cache.get(rel).expect("just inserted"))
}

fn branch_map<'m>(
    root: &Path,
    cache: &'m mut HashMap<String, Vec<BranchSite>>,
    rel: &str,
) -> Result<&'m Vec<BranchSite>> {
    if !cache.contains_key(rel) {
        let src = std::fs::read_to_string(root.join(rel))
            .with_context(|| format!("reading covered source: {rel}"))?;
        cache.insert(rel.to_string(), extract_branch_sites(&src)?);
    }
    Ok(cache.get(rel).expect("just inserted"))
}

/// Read one llvm-cov JSON export written by `cargo llvm-cov --output-path`.
pub fn read_document(path: &Path) -> Result<LlvmCovDocument> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading llvm-cov export: {}", path.display()))?;
    serde_json::from_str(&text)
        .with_context(|| format!("parsing llvm-cov export: {}", path.display()))
}

/// Serialize records to the normalized export JSONL format.
pub fn write_export(records: &[HitRecord], out: &Path) -> Result<()> {
    use std::io::Write as _;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut fh = std::fs::File::create(out)?;
    for r in records {
        serde_json::to_writer(&mut fh, r)?;
        fh.write_all(b"\n")?;
    }
    Ok(())
}

/// Discover test names in a phronesis-mcp test binary via `cargo test --list`.
pub fn list_tests(bin: &str) -> Result<Vec<String>> {
    let out = std::process::Command::new("cargo")
        .args(["test", "-p", "phronesis-mcp", "--test", bin, "--", "--list"])
        .output()
        .context("running cargo test --list")?;
    anyhow::ensure!(out.status.success(), "cargo test --list failed for {bin}");
    let mut names = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(name) = line.strip_suffix(": test").filter(|name| !name.is_empty()) {
            names.push(name.to_string());
        }
    }
    Ok(names)
}

/// Run one test in isolation under coverage (SPEC §2: per-test attribution by
/// isolation) and write its llvm-cov JSON export to `out`.
pub fn run_isolated(bin: &str, test: &str, out: &Path) -> Result<()> {
    let status = std::process::Command::new("cargo")
        .args([
            "+nightly",
            "llvm-cov",
            "--json",
            "--branch",
            "-p",
            "phronesis-mcp",
            "--test",
            bin,
            "--output-path",
        ])
        .arg(out)
        .args(["--", "--exact", test, "--test-threads=1"])
        .status()
        .context("spawning cargo llvm-cov")?;
    anyhow::ensure!(status.success(), "llvm-cov run failed for {bin}::{test}");
    Ok(())
}

/// Most dirty paths named in the refusal/warning before eliding the rest.
const DIRTY_PATHS_SHOWN: usize = 20;

/// Tracked files under `root` whose working-tree or index content differs
/// from HEAD (staged or unstaged), as project-root-relative paths (even
/// when that root is nested inside a Git repository).
///
/// Untracked files are ignored: the test run and the region maps read
/// covered sources the collector keeps (`crates/**/src/*.rs`), and a new
/// source file only becomes coverage evidence through a tracked `mod`
/// declaration or `Cargo.toml` edit, which this check does see.
/// `.phronesis/` is excluded: it is tool state that hooks rewrite during a
/// session (context, journey, confidence), not an input to the tests or the
/// region map.
pub fn dirty_tracked_paths(root: &Path) -> Result<Vec<String>> {
    let out = std::process::Command::new("git")
        .args([
            "diff",
            "HEAD",
            "--name-only",
            "--relative",
            "--no-renames",
            "-z",
            "--",
            ".",
            ":(exclude).phronesis",
        ])
        .current_dir(root)
        .output()
        .context("running git diff HEAD --name-only")?;
    anyhow::ensure!(
        out.status.success(),
        "git diff HEAD failed in {}: {}",
        root.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(std::str::from_utf8(&out.stdout)
        .context("git diff HEAD returned a non-UTF-8 path")?
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect())
}

/// Guard for stamping `revision` on evidence (SPEC §3.1: evidence is keyed
/// to the revision that produced the observation). The tests run on, and
/// the region maps are read from, the working tree, so a tree that differs
/// from HEAD produces evidence HEAD never had.
///
/// Returns `Ok(None)` for a clean tree, `Err` naming the dirty paths when
/// `allow_dirty` is false, and `Ok(Some(warning))` when it is true.
pub fn check_clean_tree(root: &Path, revision: &str, allow_dirty: bool) -> Result<Option<String>> {
    let dirty = dirty_tracked_paths(root)?;
    if dirty.is_empty() {
        return Ok(None);
    }
    let mut listed: Vec<&str> = dirty
        .iter()
        .take(DIRTY_PATHS_SHOWN)
        .map(String::as_str)
        .collect();
    let more = dirty.len().saturating_sub(DIRTY_PATHS_SHOWN);
    let elided = format!("... and {more} more");
    if more > 0 {
        listed.push(&elided);
    }
    let paths = listed.join("\n  ");
    if allow_dirty {
        return Ok(Some(format!(
            "warning: --allow-dirty: evidence is stamped {revision} (HEAD) but was \
             produced from a working tree with {} modified tracked file(s):\n  {paths}",
            dirty.len()
        )));
    }
    bail!(
        "refusing to collect: {} tracked file(s) differ from HEAD ({revision}), so the \
         evidence would be stamped with a revision that did not produce it:\n  {paths}\n\
         Commit or stash the changes, or pass --allow-dirty to stamp HEAD anyway.",
        dirty.len()
    )
}

#[cfg(test)]
mod python_source_tests {
    use super::is_wanted_source;
    #[test]
    fn source_filter_handles_python_and_existing_rust_rules() {
        assert!(is_wanted_source("crates/x/src/lib.rs"));
        assert!(!is_wanted_source("crates/x/src/bin/main.rs"));
        assert!(is_wanted_source("pkg/store.py"));
        assert!(is_wanted_source("setup.py"));
        assert!(!is_wanted_source("tests/test_store.py"));
        assert!(!is_wanted_source("pkg/tests/helpers.py"));
        assert!(!is_wanted_source("pkg/store_test.py"));
        assert!(!is_wanted_source("test_root.py"));
        assert!(!is_wanted_source("pkg/conftest.py"));
        assert!(!is_wanted_source("README.md"));
    }
}

#[cfg(test)]
mod generic_leaf_tests {
    use super::leaf_ident;

    #[test]
    fn extracts_only_the_function_before_balanced_final_generic_arguments() {
        assert_eq!(
            leaf_ident("generic::unpack::<alloc::vec::Vec<core::option::Option<u8>>>").as_deref(),
            Some("unpack")
        );
        assert_eq!(
            leaf_ident("crate::module::finish::<(alpha::Left, beta::Right)>").as_deref(),
            Some("finish")
        );
        assert_eq!(
            leaf_ident("std::vec::Vec::<core::option::Option<u8>>::new").as_deref(),
            Some("new")
        );
        assert_eq!(
            leaf_ident("generic::accept::<generic::make::{closure#0}>").as_deref(),
            Some("accept")
        );
        assert_eq!(
            leaf_ident("generic::call::<fn() -> core::option::Option<u8>>").as_deref(),
            Some("call")
        );
        assert_eq!(
            leaf_ident("<WhenClause as Deserialize<'de>>::deserialize::<alloc::vec::Vec<u8>>")
                .as_deref(),
            Some("deserialize")
        );
    }

    #[test]
    fn rejects_closures_anonymous_wrappers_and_malformed_generic_groups() {
        for name in [
            "a::b::compact::{closure#0}",
            "<impl Iterator>::next",
            "<alloc::vec::Vec<core::option::Option<u8>>>",
            "generic::unpack::<Vec<Option<u8>>",
            "generic::unpack::<(u8, u16>",
            "generic::unpack::<,>",
            "generic::unpack::<T,,U>",
            "generic::unpack::<T><U>",
        ] {
            assert_eq!(leaf_ident(name), None, "{name}");
        }
    }
}
