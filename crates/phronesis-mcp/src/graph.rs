//! Structural code-graph facts.
//!
//! The graph lives in the `phronesis-graph` crate. This module keeps its
//! public paths, and binds the entry points that need language packs to the
//! packs this binary ships and the project installs.

pub use phronesis_graph::{
    Edge, binary_runs, cue, data_contracts, decisions, derive, extract, helm3, java,
    json_extractor, lua, model, ownership, python, query, resolve, rhai, store, swift, typescript,
    unit, yaml,
};

/// Whole-tree audit of structural rules.
pub mod audit {
    pub use crate::graph_audit::*;
}

/// Durable bindings between rules and the code symbols they name.
pub mod bindings {
    use std::collections::BTreeMap;
    use std::path::Path;

    use crate::language_packs::graph_provider::LanguagePackGraphProvider;
    use crate::rules_file::SourceRule;
    use phronesis_governance::policy::SourceRule as PolicyRule;
    use phronesis_graph::bindings as core;
    use phronesis_graph::model::Edge;

    pub use phronesis_graph::bindings::{
        BINDINGS_REL_PATH, BINDINGS_VERSION, Binding, BindingSet, BindingState, ReconcileStamp,
        bindings_path, load, load_recovering, store_atomic,
    };

    fn policy(rules: &[SourceRule]) -> Vec<PolicyRule> {
        rules.iter().cloned().map(PolicyRule::from).collect()
    }

    /// Conservative function-call candidates named by the rule's
    /// `new_content_contains` literals.
    pub fn extract(rule: &SourceRule) -> Vec<String> {
        core::extract(&PolicyRule::from(rule.clone()))
    }

    /// Stable identity of a rule's definition.
    pub fn rule_hash(rule: &SourceRule) -> String {
        core::rule_hash(&PolicyRule::from(rule.clone()))
    }

    /// Reconcile prior binding history with the current rules and graph.
    pub fn reconcile(
        persisted: &BindingSet,
        rules: &[SourceRule],
        edges: &[Edge],
        generation: u64,
        now: i64,
    ) -> BindingSet {
        core::reconcile(persisted, &policy(rules), edges, generation, now)
    }

    /// Reconcile prior binding history with the current rules and graph.
    pub fn reconcile_with(
        persisted: &BindingSet,
        rules: &[SourceRule],
        edges: &[Edge],
        stamp: ReconcileStamp,
    ) -> BindingSet {
        core::reconcile_with(persisted, &policy(rules), edges, stamp)
    }

    /// Rules whose bound symbols no longer exist in a verified-fresh graph.
    pub fn stale_rules(
        root: &Path,
        graph_verified_fresh: bool,
    ) -> BTreeMap<phr::RuleId, Vec<String>> {
        core::stale_rules_with_provider(root, graph_verified_fresh, &LanguagePackGraphProvider)
    }
}

/// Hydration of graph edges into RETE facts.
pub mod hydrate {
    use std::path::Path;

    use crate::language_packs::graph_provider::LanguagePackGraphProvider;

    pub use phronesis_graph::hydrate::{
        EDITED_FILE, GRAPH_RELATIONS, Hydration, graph_rule_ids, needed_relations,
    };

    /// Load the facts the rules need, noting whether the graph is fresh.
    pub fn hydrate(root: &Path, rules: &[phr::Rule], edited_file: Option<&str>) -> Hydration {
        phronesis_graph::hydrate::hydrate_with_provider(
            root,
            rules,
            edited_file,
            &LanguagePackGraphProvider,
        )
    }
}

/// The per-save pipeline and the staleness index.
pub mod sync {
    use std::path::Path;

    use crate::language_packs::graph_provider::LanguagePackGraphProvider;

    pub use phronesis_graph::sync::{
        Freshness, GRAPH_FORMAT, INDEX_REL_PATH, Index, PerFileResolution,
        RESOLUTION_STATS_REL_PATH, SaveOutcome, TRACKED_EXTENSIONS,
        deprecated_graph_rule_predicates, graph_file_unverified, hash_bytes, hash_content,
        index_path, load_index, load_resolution_stats, reconcile_rules, resolution_stats_path,
        save_index, save_resolution_stats,
    };

    /// Compare the index against what is on disk under `root`.
    pub fn check_freshness(root: &Path, index: &Index) -> Freshness {
        phronesis_graph::sync::check_freshness_with_provider(
            root,
            index,
            &LanguagePackGraphProvider,
        )
    }

    /// Apply one save to the graph.
    pub fn on_save(root: &Path, file_path: &str, content: &str) -> std::io::Result<SaveOutcome> {
        phronesis_graph::sync::on_save_with_provider(
            root,
            file_path,
            content,
            &LanguagePackGraphProvider,
        )
    }

    /// Full rescan of every tracked file.
    pub fn rebuild(root: &Path) -> std::io::Result<SaveOutcome> {
        phronesis_graph::sync::rebuild_with_provider(root, &LanguagePackGraphProvider)
    }

    /// Hook entry point: regenerate the graph after a document save.
    pub fn record_from_disk(root: &Path, file_path: &str) {
        phronesis_graph::sync::record_from_disk_with_provider(
            root,
            file_path,
            &LanguagePackGraphProvider,
        )
    }
}

#[cfg(test)]
mod tests;
