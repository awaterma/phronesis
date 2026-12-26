//! Import lcov line and function counters as per-test function-region evidence.
#[cfg(test)]
use crate::region_map::extract_function_sites_for;
use crate::{NoopPackSelectionProvider, PackSelectionProvider};
use crate::{
    collect::is_wanted_source,
    region_map::FunctionSite,
    store::{COVERAGE_FORMAT, HitRecord},
};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Default)]
pub struct LcovFile {
    pub test_name: Option<String>,
    pub files: Vec<LcovSource>,
}
#[derive(Debug, Default)]
pub struct LcovSource {
    pub path: String,
    pub function_hits: Vec<(String, u64)>,
    pub line_hits: Vec<(u64, u64)>,
}

pub fn parse_lcov(text: &str) -> Result<LcovFile> {
    let mut out = LcovFile::default();
    let mut current: Option<LcovSource> = None;
    for line in text.lines() {
        if let Some(t) = line.strip_prefix("TN:") {
            if !t.is_empty() {
                if let Some(existing) = &out.test_name
                    && existing != t
                {
                    bail!(
                        "distinct TN identities in one LCOV file: {existing:?} and {t:?}; split reports by test"
                    );
                }
                out.test_name = Some(t.to_string());
            }
        } else if let Some(sf) = line.strip_prefix("SF:") {
            if let Some(old) = current.take() {
                out.files.push(old);
            }
            current = Some(LcovSource {
                path: sf.into(),
                ..Default::default()
            });
        } else if let Some(v) = line.strip_prefix("FNDA:") {
            if let Some(src) = current.as_mut() {
                let (count, name) = v.split_once(',').context("invalid FNDA")?;
                src.function_hits.push((name.into(), count.parse()?));
            }
        } else if let Some(v) = line.strip_prefix("DA:") {
            if let Some(src) = current.as_mut() {
                let mut p = v.split(',');
                let line = p.next().context("invalid DA")?.parse()?;
                let count = p.next().context("invalid DA")?.parse()?;
                src.line_hits.push((line, count));
            }
        } else if line == "end_of_record"
            && let Some(old) = current.take()
        {
            out.files.push(old);
        }
    }
    if let Some(old) = current {
        out.files.push(old);
    }
    Ok(out)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Relativized {
    Path(String),
    Missing,
    Ambiguous(Vec<String>),
}
fn clean(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => return None,
            Component::Normal(s) => out.push(s),
            Component::RootDir | Component::Prefix(_) => {}
        }
    }
    Some(out)
}
/// Only ordinary repository files qualify; do not follow source symlinks.
pub fn manifest_source_path(root: &Path, rel: &str) -> Result<PathBuf> {
    let path = Path::new(rel);
    if path.is_absolute() || clean(path).as_deref() != Some(path) {
        bail!("unsafe coverage source path: {rel}");
    }
    let mut current = root.to_path_buf();
    for part in path.components() {
        current.push(part.as_os_str());
        if std::fs::symlink_metadata(&current)?
            .file_type()
            .is_symlink()
        {
            bail!("coverage source traverses a symlink: {rel}");
        }
    }
    if !current.is_file() {
        bail!("coverage source is not a file: {rel}");
    }
    Ok(current)
}

pub fn relativize(root: &Path, sf: &str) -> Relativized {
    let p = Path::new(sf);
    if p.components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Relativized::Missing;
    }
    if !p.is_absolute() {
        return clean(p)
            .filter(|r| manifest_source_path(root, &r.to_string_lossy()).is_ok())
            .map(|r| Relativized::Path(r.to_string_lossy().replace('\\', "/")))
            .unwrap_or(Relativized::Missing);
    }
    if let Ok(r) = p.strip_prefix(root) {
        return clean(r)
            .filter(|r| manifest_source_path(root, &r.to_string_lossy()).is_ok())
            .map(|r| Relativized::Path(r.to_string_lossy().replace('\\', "/")))
            .unwrap_or(Relativized::Missing);
    }
    let parts: Vec<_> = p
        .components()
        .filter_map(|c| {
            if let Component::Normal(s) = c {
                Some(s)
            } else {
                None
            }
        })
        .collect();
    let mut candidates = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                if matches!(
                    entry.file_name().to_str(),
                    Some(".git" | "target" | "node_modules")
                ) || entry.file_name().to_string_lossy().starts_with("bazel-")
                {
                    continue;
                }
                pending.push(path);
                continue;
            }
            if !path.is_file() {
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel_parts: Vec<_> = rel
                .components()
                .filter_map(|c| {
                    if let Component::Normal(s) = c {
                        Some(s)
                    } else {
                        None
                    }
                })
                .collect();
            for n in 1..=rel_parts.len().min(parts.len()) {
                if rel_parts[rel_parts.len() - n..]
                    .iter()
                    .zip(&parts[parts.len() - n..])
                    .all(|(a, b)| a == b)
                {
                    candidates.push((n, rel.to_path_buf()));
                }
            }
        }
    }
    let Some(max) = candidates.iter().map(|x| x.0).max() else {
        return Relativized::Missing;
    };
    let best: Vec<_> = candidates
        .into_iter()
        .filter(|x| x.0 == max)
        .map(|x| x.1.to_string_lossy().replace('\\', "/"))
        .collect();
    if best.len() == 1 {
        Relativized::Path(best[0].clone())
    } else {
        Relativized::Ambiguous(best)
    }
}

#[derive(Debug, Deserialize)]
pub struct Manifest {
    pub revision: String,
    pub files: BTreeMap<String, String>,
    /// The JS collection runner that wrote this manifest (`vitest`, `jest`,
    /// `node`); recorded for humans and re-collection, ignored by import
    /// verification — the evidence tool string (`c8+vitest`, …) carries the
    /// runner into `select`.
    #[serde(default)]
    pub runner: Option<String>,
}
impl Manifest {
    pub fn read(dir: &Path) -> Result<Self> {
        Ok(serde_json::from_slice(
            &std::fs::read(dir.join("manifest.json")).context("reading lcov manifest")?,
        )?)
    }
}

pub fn hit_sites<'a>(
    sites: &'a [FunctionSite],
    src: &LcovSource,
    lang: &crate::language::CoverageLanguage,
) -> (Vec<&'a FunctionSite>, Vec<&'a FunctionSite>) {
    let mut hit = Vec::new();
    let mut unattributable = Vec::new();
    for site in sites {
        // A single producer counter is still ambiguous when several AST sites
        // share its bare name: `exports.f` may be named differently by V8 while
        // a free `f` supplies the sole bare FNDA entry. Never transfer that
        // counter (including a zero) to a different qualified function.
        let unique_site_name = sites
            .iter()
            .filter(|other| other.name() == site.name())
            .count()
            == 1;
        let counts: Vec<u64> = src
            .function_hits
            .iter()
            .filter(|(name, _)| unique_site_name && name == site.name())
            .map(|(_, count)| *count)
            .collect();
        // An explicit, unambiguous zero invocation count overrides line
        // counters that producers may mark during module loading.
        if counts.as_slice() == [0] {
            continue;
        }
        if lang.id == "go" {
            // Go reports statement counters, not declaration execution. A DA
            // shared by two declarations cannot identify either invocation.
            if src.line_hits.iter().any(|(line, count)| {
                *count > 0
                    && *line >= site.body_start_line
                    && (*line < site.end_line
                        || site.body_start_line == site.end_line && *line == site.end_line)
                    && sites
                        .iter()
                        .filter(|other| *line >= other.start_line && *line <= other.end_line)
                        .count()
                        == 1
            }) {
                hit.push(site);
            }
        } else if (lang.is_one_liner)(site) {
            if !lang.one_liner_needs_fnda {
                // Producer has no reliable FNDA names (mangled or absent):
                // never attribute from the DA of the declaration line alone.
                unattributable.push(site);
            } else {
                match counts.as_slice() {
                    [n] if *n > 0 => hit.push(site),
                    // No FNDA entry for this name: nothing to attribute from.
                    [] => unattributable.push(site),
                    // Exactly one zero-count entry: never attribute, and do
                    // not flag a gap either (the site exists and did not run).
                    [_] => {}
                    // Several FNDA entries share this bare name — overloads
                    // (e.g. JaCoCo `load()` vs `load(int)`) or same-named
                    // functions in different classes. A first-match could
                    // credit an unexecuted site with another's count: fail
                    // safe and leave it unattributed.
                    [_, _, ..] => unattributable.push(site),
                }
            }
        } else {
            // JS and Lua producers can credit closing delimiters when a
            // module loads. Keep the full span for change identity, but
            // never infer invocation from that ending row alone.
            let exclude_end = matches!(lang.id, "typescript" | "lua");
            if src.line_hits.iter().any(|(line, count)| {
                *count > 0
                    && *line >= site.body_start_line
                    && if exclude_end {
                        *line < site.end_line
                    } else {
                        *line <= site.end_line
                    }
            }) {
                hit.push(site);
            } else if exclude_end
                && src
                    .line_hits
                    .iter()
                    .any(|(line, count)| *count > 0 && *line == site.end_line)
            {
                unattributable.push(site);
            }
        }
    }
    (hit, unattributable)
}

#[derive(Debug, Default)]
pub struct LcovDirSummary {
    pub files: usize,
    pub tests: usize,
    pub records: usize,
    pub unresolved_sf: Vec<String>,
    pub ambiguous_sf: Vec<String>,
    pub filtered_sf: Vec<String>,
    pub no_regions: Vec<String>,
    pub unattributable: Vec<String>,
}

pub fn records_from_sources(
    root: &Path,
    sources: Vec<(String, Vec<LcovSource>)>,
    tool: &str,
    revision: &str,
) -> Result<(Vec<HitRecord>, LcovDirSummary)> {
    records_from_sources_with_provider(root, sources, tool, revision, &NoopPackSelectionProvider)
}

/// [`records_from_sources`] with the host's language packs.
pub fn records_from_sources_with_provider(
    root: &Path,
    sources: Vec<(String, Vec<LcovSource>)>,
    tool: &str,
    revision: &str,
    packs: &dyn PackSelectionProvider,
) -> Result<(Vec<HitRecord>, LcovDirSummary)> {
    let mut summary = LcovDirSummary {
        files: sources.iter().map(|(_, files)| files.len()).sum(),
        tests: sources.len(),
        ..Default::default()
    };
    let mut cache: BTreeMap<String, Vec<FunctionSite>> = BTreeMap::new();
    let mut records = Vec::new();
    for (test, files) in sources {
        for source in files {
            let rel = match relativize(root, &source.path) {
                Relativized::Path(p) => p,
                Relativized::Missing => {
                    summary.unresolved_sf.push(source.path);
                    continue;
                }
                Relativized::Ambiguous(c) => {
                    summary
                        .ambiguous_sf
                        .push(format!("{} -> {}", source.path, c.join(" | ")));
                    continue;
                }
            };
            if !is_wanted_source(&rel) {
                summary.filtered_sf.push(rel);
                continue;
            }
            if !cache.contains_key(&rel) {
                cache.insert(
                    rel.clone(),
                    crate::region_map::extract_function_sites_in_with_provider(
                        root,
                        &rel,
                        &std::fs::read_to_string(root.join(&rel))?,
                        packs,
                    )?,
                );
            }
            let sites = &cache[&rel];
            if sites.is_empty() {
                summary.no_regions.push(rel);
                continue;
            }
            let Some(lang) = crate::language::language_for_path(&rel) else {
                continue;
            };
            let (hit, unattr) = hit_sites(sites, &source, lang);
            summary.unattributable.extend(unattr.iter().map(|s| {
                format!(
                    "{}::{}: one-line function, no FNDA ({})",
                    rel, s.item_path, lang.id
                )
            }));
            for site in hit {
                records.push(HitRecord {
                    v: COVERAGE_FORMAT,
                    kind: "hit".into(),
                    test: test.clone(),
                    region: site.region_id(&rel),
                    file: rel.clone(),
                    start_line: site.start_line,
                    end_line: site.end_line,
                    hit_kind: "region".into(),
                    revision: revision.into(),
                    tool: tool.into(),
                });
            }
        }
    }
    summary.records = records.len();
    if records.is_empty() {
        bail!("no coverage records from JaCoCo sources");
    }
    Ok((records, summary))
}

pub fn records_from_lcov_dir(
    root: &Path,
    dir: &Path,
    tool: &str,
    revision: &str,
) -> Result<(Vec<HitRecord>, LcovDirSummary)> {
    records_from_lcov_dir_with_provider(root, dir, tool, revision, &NoopPackSelectionProvider)
}

/// [`records_from_lcov_dir`] with the host's language packs.
pub fn records_from_lcov_dir_with_provider(
    root: &Path,
    dir: &Path,
    tool: &str,
    revision: &str,
    packs: &dyn PackSelectionProvider,
) -> Result<(Vec<HitRecord>, LcovDirSummary)> {
    records_from_lcov_dir_with_options_and_provider(
        root,
        dir,
        tool,
        revision,
        &LcovOptions::default(),
        packs,
    )
}

#[derive(Debug, Default)]
pub struct LcovOptions {
    /// Explicit identity of the single test represented by one report.
    pub test_id: Option<String>,
    /// Explicit Bazel workspace path prefix; never guessed from a basename.
    pub workspace_prefix: Option<String>,
}

impl LcovOptions {
    pub fn validate(&self) -> Result<()> {
        if self.test_id.as_ref().is_some_and(|id| id.trim().is_empty()) {
            bail!("--test-id must not be empty");
        }
        if let Some(prefix) = &self.workspace_prefix
            && (prefix.is_empty()
                || Path::new(prefix).is_absolute()
                || prefix
                    .split('/')
                    .any(|p| p.is_empty() || p == "." || p == "..")
                || prefix.contains('\\'))
        {
            bail!("--workspace-prefix must be a normal relative path without dot components");
        }
        Ok(())
    }
    pub fn relativize(&self, root: &Path, sf: &str) -> Relativized {
        let stripped = self
            .workspace_prefix
            .as_ref()
            .and_then(|prefix| sf.strip_prefix(&format!("{prefix}/")))
            .unwrap_or(sf);
        relativize(root, stripped)
    }
}

/// Enumerate the same ordinary report files for parsing and manifest validation.
pub fn report_paths(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("lcov" | "info")
        ) || path.file_name().and_then(|n| n.to_str()) == Some("coverage.dat")
        {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

pub fn records_from_lcov_dir_with_options(
    root: &Path,
    dir: &Path,
    tool: &str,
    revision: &str,
    options: &LcovOptions,
) -> Result<(Vec<HitRecord>, LcovDirSummary)> {
    records_from_lcov_dir_with_options_and_provider(
        root,
        dir,
        tool,
        revision,
        options,
        &NoopPackSelectionProvider,
    )
}

/// [`records_from_lcov_dir_with_options`] with the host's language packs.
pub fn records_from_lcov_dir_with_options_and_provider(
    root: &Path,
    dir: &Path,
    tool: &str,
    revision: &str,
    options: &LcovOptions,
    packs: &dyn PackSelectionProvider,
) -> Result<(Vec<HitRecord>, LcovDirSummary)> {
    options.validate()?;
    let paths = report_paths(dir)?;
    if options.test_id.is_some() && paths.len() != 1 {
        bail!("--test-id requires exactly one per-test LCOV report");
    }
    let mut summary = LcovDirSummary {
        files: paths.len(),
        ..Default::default()
    };
    let mut tests = BTreeSet::new();
    let mut cache: BTreeMap<String, Vec<FunctionSite>> = BTreeMap::new();
    let mut records = Vec::new();
    for path in paths {
        let l = parse_lcov(&std::fs::read_to_string(&path)?)
            .with_context(|| format!("parsing {}", path.display()))?;
        if let (Some(tn), Some(explicit)) = (&l.test_name, &options.test_id)
            && tn != explicit
        {
            bail!("LCOV TN conflicts with --test-id");
        }
        let test = l
            .test_name
            .or_else(|| options.test_id.clone())
            .with_context(|| {
                format!(
                    "{}: missing TN; use --test-id only for a report from one isolated test",
                    path.display()
                )
            })?;
        tests.insert(test.clone());
        for src in l.files {
            let rel = match options.relativize(root, &src.path) {
                Relativized::Path(p) => p,
                Relativized::Missing => {
                    summary.unresolved_sf.push(src.path);
                    continue;
                }
                Relativized::Ambiguous(c) => {
                    summary
                        .ambiguous_sf
                        .push(format!("{} -> {}", src.path, c.join(" | ")));
                    continue;
                }
            };
            if !is_wanted_source(&rel) {
                summary.filtered_sf.push(rel);
                continue;
            }
            if !cache.contains_key(&rel) {
                let text = std::fs::read_to_string(root.join(&rel))?;
                cache.insert(
                    rel.clone(),
                    crate::region_map::extract_function_sites_in_with_provider(
                        root, &rel, &text, packs,
                    )?,
                );
            }
            let sites = &cache[&rel];
            if sites.is_empty() {
                summary.no_regions.push(rel);
                continue;
            }
            let Some(lang) = crate::language::language_for_path(&rel) else {
                summary.no_regions.push(rel);
                continue;
            };
            let (hit, unattr) = hit_sites(sites, &src, lang);
            summary.unattributable.extend(unattr.iter().map(|s| {
                format!(
                    "{}::{}: one-line function, no FNDA ({})",
                    rel, s.item_path, lang.id
                )
            }));
            for s in hit {
                records.push(HitRecord {
                    v: COVERAGE_FORMAT,
                    kind: "hit".into(),
                    test: test.clone(),
                    region: s.region_id(&rel),
                    file: rel.clone(),
                    start_line: s.start_line,
                    end_line: s.end_line,
                    hit_kind: "region".into(),
                    revision: revision.into(),
                    tool: tool.into(),
                });
            }
        }
    }
    summary.tests = tests.len();
    summary.records = records.len();
    for values in [
        &mut summary.unresolved_sf,
        &mut summary.ambiguous_sf,
        &mut summary.filtered_sf,
        &mut summary.no_regions,
        &mut summary.unattributable,
    ] {
        values.sort();
        values.dedup();
    }
    if records.is_empty() {
        bail!(
            "no coverage records: {} files, {} tests, {} unresolved, {} ambiguous, {} filtered, {} without regions",
            summary.files,
            summary.tests,
            summary.unresolved_sf.len(),
            summary.ambiguous_sf.len(),
            summary.filtered_sf.len(),
            summary.no_regions.len()
        );
    }
    Ok((records, summary))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parser_reads_test_source_function_and_line_data() {
        let f=parse_lcov("TN:python:pkg::tests::test_store::test_load\nSF:/w/pkg/store.py\nFNDA:1,load\nDA:1,1\nDA:2,0\nend_of_record\n").expect("parse");
        assert_eq!(
            f.test_name.as_deref(),
            Some("python:pkg::tests::test_store::test_load")
        );
        assert_eq!(f.files[0].function_hits, vec![("load".into(), 1)]);
        assert_eq!(f.files[0].line_hits, vec![(1, 1), (2, 0)]);
    }
    #[test]
    fn repeated_same_test_sections_remain_valid_but_distinct_tests_fail() {
        let same = parse_lcov("TN:test-one\nSF:one.py\nDA:2,1\nend_of_record\nTN:test-one\nSF:two.py\nDA:3,1\nend_of_record\n").expect("same test");
        assert_eq!(same.test_name.as_deref(), Some("test-one"));
        assert_eq!(same.files.len(), 2);
        let error = parse_lcov("TN:test-one\nSF:one.py\nDA:2,1\nend_of_record\nTN:test-two\nSF:two.py\nDA:3,1\nend_of_record\n").expect_err("different tests");
        let message = error.to_string();
        assert!(
            message.contains("distinct TN")
                && message.contains("test-one")
                && message.contains("test-two"),
            "{message}"
        );
    }

    #[test]
    fn body_hits_ignore_imported_def_and_require_fnda_for_one_liners() {
        let sites = vec![
            FunctionSite {
                item_path: "load".into(),
                start_line: 1,
                body_start_line: 2,
                end_line: 2,
            },
            FunctionSite {
                item_path: "one".into(),
                start_line: 4,
                body_start_line: 4,
                end_line: 4,
            },
            FunctionSite {
                item_path: "two".into(),
                start_line: 5,
                body_start_line: 5,
                end_line: 5,
            },
        ];
        let src = LcovSource {
            path: "pkg/store.py".into(),
            function_hits: vec![("one".into(), 1)],
            line_hits: vec![(1, 1), (2, 1), (4, 1), (5, 1)],
        };
        let (hit, unattr) = hit_sites(
            &sites,
            &src,
            crate::language::language_for_path("pkg/store.py").expect("python row"),
        );
        assert_eq!(
            hit.iter().map(|s| s.item_path.as_str()).collect::<Vec<_>>(),
            vec!["load", "one"]
        );
        assert_eq!(
            unattr
                .iter()
                .map(|s| s.item_path.as_str())
                .collect::<Vec<_>>(),
            vec!["two"]
        );
    }
    #[test]
    fn one_liner_rule_follows_the_language_row() {
        use crate::language::{CoverageLanguage, language_for_path};
        // Rows under test: the Python registry row via language_for_path, plus a
        // hand-built brace row (G2 lands before H1 adds a real one) with the
        // brace-rule is_one_liner (end==start) and needs_fnda=true, and one with
        // needs_fnda=false.
        let py = language_for_path("a/x.py").expect("python row");
        let brace = CoverageLanguage {
            is_one_liner: |s: &FunctionSite| s.end_line == s.start_line,
            ..*py
        };
        let brace_no_fnda = CoverageLanguage {
            one_liner_needs_fnda: false,
            ..brace
        };
        let one_liner = [FunctionSite {
            item_path: "f".into(),
            start_line: 1,
            body_start_line: 1,
            end_line: 1,
        }];
        let multi_line_brace = [FunctionSite {
            item_path: "g".into(),
            start_line: 1,
            body_start_line: 1,
            end_line: 3,
        }];
        let split_py_one_liner = [FunctionSite {
            item_path: "h".into(),
            start_line: 4,
            body_start_line: 4,
            end_line: 5,
        }];
        let with_fnda = LcovSource {
            path: "a/x.ts".into(),
            function_hits: vec![("f".into(), 2), ("g".into(), 2), ("h".into(), 2)],
            line_hits: vec![(1, 1), (2, 1), (4, 1)],
        };
        let without_fnda = LcovSource {
            path: "a/x.ts".into(),
            function_hits: vec![],
            line_hits: vec![(1, 1), (2, 1)],
        };
        assert_eq!(
            hit_sites(&one_liner, &with_fnda, &brace).0.len(),
            1,
            "FNDA attributes a brace-row one-liner"
        );
        let (hit, unattr) = hit_sites(&one_liner, &without_fnda, &brace);
        assert!(
            hit.is_empty() && unattr.len() == 1,
            "no FNDA, flag on: unattributable, never from DA"
        );
        let (hit, unattr) = hit_sites(&one_liner, &with_fnda, &brace_no_fnda);
        assert!(
            hit.is_empty() && unattr.len() == 1,
            "flag off (mangled FN names): FNDA is ignored, one-liner unattributable"
        );
        // Revision 2 pin: a multi-line brace function is NOT a one-liner (end 3 != start 1);
        // it is attributed by the DA body rule (line 2 ran) and FNDA plays no part.
        let (hit, unattr) = hit_sites(&multi_line_brace, &with_fnda, &brace);
        assert_eq!(hit.len(), 1, "multi-line brace site hits from DA on line 2");
        assert!(unattr.is_empty());
        // Ambiguous FNDA names never attribute: two entries share the bare
        // name "h" (overloads — e.g. JaCoCo `load()` vs `load(int)`), so a
        // first-match could credit an unexecuted site with another's count.
        let ambiguous = LcovSource {
            path: "a/x.ts".into(),
            function_hits: vec![("h".into(), 2), ("h".into(), 0)],
            line_hits: vec![],
        };
        let (hit, unattr) = hit_sites(&one_liner, &ambiguous, &brace);
        assert!(
            hit.is_empty() && unattr.len() == 1,
            "duplicate FNDA names: unattributable, never first-match"
        );
        // Revision 2 pin: Python keeps body_start==start — a split one-liner is
        // never attributed from its own import-marked DA line.
        let py_only_da = LcovSource {
            path: "a/x.py".into(),
            function_hits: vec![],
            line_hits: vec![(4, 1)],
        };
        let (hit, unattr) = hit_sites(&split_py_one_liner, &py_only_da, py);
        assert!(
            hit.is_empty() && unattr.len() == 1,
            "Python one-liner never hits from its own DA"
        );
    }

    #[test]
    fn bare_fnda_cannot_credit_an_uncalled_qualified_assignment_with_the_same_leaf() {
        let source = "exports.f = () => 3;\nfunction f() { return 2; }\nf();\nfunction unique() { return 4; }\nunique();\n";
        let sites = extract_function_sites_for("src/store.js", source).expect("JS sites");
        let coverage = parse_lcov("SF:src/store.js\nFNDA:0,exports.f\nFNDA:1,f\nFNDA:1,unique\nDA:1,1\nDA:2,1\nDA:3,1\nDA:4,1\nend_of_record\n").expect("lcov");
        let language = crate::language::language_for_path("src/store.js").expect("JS language");
        let (hit, unattr) = hit_sites(&sites, &coverage.files[0], language);
        assert_eq!(
            hit.iter()
                .map(|site| site.item_path.as_str())
                .collect::<Vec<_>>(),
            vec!["unique"]
        );
        assert_eq!(
            unattr
                .iter()
                .map(|site| site.item_path.as_str())
                .collect::<Vec<_>>(),
            vec!["exports::f", "f"]
        );
    }

    #[test]
    fn ambiguous_bare_zero_cannot_suppress_a_qualified_functions_body_hits() {
        let source =
            "exports.f = () => {\n  return 3;\n};\nfunction f() { return 2; }\nexports.f();\n";
        let sites = extract_function_sites_for("src/store.js", source).expect("JS sites");
        let coverage = parse_lcov("SF:src/store.js\nFNDA:1,exports.f\nFNDA:0,f\nDA:1,1\nDA:2,1\nDA:3,1\nDA:4,1\nend_of_record\n").expect("lcov");
        let language = crate::language::language_for_path("src/store.js").expect("JS language");
        let (hit, unattr) = hit_sites(&sites, &coverage.files[0], language);
        assert_eq!(
            hit.iter()
                .map(|site| site.item_path.as_str())
                .collect::<Vec<_>>(),
            vec!["exports::f"]
        );
        assert_eq!(
            unattr
                .iter()
                .map(|site| site.item_path.as_str())
                .collect::<Vec<_>>(),
            vec!["f"]
        );
    }

    #[test]
    fn suffix_mapping_uses_longest_match_and_reports_collisions() {
        let d = tempfile::tempdir().expect("tempdir");
        let r = d.path();
        std::fs::create_dir_all(r.join("app/pkg")).expect("mkdir");
        std::fs::create_dir_all(r.join("pkg")).expect("mkdir");
        std::fs::write(r.join("app/pkg/x.py"), "").expect("file");
        std::fs::write(r.join("pkg/x.py"), "").expect("file");
        assert_eq!(
            relativize(r, "/work/app/pkg/x.py"),
            Relativized::Path("app/pkg/x.py".into())
        );
        assert!(matches!(
            relativize(r, "/else/foo/x.py"),
            Relativized::Ambiguous(_)
        ));
        assert_eq!(relativize(r, "../pkg/x.py"), Relativized::Missing);
    }
}
