//! The staleness index: its on-disk format, the walk that decides which
//! files it covers, and the freshness comparison.

use super::{FORMAT_KEY, Freshness, GENERATION_KEY, GRAPH_FORMAT, Index, hash_bytes};
use crate::store;
use crate::{NoopPackGraphProvider, PackGraphProvider, PackGraphSnapshot};
use std::collections::BTreeMap;
use std::path::Path;

/// A missing or unreadable index means "nothing known yet", which callers
/// treat as stale. Failing closed here would take enforcement offline for a
/// recoverable, self-healing condition.
pub fn load_index(path: &Path) -> std::io::Result<Index> {
    let body = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Index::default()),
        result => result?,
    };
    let (format, generation, entries) = {
        let mut entries = BTreeMap::new();
        let mut format = 0;
        let mut generation = 0;
        for line in body.lines() {
            if let Some(rest) = line.strip_prefix(FORMAT_KEY) {
                format = rest.trim().parse::<u32>().unwrap_or(0);
                continue;
            }
            if let Some(rest) = line.strip_prefix(GENERATION_KEY) {
                generation = rest.trim().parse::<u64>().unwrap_or(0);
                continue;
            }
            if let Some((hash, rel)) = line.split_once(' ')
                && let Ok(h) = hash.parse::<u64>()
            {
                entries.insert(rel.to_string(), h);
            }
        }
        (format, generation, entries)
    };
    Ok(Index {
        format,
        generation,
        entries,
    })
}

pub fn save_index(path: &Path, index: &Index) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut body = format!(
        "{FORMAT_KEY} {GRAPH_FORMAT}\n{GENERATION_KEY} {}\n",
        index.generation
    );
    for (rel, hash) in &index.entries {
        body.push_str(&format!("{hash} {rel}\n"));
    }
    let tmp = path.with_extension("index.tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)
}

/// Every file under `root`, in a tracked language (Rust, Python,
/// TypeScript, Swift, Lua, CUE, JSON, YAML, Helm), that the graph should track, as
/// paths relative to `root`.  Honours `.gitignore` so build output and
/// vendored trees never enter the graph, and prunes `node_modules`
/// unconditionally — `.gitignore` alone cannot be relied on to exclude it,
/// and `is_tracked` must agree with this walk or a sensor-recorded file
/// becomes permanent drift.
pub(super) fn tracked_files(root: &Path, provider: &dyn PackGraphProvider) -> Vec<String> {
    walk_with(root, provider.load(root).ok().as_deref()).0
}

/// Insert a first-save buffer in the sorted input set only if it could be
/// discovered by the native walk. For existing entries the walk is final.
pub(super) fn admit_rust_buffer(root: &Path, file: &str, files: &mut Vec<String>) -> bool {
    let Err(position) = files.binary_search_by(|f| f.as_str().cmp(file)) else {
        return true;
    };
    if !is_tracked(file)
        || !matches!(std::fs::symlink_metadata(root.join(file)), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        || !visible_before_write(root, file)
    {
        return false;
    }
    files.insert(position, file.to_string());
    true
}

/// WalkBuilder cannot visit an unwritten file. Use its pattern parser on the
/// ancestor chain, checking each component before descending. The real walk
/// remains the authority for freshness, including repository-specific excludes
/// that may differ once the file exists.
fn visible_before_write(root: &Path, file: &str) -> bool {
    use ignore::gitignore::{Gitignore, GitignoreBuilder};

    let Ok(root) = root.canonicalize() else {
        return false;
    };
    let path = root.join(file);
    let ancestors = path.ancestors().collect::<Vec<_>>();
    let mut ignores = Vec::new();
    let mut gitignores = Vec::new();
    for pair in ancestors.windows(2).rev() {
        let (child, dir) = (pair[0], pair[1]);
        if dir.join(".git").exists() || dir.join(".jj").exists() {
            // Git patterns apply only inside a repository. Stack them in
            // increasing priority, restarting at a nested repository.
            gitignores.clear();
            gitignores.push(Gitignore::global().0);
            // Leave linked-worktree metadata to the authoritative walk.
            let mut builder = GitignoreBuilder::new(dir);
            builder.add(dir.join(".git/info/exclude"));
            if let Ok(exclude) = builder.build() {
                gitignores.push(exclude);
            }
        }
        if !gitignores.is_empty() {
            gitignores.push(Gitignore::new(dir.join(".gitignore")).0);
        }
        ignores.push(Gitignore::new(dir.join(".ignore")).0);
        if !dir.starts_with(&root) {
            continue;
        }
        // .ignore wins even over a closer .gitignore. A negation can admit
        // a hidden entry but cannot resurrect an already pruned directory.
        let matched = ignores
            .iter()
            .rev()
            .chain(gitignores.iter().rev())
            .map(|rules| rules.matched(child, child != path))
            .find(|m| !m.is_none());
        let hidden = child
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."));
        if matched.map_or(hidden, |m| m.is_ignore()) {
            return false;
        }
    }
    true
}

/// One walk yielding both the tracked-language files and the build
/// manifests (Java's, and every `Cargo.toml`). `check_freshness` needs both
/// sets; collecting them in separate
/// traversals charged every repository — including those containing no Java
/// at all — for a second full `ignore` walk of the tree.
///
/// The manifest policy here must stay identical to
/// `java::project::input_files`, which shares this hidden-directory and
/// `node_modules` handling.
fn walk_with(root: &Path, registry: Option<&dyn PackGraphSnapshot>) -> (Vec<String>, Vec<String>) {
    let mut tracked = Vec::new();
    let mut manifests = Vec::new();
    let pack_extensions = registry.map(|r| r.graph_extensions()).unwrap_or_default();
    for entry in ignore::WalkBuilder::new(root)
        .hidden(true)
        .filter_entry(|e| e.file_name() != "node_modules")
        .build()
        .flatten()
    {
        if !entry
            .file_type()
            .is_some_and(|t| t.is_file() || t.is_symlink())
        {
            continue;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let Some(rel) = rel.to_str() else {
            continue;
        };
        let rel = rel.replace('\\', "/");
        // Native discovery has always ignored symlinks. Pack-owned source
        // links must reach the bounded reader so it can report them unsafe.
        if entry.file_type().is_some_and(|t| t.is_symlink())
            && !pack_extensions.contains(rel.rsplit('.').next().unwrap_or(""))
        {
            continue;
        }
        // No manifest name carries a tracked extension, so the two sets stay
        // disjoint and a manifest never enters the tracked list.
        if crate::java::project::is_manifest(&rel) || is_cargo_manifest(&rel) {
            manifests.push(rel);
            continue;
        }
        if !is_tracked(&rel) && !pack_extensions.contains(rel.rsplit('.').next().unwrap_or("")) {
            continue;
        }
        tracked.push(rel);
    }
    tracked.sort();
    manifests.sort();
    (tracked, manifests)
}

/// A `Cargo.toml`: build metadata whose package names and bin targets the
/// graph's identities and binary-reach edges are resolved against.
fn is_cargo_manifest(rel: &str) -> bool {
    rel == "Cargo.toml" || rel.ends_with("/Cargo.toml")
}

pub(super) fn decision_input_files(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if root.join(".phronesis/rules.json").is_file() {
        out.push(".phronesis/rules.json".to_string());
    }
    // Both locations feed freshness: canonical docs/decisions/ and the
    // legacy .phronesis/wiki/decisions/ tree still present on upgraded
    // projects. Any edit in either flips staleness so the rebuild
    // re-resolves precedence and re-emits conflict diagnostics.
    for dir in [
        phronesis_drift::wiki::canonical_decisions_dir(root),
        phronesis_drift::wiki::legacy_decisions_dir(root),
    ] {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("md")
                    || path.file_name().and_then(|name| name.to_str()) == Some("README.md")
                {
                    continue;
                }
                if let Ok(rel) = path.strip_prefix(root)
                    && let Some(rel) = rel.to_str()
                {
                    out.push(rel.replace('\\', "/"));
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// [`check_freshness_with_provider`] for a host without language packs.
pub fn check_freshness(root: &Path, index: &Index) -> Freshness {
    check_freshness_with_provider(root, index, &NoopPackGraphProvider)
}

/// Compare the index against what is on disk under `root`, including the
/// graph file (`store::GRAPH_REL_PATH`), whose hash the writer records last.
pub fn check_freshness_with_provider(
    root: &Path,
    index: &Index,
    provider: &dyn PackGraphProvider,
) -> Freshness {
    // An empty index is "nothing built yet", which the per-file loop below
    // already reports as wholly stale. Only an index that actually describes
    // a graph can be outdated.
    if !index.entries.is_empty() && index.format != GRAPH_FORMAT {
        return Freshness::Outdated {
            found: index.format,
            expected: GRAPH_FORMAT,
        };
    }
    if !index.entries.is_empty()
        && index.format == GRAPH_FORMAT
        && !index
            .entries
            .contains_key(super::RUST_MODULE_CONTEXT_INDEX_KEY)
    {
        return Freshness::Stale(vec![super::RUST_MODULE_CONTEXT_INDEX_KEY.to_string()]);
    }
    // One registry load and one tree walk serve every input below; this
    // runs on the hook path whenever a rule names a graph relation.
    let (registry, mut drifted) = match provider.load(root) {
        Ok(registry) => (Some(registry), Vec::new()),
        Err(error) => (None, vec![error.drift_path]),
    };
    // A local pack failure must not hide independent native drift. It leaves
    // pack-dependent evidence untrusted without rewriting graph/index state.
    let (mut on_disk, manifests) = walk_with(root, registry.as_deref());
    let context_inputs = registry
        .as_deref()
        .map(|registry| context_inputs_for(root, registry, &on_disk))
        .unwrap_or_default();
    on_disk.extend(manifests);
    if root.join(".phronesis/graph.toml").is_file() {
        on_disk.push(".phronesis/graph.toml".to_string());
    }
    on_disk.extend(decision_input_files(root));
    let guarded_inputs = pack_input_files(root, provider)
        .into_iter()
        .chain(context_inputs)
        .collect::<std::collections::BTreeSet<_>>();
    on_disk.extend(guarded_inputs.iter().cloned());
    let builtin_hashes = builtin_pack_hashes(provider);
    on_disk.extend(builtin_hashes.keys().cloned());
    // The graph file itself. Source hashes only prove the graph *should*
    // match the tree; this hash proves the graph on disk is the one the last
    // rebuild or save wrote. A truncated, garbled, emptied, or deleted graph —
    // and an index written before this entry existed — therefore reads as
    // drift instead of vouching for facts no rule will ever see.
    on_disk.push(store::GRAPH_REL_PATH.to_string());

    for rel in &on_disk {
        let current = if let Some(hash) = builtin_hashes.get(rel) {
            Some(*hash)
        } else if guarded_inputs.contains(rel) {
            provider.read_input(root, rel).map(|c| hash_bytes(&c))
        } else if std::fs::symlink_metadata(root.join(rel))
            .ok()
            .is_some_and(|m| m.file_type().is_symlink())
        {
            None
        } else {
            std::fs::read(root.join(rel)).ok().map(|c| hash_bytes(&c))
        };
        match (current, index.entries.get(rel)) {
            (Some(now), Some(&then)) if now == then => {}
            _ => drifted.push(rel.clone()),
        }
    }
    // Indexed files that have vanished are drift too — their edges are still
    // in the graph and would keep matching rules.
    for rel in index.entries.keys() {
        if rel == super::RUST_MODULE_CONTEXT_INDEX_KEY {
            continue;
        }
        if !on_disk.contains(rel) {
            // Without validated ownership/context metadata, a pack source or
            // context missing from the native walk is unverified, not proven
            // deleted. The failed pack directory already names that scope.
            if registry.is_none() && !is_native_input(rel) {
                continue;
            }
            drifted.push(rel.clone());
        }
    }

    if drifted.is_empty() {
        Freshness::Fresh
    } else {
        drifted.sort();
        drifted.dedup();
        Freshness::Stale(drifted)
    }
}

/// Inputs whose discovery does not depend on an installed pack manifest.
fn is_native_input(rel: &str) -> bool {
    let canonical_decisions = phronesis_drift::wiki::CANONICAL_DECISIONS_REL;
    is_tracked(rel)
        || is_cargo_manifest(rel)
        || crate::java::project::is_manifest(rel)
        || (rel.starts_with(canonical_decisions) && rel.len() > canonical_decisions.len())
        || rel.starts_with(".phronesis/wiki/decisions/")
}

/// Every file extension the graph has an extractor for. A file outside this
/// set is not tracked, not indexed, and not counted as drift.
///
/// Covers Rust, Python, TypeScript (and siblings), Swift, Lua, CUE, JSON, YAML,
/// and Helm3 template files.
pub const TRACKED_EXTENSIONS: &[&str] = &[
    ".rs", ".py", ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".swift", ".lua",
    ".rhai", ".cue", ".json", ".yaml", ".yml", ".tpl", ".java",
];

/// Whether `on_save`/`record_from_disk` should index this file.
///
/// Must agree with `tracked_files`'s walk, which prunes `node_modules`.
/// Without the same exclusion here, the sensor can record an index entry for
/// a path `tracked_files` will never enumerate — a hash `check_freshness`
/// can then never match, so the file reports as permanent drift until a
/// manual `rebuild`. Matched by path *component*, not substring, so a
/// legitimate directory like `my_node_modules_helper` is not excluded.
pub(super) fn is_tracked(file_path: &str) -> bool {
    if Path::new(file_path)
        .components()
        .any(|c| c.as_os_str() == "node_modules")
    {
        return false;
    }
    TRACKED_EXTENSIONS.iter().any(|e| file_path.ends_with(e))
}

/// Every on-disk installed-pack byte is a freshness input, including locks and
/// undeclared files. New and removed entries therefore invalidate the index.
pub(super) fn pack_input_files(root: &Path, provider: &dyn PackGraphProvider) -> Vec<String> {
    fn visit(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && !path.is_symlink() {
                visit(root, &path, out);
            } else if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    if let Some(store_dir) = provider.store_dir() {
        visit(root, &root.join(store_dir), &mut out);
    }
    out.sort();
    out
}

/// Index-key prefix for an embedded pack's freshness input. The key names no
/// file under the project root, so file counts must skip it.
pub(crate) const BUILTIN_PACK_KEY_PREFIX: &str = "@pack-builtin/";

/// Virtual freshness inputs for embedded packs, whose bytes are in the binary
/// rather than under the project root.
pub(crate) fn builtin_pack_hashes(provider: &dyn PackGraphProvider) -> BTreeMap<String, u64> {
    provider
        .builtin_digests()
        .into_iter()
        .map(|(id, digest)| {
            let key = format!("{BUILTIN_PACK_KEY_PREFIX}{id}");
            (key, hash_bytes(digest.as_bytes()))
        })
        .collect()
}

/// Actual nearest context inputs for each tracked pack source. Re-discovery
/// catches a new file closer to a source, even when `.gitignore` excludes it.
pub(super) fn context_input_files(root: &Path, provider: &dyn PackGraphProvider) -> Vec<String> {
    let Ok(registry) = provider.load(root) else {
        return Vec::new();
    };
    let tracked = walk_with(root, Some(&*registry)).0;
    context_inputs_for(root, &*registry, &tracked)
}

/// [`context_input_files`] over an already-loaded registry and tracked list.
fn context_inputs_for(
    root: &Path,
    registry: &dyn PackGraphSnapshot,
    tracked: &[String],
) -> Vec<String> {
    let mut out = std::collections::BTreeSet::new();
    for source in tracked {
        let Ok(Some(context_files)) = registry.context_files_for(source) else {
            continue;
        };
        let parent = Path::new(&source).parent().unwrap_or_else(|| Path::new(""));
        for name in &context_files {
            for dir in parent.ancestors() {
                let rel = dir.join(name);
                if std::fs::symlink_metadata(root.join(&rel)).is_ok() {
                    out.insert(rel.to_string_lossy().replace('\\', "/"));
                    break;
                }
            }
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_input_files_cover_both_locations() {
        let dir = tempfile::TempDir::new().unwrap();
        let canonical = phronesis_drift::wiki::canonical_decisions_dir(dir.path());
        let legacy = phronesis_drift::wiki::legacy_decisions_dir(dir.path());
        std::fs::create_dir_all(&canonical).unwrap();
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(canonical.join("2026-01-01-canonical.md"), "x").unwrap();
        std::fs::write(canonical.join("README.md"), "index").unwrap();
        std::fs::write(legacy.join("2026-02-02-legacy.md"), "y").unwrap();

        let mut files = decision_input_files(dir.path());
        assert!(files.contains(&"docs/decisions/2026-01-01-canonical.md".to_string()));
        assert!(files.contains(&".phronesis/wiki/decisions/2026-02-02-legacy.md".to_string()));
        assert!(
            !files.contains(&"docs/decisions/README.md".to_string()),
            "README is the index, not a decision page"
        );
        // Sorted, stable output.
        let mut expected = files.clone();
        expected.sort();
        files.sort();
        assert_eq!(files, expected);
    }

    #[test]
    fn canonical_decision_files_are_native_inputs() {
        assert!(is_native_input("docs/decisions/2026-01-01-choice.md"));
        assert!(is_native_input(
            ".phronesis/wiki/decisions/2026-01-01-choice.md"
        ));
        // The directory itself is not a file input.
        assert!(!is_native_input("docs/decisions"));
    }
}
