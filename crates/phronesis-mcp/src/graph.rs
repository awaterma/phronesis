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

    pub use phronesis_graph::hydrate::{EDITED_FILE, GRAPH_RELATIONS, Hydration};
    use std::collections::BTreeSet;

    /// Host-derived absence of all available test evidence. This predicate is
    /// intentionally not part of the persisted graph vocabulary.
    pub const NO_TEST_EVIDENCE: &str = "no_test_evidence";

    fn demands_no_test_evidence(rules: &[phr::Rule]) -> bool {
        rules.iter().any(|rule| {
            rule.conditions
                .iter()
                .any(|condition| condition.predicate == NO_TEST_EVIDENCE)
        })
    }

    /// Risky-call joins safely bound absence work only when every consuming
    /// rule has a positive literal API call on the exact same named function
    /// variable. Unsupported joins retain the complete absence projection.
    pub(super) fn bounded_no_test_evidence_apis(rules: &[phr::Rule]) -> Option<BTreeSet<String>> {
        let mut apis = BTreeSet::new();
        let mut demanded = false;
        for rule in rules {
            let absence_conditions: Vec<_> = rule
                .conditions
                .iter()
                .filter(|condition| condition.predicate == NO_TEST_EVIDENCE)
                .collect();
            if absence_conditions.is_empty() {
                continue;
            }
            demanded = true;
            if rule.conditions.iter().any(|condition| {
                condition.script.is_some()
                    || condition.predicate == "__script__"
                    || condition.predicate == "or"
            }) {
                return None;
            }
            for absence in absence_conditions {
                let [function] = absence.args.as_slice() else {
                    return None;
                };
                if !function.starts_with('?') || function.len() == 1 {
                    return None;
                }
                let joined_apis: BTreeSet<_> = rule
                    .conditions
                    .iter()
                    .filter(|condition| condition.predicate == "calls_api")
                    .filter(|condition| condition.script.is_none())
                    .filter_map(|condition| match condition.args.as_slice() {
                        [candidate, api] if candidate == function && !api.starts_with('?') => {
                            Some(api.clone())
                        }
                        _ => None,
                    })
                    .collect();
                if joined_apis.is_empty() {
                    return None;
                }
                apis.extend(joined_apis);
            }
        }
        demanded.then_some(apis)
    }

    /// Graph relations demanded by the loaded rules, including host-derived
    /// absence facts which require a verified graph but are never read from it.
    pub fn needed_relations(rules: &[phr::Rule]) -> BTreeSet<String> {
        let mut needed = phronesis_graph::hydrate::needed_relations(rules);
        if demands_no_test_evidence(rules) {
            needed.insert(NO_TEST_EVIDENCE.to_string());
        }
        needed
    }

    /// Rules which depend on the graph, including host-derived absence facts.
    pub fn graph_rule_ids(rules: &[phr::Rule]) -> BTreeSet<phr::RuleId> {
        let mut ids = phronesis_graph::hydrate::graph_rule_ids(rules);
        if demands_no_test_evidence(rules) {
            ids.extend(
                rules
                    .iter()
                    .filter(|rule| {
                        rule.conditions
                            .iter()
                            .any(|condition| condition.predicate == NO_TEST_EVIDENCE)
                    })
                    .map(|rule| phr::RuleId::from(rule.id.as_str())),
            );
        }
        ids
    }

    /// Load the facts the rules need, noting whether the graph is fresh.
    pub fn hydrate(root: &Path, rules: &[phr::Rule], edited_file: Option<&str>) -> Hydration {
        if !demands_no_test_evidence(rules) {
            return phronesis_graph::hydrate::hydrate_with_provider(
                root,
                rules,
                edited_file,
                &LanguagePackGraphProvider,
            );
        }

        let base_needed = phronesis_graph::hydrate::needed_relations(rules);
        let check_rules = [phr::Rule {
            id: "__host-no-test-evidence-hydration__".into(),
            priority: 0,
            conditions: vec![phr::Condition {
                predicate: "defines_fn".into(),
                args: vec!["?file".into(), "?func".into()],
                script: None,
            }],
            actions: Vec::new(),
        }];
        let rules_to_hydrate = if base_needed.is_empty() {
            check_rules.as_slice()
        } else {
            rules
        };
        let bounded_apis = bounded_no_test_evidence_apis(rules);
        let mut absence = None;
        let mut hydration = phronesis_graph::hydrate::hydrate_with_provider_and_fresh_graph(
            root,
            rules_to_hydrate,
            edited_file,
            &LanguagePackGraphProvider,
            |index, edges| {
                absence = Some(match bounded_apis.as_ref() {
                    Some(apis) => {
                        crate::test_evidence::production_without_test_from_graph_for_apis(
                            root, edges, index, apis,
                        )
                    }
                    None => {
                        crate::test_evidence::production_without_test_from_graph(root, edges, index)
                    }
                });
            },
        );
        if base_needed.is_empty() {
            hydration
                .facts
                .retain(|fact| fact.predicate != "defines_fn");
        }
        hydration.graph_rules = graph_rule_ids(rules);
        if let Some(functions) = absence {
            hydration
                .facts
                .extend(functions.into_iter().map(|function| phr::Fact {
                    id: format!("{NO_TEST_EVIDENCE}:{function}"),
                    predicate: NO_TEST_EVIDENCE.to_string(),
                    args: vec![function],
                    timestamp: 0,
                    source: Some("graph:evidence".to_string()),
                }));
        }
        hydration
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
