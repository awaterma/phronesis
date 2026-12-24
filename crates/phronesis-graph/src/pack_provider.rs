//! The seam between the graph and a host's language packs.

use std::collections::BTreeSet;
use std::path::Path;

use crate::model::Edge;

/// Language-pack support as the sync pipeline sees it. The graph owns no pack
/// format: a host implements this to make pack-owned files graph inputs.
pub trait PackGraphProvider {
    /// Load the packs installed for `root`.
    fn load<'a>(&'a self, root: &Path) -> Result<Box<dyn PackGraphSnapshot + 'a>, PackLoadError>;

    /// Root-relative directory holding installed packs. Every file under it
    /// is a freshness input, and saving one forces a rebuild.
    fn store_dir(&self) -> Option<&str>;

    /// `(pack id, content digest)` of every pack built into the host, whose
    /// bytes are not under the project root.
    fn builtin_digests(&self) -> Vec<(String, String)>;

    /// Bounded, symlink-refusing read of a pack or context input; `None`
    /// when it cannot be read safely.
    fn read_input(&self, root: &Path, rel: &str) -> Option<Vec<u8>>;

    /// Edges derived from resolving pack references over the whole base set.
    fn resolve_references(&self, base: &[Edge]) -> Vec<Edge>;
}

/// The packs as loaded for one walk or rebuild.
pub trait PackGraphSnapshot {
    /// Extensions (without the dot) owned by graph-capable packs.
    fn graph_extensions(&self) -> BTreeSet<String>;

    /// Context file names declared by any graph-capable pack.
    fn context_file_names(&self) -> BTreeSet<String>;

    /// Context file names of the graph-capable pack that owns `rel`, or
    /// `None` when no pack does.
    fn context_files_for(&self, rel: &str) -> Result<Option<Vec<String>>, String>;

    /// Extract `rel` if a graph-capable pack owns it. An error means its
    /// evidence is incomplete and must not be recorded.
    fn extract_source(&self, root: &Path, rel: &str) -> Result<Option<PackSource>, String>;
}

/// One pack-owned source file and the edges extracted from it.
#[derive(Debug, Clone)]
pub struct PackSource {
    /// The exact text the edges were extracted from, for hashing.
    pub content: String,
    /// Source-attributed edges.
    pub edges: Vec<Edge>,
}

/// Why the installed packs could not be loaded.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct PackLoadError {
    /// Root-relative path reported as drift while the failure lasts.
    pub drift_path: String,
    /// Human-readable cause.
    pub message: String,
}

/// A host with no language packs.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopPackGraphProvider;

impl PackGraphProvider for NoopPackGraphProvider {
    fn load<'a>(&'a self, _root: &Path) -> Result<Box<dyn PackGraphSnapshot + 'a>, PackLoadError> {
        Ok(Box::new(NoopPackGraphProvider))
    }

    fn store_dir(&self) -> Option<&str> {
        None
    }

    fn builtin_digests(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    fn read_input(&self, _root: &Path, _rel: &str) -> Option<Vec<u8>> {
        None
    }

    fn resolve_references(&self, _base: &[Edge]) -> Vec<Edge> {
        Vec::new()
    }
}

impl PackGraphSnapshot for NoopPackGraphProvider {
    fn graph_extensions(&self) -> BTreeSet<String> {
        BTreeSet::new()
    }

    fn context_file_names(&self) -> BTreeSet<String> {
        BTreeSet::new()
    }

    fn context_files_for(&self, _rel: &str) -> Result<Option<Vec<String>>, String> {
        Ok(None)
    }

    fn extract_source(&self, _root: &Path, _rel: &str) -> Result<Option<PackSource>, String> {
        Ok(None)
    }
}
