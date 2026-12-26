//! Supplies installed and built-in language packs to the code graph.

use std::collections::BTreeSet;
use std::path::Path;

use phronesis_graph::model::Edge;
use phronesis_graph::{PackGraphProvider, PackGraphSnapshot, PackLoadError, PackSource};

use super::{Capability, PackError, PackRegistry, ValidatedPack};

/// The graph's view of this binary's and this project's language packs.
pub(crate) struct LanguagePackGraphProvider;

impl PackGraphProvider for LanguagePackGraphProvider {
    fn load<'a>(&'a self, root: &Path) -> Result<Box<dyn PackGraphSnapshot + 'a>, PackLoadError> {
        match super::load(root) {
            Ok(registry) => Ok(Box::new(Snapshot(registry))),
            Err(error) => Err(PackLoadError {
                drift_path: super::repair::load_failure_path(root, &error),
                message: error.to_string(),
            }),
        }
    }

    fn store_dir(&self) -> Option<&str> {
        Some(super::registry::PACKS_DIR)
    }

    fn builtin_digests(&self) -> Vec<(String, String)> {
        super::registry::builtin_pack_sources()
            .into_iter()
            .map(|assets| {
                let digest = super::digest_assets(&assets);
                (assets.manifest.id, digest)
            })
            .collect()
    }

    fn read_input(&self, root: &Path, rel: &str) -> Option<Vec<u8>> {
        super::assets::read_bounded(root, None, rel, super::limits::MAX_TOTAL_ASSET_BYTES).ok()
    }

    fn resolve_references(&self, base: &[Edge]) -> Vec<Edge> {
        super::resolve_pack_references(base)
    }
}

struct Snapshot(PackRegistry);

impl Snapshot {
    fn graph_manifests(&self) -> impl Iterator<Item = &super::PackManifest> {
        self.0
            .manifests()
            .filter(|manifest| manifest.has(Capability::Graph))
    }
}

impl PackGraphSnapshot for Snapshot {
    fn graph_extensions(&self) -> BTreeSet<String> {
        self.graph_manifests()
            .flat_map(|manifest| manifest.extensions.iter().cloned())
            .collect()
    }

    fn context_file_names(&self) -> BTreeSet<String> {
        self.graph_manifests()
            .flat_map(|manifest| manifest.context_files.iter().cloned())
            .collect()
    }

    fn context_files_for(&self, rel: &str) -> Result<Option<Vec<String>>, String> {
        self.0
            .for_path_with(rel, Capability::Graph)
            .map(|pack| pack.map(|pack| pack.assets.manifest.context_files.clone()))
            .map_err(|error| error.to_string())
    }

    fn extract_source(&self, root: &Path, rel: &str) -> Result<Option<PackSource>, String> {
        self.0
            .for_path_with(rel, Capability::Graph)
            .and_then(|pack| pack.map(|pack| extract_with(pack, root, rel)).transpose())
            .map_err(|error| error.to_string())
    }
}

/// Bounded read, then extraction; any diagnostic means the evidence is
/// incomplete and nothing is returned.
fn extract_with(pack: &ValidatedPack, root: &Path, rel: &str) -> Result<PackSource, PackError> {
    let id = &pack.assets.manifest.id;
    let record_error = |message: String| PackError::Record {
        pack: Some(id.clone()),
        path: Some(rel.to_string()),
        message,
    };
    let bytes = super::assets::read_bounded(root, Some(id), rel, super::limits::MAX_FILE_BYTES)?;
    let content =
        String::from_utf8(bytes).map_err(|e| record_error(format!("source is not UTF-8: {e}")))?;
    let context = super::file_context(root, rel, pack)?;
    let records = super::extract(pack, &context, &content)?;
    if !records.diagnostics.is_empty() {
        return Err(record_error(format!(
            "{} extraction diagnostics; graph evidence incomplete",
            records.diagnostics.len()
        )));
    }
    let edges = super::graph_records(pack, &context, &records)?;
    Ok(PackSource { content, edges })
}
