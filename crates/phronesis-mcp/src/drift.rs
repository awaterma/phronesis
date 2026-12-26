//! `phr-mcp`'s drift surface: `phronesis_drift::drift` with the code source
//! wired to the structural graph.

use std::path::Path;

use phronesis_drift::drift::registry::{
    BindingDrift, CodeDriftProbe, CodeDriftStatus, run_all_with_probe, run_source_with_probe,
};
pub use phronesis_drift::drift::registry::{DEFAULT_LIMIT, MAX_LIMIT, SourceInputs};
pub use phronesis_drift::drift::render::{self, render_json, render_table};
pub use phronesis_drift::drift::types::{
    self, AggregateReport, Availability, Category, DriftItem, DriftReport, Evidence, Family,
    MissingReason, Source, Totals, Verdict, uncovered_count,
};

use crate::graph::{bindings, store, sync};

/// Reads rule bindings from `.phronesis`, refusing a graph that no longer
/// matches the tree.
pub struct GraphCodeDriftProbe;

impl CodeDriftProbe for GraphCodeDriftProbe {
    fn probe(&self, project_root: &Path) -> CodeDriftStatus {
        if !store::graph_path(project_root).is_file() {
            return CodeDriftStatus::NoGraph;
        }
        let index = match sync::load_index(&sync::index_path(project_root)) {
            Ok(index) => index,
            Err(error) => return CodeDriftStatus::Unreadable(error.to_string()),
        };
        if sync::check_freshness(project_root, &index) != sync::Freshness::Fresh {
            return CodeDriftStatus::StaleGraph;
        }
        let set = match bindings::load(&bindings::bindings_path(project_root)) {
            Ok(Some(set)) => set,
            Ok(None) => {
                return CodeDriftStatus::Bindings {
                    scanned: 0,
                    drifted: Vec::new(),
                };
            }
            Err(error) => return CodeDriftStatus::Unreadable(error.to_string()),
        };
        if set.generation != index.generation {
            return CodeDriftStatus::GenerationMismatch;
        }
        CodeDriftStatus::Bindings {
            scanned: set.bindings.len(),
            drifted: set
                .bindings
                .into_iter()
                .filter_map(|binding| {
                    let moved = match binding.state {
                        bindings::BindingState::Bound => return None,
                        bindings::BindingState::Moved => true,
                        bindings::BindingState::Stale => false,
                    };
                    Some(BindingDrift {
                        rule: binding.rule,
                        moved,
                        symbol: binding.symbol,
                        bound_to: binding.bound_to,
                        relocated: binding.relocated,
                        bound_at: binding.bound_at,
                        stale_at: binding.stale_at,
                    })
                })
                .collect(),
        }
    }
}

/// [`run_source_with_probe`] against this project's graph.
pub fn run_source(source: Source, inputs: &SourceInputs<'_>) -> DriftReport {
    run_source_with_probe(source, inputs, &GraphCodeDriftProbe)
}

/// [`run_all_with_probe`] against this project's graph.
pub fn run_all(sources: &[Source], inputs: &SourceInputs<'_>, limit: usize) -> AggregateReport {
    run_all_with_probe(sources, inputs, limit, &GraphCodeDriftProbe)
}

/// Keeps the `drift::registry::run_*` paths graph-backed too.
pub mod registry {
    pub use super::{run_all, run_source};
    pub use phronesis_drift::drift::registry::{
        DEFAULT_LIMIT, MAX_LIMIT, SourceInputs, apply_limit, clamp_limit,
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Corpus paths are pinned inside the temp dir so no real memory
    /// directory under `$HOME` is read.
    fn code_report(root: &Path) -> DriftReport {
        let memory = root.join("no-such-memory-dir");
        let wiki = root.join("no-such-wiki-dir");
        let inputs = SourceInputs {
            project_root: root,
            claude_md: None,
            memory_dir: Some(&memory),
            wiki_dir: Some(&wiki),
            suggest: false,
        };
        run_source(Source::Code, &inputs)
    }

    fn store_stale_binding(root: &Path, generation: u64) {
        bindings::store_atomic(
            &bindings::bindings_path(root),
            &bindings::BindingSet {
                version: bindings::BINDINGS_VERSION,
                generation,
                bindings: vec![bindings::Binding {
                    rule: "stale-rule".to_string(),
                    rule_hash: "hash".to_string(),
                    symbol: "old_fn".to_string(),
                    bound_to: vec!["crate::old_fn".to_string()],
                    surviving: Vec::new(),
                    relocated: Vec::new(),
                    bound_at: 10,
                    stale_at: Some(20),
                    state: bindings::BindingState::Stale,
                }],
            },
        )
        .expect("bindings");
    }

    #[test]
    fn code_source_is_missing_when_the_graph_has_not_been_built() {
        let d = tempfile::tempdir().expect("tempdir");
        assert!(matches!(
            code_report(d.path()).availability,
            Availability::Missing {
                reason: MissingReason::NoGraph
            }
        ));
    }

    #[test]
    fn code_source_reports_stale_bindings() {
        let d = tempfile::tempdir().expect("tempdir");
        sync::rebuild(d.path()).expect("graph");
        store_stale_binding(d.path(), 1);
        let report = code_report(d.path());
        assert!(matches!(
            report.availability,
            Availability::Present { scanned: 1 }
        ));
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].verdict, Verdict::Stale);
    }

    #[test]
    fn code_source_refuses_bindings_from_another_generation() {
        let d = tempfile::tempdir().expect("tempdir");
        sync::rebuild(d.path()).expect("graph");
        store_stale_binding(d.path(), 99);
        assert!(matches!(
            code_report(d.path()).availability,
            Availability::Errored { detail } if detail.contains("current graph generation")
        ));
    }

    #[test]
    fn run_all_and_the_registry_path_use_the_graph() {
        let d = tempfile::tempdir().expect("tempdir");
        sync::rebuild(d.path()).expect("graph");
        let memory = d.path().join("no-such-memory-dir");
        let inputs = SourceInputs {
            project_root: d.path(),
            claude_md: None,
            memory_dir: Some(&memory),
            wiki_dir: None,
            suggest: false,
        };
        for agg in [
            run_all(&[Source::Code], &inputs, DEFAULT_LIMIT),
            registry::run_all(&[Source::Code], &inputs, DEFAULT_LIMIT),
        ] {
            assert_eq!(agg.totals.sources_present, 1);
        }
    }
}
