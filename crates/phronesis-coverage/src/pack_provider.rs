//! The seam between coverage and a host's language packs.

use std::path::Path;

use anyhow::Result;
use phronesis_graph::model::Edge;
use phronesis_graph::{NoopPackGraphProvider, PackGraphProvider};

/// A file diff entry: repo-relative path, old content, new content.
#[derive(Debug, Clone)]
pub struct FileDiff {
    pub path: String,
    pub old: Option<String>,
    pub new: String,
}

/// A pack declaration whose text differs between the two sides of a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackChangedSymbol {
    /// Repo-relative file declaring the symbol.
    pub file: String,
    /// Scope-qualified symbol, as the pack names it.
    pub symbol: String,
    /// Coverage region id of the symbol.
    pub region: String,
}

/// Language-pack support as selection and region mapping see it. Coverage owns
/// no pack format: a host implements this to make pack-owned files selectable.
pub trait PackSelectionProvider {
    /// Load the packs installed for `root`.
    fn load<'a>(&'a self, root: &Path) -> Result<Box<dyn PackSelectionSnapshot + 'a>>;

    /// The same packs as the code graph sees them, so that graph freshness
    /// accounts for pack-owned inputs.
    fn graph_provider(&self) -> &dyn PackGraphProvider;

    /// Shell command line for a pack-declared test invocation, or `None` when
    /// it cannot be rendered safely.
    fn render_test_command(&self, cwd: &str, program: &str, args: &[String]) -> Option<String>;
}

/// The packs as loaded for one selection or one region mapping.
pub trait PackSelectionSnapshot {
    /// Whether any pack owns `path`. A pack that fails to resolve owns nothing.
    fn owns_path(&self, path: &str) -> bool;

    /// Declarations added, removed or changed by `diffs`.
    fn changed_pack_symbols(
        &self,
        root: &Path,
        diffs: &[FileDiff],
    ) -> Result<Vec<PackChangedSymbol>>;

    /// Graph records of `source` at `file`, from the graph-capable pack that
    /// owns it; `None` when no such pack does. Adapter diagnostics are an
    /// error: incomplete evidence is not returned.
    fn graph_records(&self, root: &Path, file: &str, source: &str) -> Result<Option<Vec<Edge>>>;
}

/// A host with no language packs.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopPackSelectionProvider;

impl PackSelectionProvider for NoopPackSelectionProvider {
    fn load<'a>(&'a self, _root: &Path) -> Result<Box<dyn PackSelectionSnapshot + 'a>> {
        Ok(Box::new(NoopPackSelectionProvider))
    }

    fn graph_provider(&self) -> &dyn PackGraphProvider {
        &NoopPackGraphProvider
    }

    fn render_test_command(&self, _cwd: &str, _program: &str, _args: &[String]) -> Option<String> {
        None
    }
}

impl PackSelectionSnapshot for NoopPackSelectionProvider {
    fn owns_path(&self, _path: &str) -> bool {
        false
    }

    fn changed_pack_symbols(
        &self,
        _root: &Path,
        _diffs: &[FileDiff],
    ) -> Result<Vec<PackChangedSymbol>> {
        Ok(Vec::new())
    }

    fn graph_records(&self, _root: &Path, _file: &str, _source: &str) -> Result<Option<Vec<Edge>>> {
        Ok(None)
    }
}
