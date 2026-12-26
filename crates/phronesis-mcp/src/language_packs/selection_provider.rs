//! Supplies installed and built-in language packs to coverage.

use std::path::Path;

use anyhow::{Result, bail};
use phronesis_coverage::select::FileDiff;
use phronesis_coverage::{PackChangedSymbol, PackSelectionProvider, PackSelectionSnapshot};
use phronesis_graph::PackGraphProvider;
use phronesis_graph::model::Edge;

use super::graph_provider::LanguagePackGraphProvider;
use super::{Capability, PackRegistry, TestCommand};

/// Coverage's view of this binary's and this project's language packs.
pub(crate) struct LanguagePackSelectionProvider;

impl PackSelectionProvider for LanguagePackSelectionProvider {
    fn load<'a>(&'a self, root: &Path) -> Result<Box<dyn PackSelectionSnapshot + 'a>> {
        Ok(Box::new(Snapshot(super::load(root)?)))
    }

    fn graph_provider(&self) -> &dyn PackGraphProvider {
        &LanguagePackGraphProvider
    }

    fn render_test_command(&self, cwd: &str, program: &str, args: &[String]) -> Option<String> {
        super::render_test_command(&TestCommand {
            cwd: cwd.to_string(),
            program: program.to_string(),
            args: args.to_vec(),
        })
        .ok()
    }
}

struct Snapshot(PackRegistry);

impl PackSelectionSnapshot for Snapshot {
    fn owns_path(&self, path: &str) -> bool {
        matches!(self.0.for_path(path), Ok(Some(_)))
    }

    fn changed_pack_symbols(
        &self,
        root: &Path,
        diffs: &[FileDiff],
    ) -> Result<Vec<PackChangedSymbol>> {
        Ok(super::changed_pack_symbols(&self.0, root, diffs)?)
    }

    fn graph_records(&self, root: &Path, file: &str, source: &str) -> Result<Option<Vec<Edge>>> {
        let Some(pack) = self.0.for_path_with(file, Capability::Graph)? else {
            return Ok(None);
        };
        let context = super::file_context(root, file, pack)?;
        let extraction = super::extract(pack, &context, source)?;
        if !extraction.diagnostics.is_empty() {
            bail!(
                "{} coverage extraction reported adapter diagnostics",
                pack.assets.manifest.id
            );
        }
        Ok(Some(super::graph_records(pack, &context, &extraction)?))
    }
}
