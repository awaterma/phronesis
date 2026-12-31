//! Whole-tree audit of structural rules.
//!
//! The hook answers "is there a problem in the file being edited?" An audit
//! answers "where are all of them?" For graph rules those are the same
//! question with one binding freed, so the audit is expressed as: **assert
//! every file as the edited file, then fire once.**
//!
//! That framing matters more than it looks. The alternative — a bespoke
//! matcher for graph rules inside `audit.rs` — would be a second
//! implementation of joins and variable binding, free to disagree with the
//! engine the hook uses. A rule that blocks at the hook but reports clean in
//! the audit (or vice versa) is worse than no audit at all. Reusing the real
//! network makes disagreement impossible by construction.

use phr::{Fact, Rule};
use phronesis_graph::hydrate::EDITED_FILE;
use phronesis_graph::model::Edge;
use phronesis_graph::{ownership, store};
use std::collections::BTreeSet;
use std::path::Path;

/// Relations whose findings are useful for investigation but have not yet
/// earned enforcement trust across representative repositories.
///
/// Keeping this list explicit prevents a heuristic diagnostic from becoming
/// an audit headline merely because a project wrote a rule over it. Promotion
/// requires reviewed corpus results; graph queries remain available meanwhile.
pub(crate) const QUERY_ONLY_RELATIONS: &[&str] = &[
    "cue_import_diagnostic",
    "generated_artifact_diagnostic",
    "generated_without_consumer",
    "consumed_without_producer",
    "rhai_binding_diagnostic",
    "yaml_duplicate_key",
    "yaml_undefined_alias",
    // Ownership evidence is query-only for all of Phase One (spec §11): no
    // packaged rule references it, and no audit finding may be created from
    // it before precision is measured and its false-positive classes are
    // named. Suppression here is audit-only — a project-authored rule can
    // still fire, which Addendum A anticipates.
    ownership::OWNERSHIP_SITE,
    ownership::OWNERSHIP_SITE_IN_FUNCTION,
    ownership::OWNERSHIP_SITE_SPAN,
    ownership::CLONE_SITE,
    ownership::FILTER_SITE,
    ownership::AWAIT_SITE,
    ownership::MUTATION_SITE,
    ownership::SYNC_LOCK_SITE,
    ownership::OWNERSHIP_EVIDENCE,
    ownership::OWNERSHIP_ANALYSIS_STATUS,
    ownership::RESOLVED_TYPE,
    ownership::FILTER_BEFORE_CLONE,
    ownership::CLONE_BEFORE_AWAIT,
    ownership::READ_BEFORE_MUTATION,
    ownership::LOCK_SCOPE_ENDS_BEFORE_AWAIT,
];

/// One structural finding: a rule that matched, and the file it bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphHit {
    pub rule_id: String,
    /// `constraint_violation` or `constraint_warning`.
    pub action_type: String,
    /// The `?file` the rule bound, repo-relative.
    pub file: String,
    /// Compact identification of *what* matched — the bound entities other
    /// than the file, e.g. `crate::init::write_mcp_json · unwrap`.
    ///
    /// Deliberately not the rule's message. Audit lists many hits per rule,
    /// and repeating a paragraph of guidance for each one buries the only
    /// part that differs. The guidance is a property of the rule; the
    /// bindings are the finding.
    pub detail: String,
}

/// True when `rule` reads the structural graph and so cannot be evaluated by
/// the file-scanning audit loop.
pub fn is_graph_rule(rule: &Rule) -> bool {
    !crate::graph::hydrate::needed_relations(std::slice::from_ref(rule)).is_empty()
}

/// Whether a structural rule may participate in whole-tree audit output.
pub fn is_audit_eligible_graph_rule(rule: &Rule) -> bool {
    is_graph_rule(rule)
        && !rule
            .conditions
            .iter()
            .any(|condition| QUERY_ONLY_RELATIONS.contains(&condition.predicate.as_str()))
}

/// Render the bindings other than `file` as a compact ` · `-joined label.
///
/// Sorted by variable name so the same finding renders identically on every
/// run — audit output is diffed across snapshots by `phr-mcp trend`, and an
/// unstable label would read as churn.
fn compact_detail(bindings: &std::collections::HashMap<String, String>) -> String {
    let mut parts: Vec<(&str, &str)> = bindings
        .iter()
        .filter(|(k, _)| k.as_str() != "file" && k.as_str() != "?file")
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    parts.sort_unstable();
    parts
        .into_iter()
        .map(|(_, v)| v)
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Every file the graph knows about.
fn files_in_graph(edges: &[Edge]) -> BTreeSet<String> {
    edges
        .iter()
        .filter(|e| e.p == "file_type" || e.p == "defines_fn" || e.p == "declares_module")
        .filter_map(|e| e.a.first().cloned())
        .collect()
}

/// Evaluate every graph rule against the whole graph.
///
/// Returns an empty vector when no rule reads the graph, or when the graph
/// has not been built — an audit reports what it can see, and a missing
/// derived artifact is not a failure worth propagating.
pub async fn audit_graph_rules(root: &Path, rules: &[Rule]) -> Vec<GraphHit> {
    let graph_rules: Vec<&Rule> = rules
        .iter()
        .filter(|r| is_audit_eligible_graph_rule(r))
        .collect();
    if graph_rules.is_empty() {
        return Vec::new();
    }
    let needs_test_evidence = graph_rules.iter().any(|rule| {
        rule.conditions
            .iter()
            .any(|condition| condition.predicate == crate::graph::hydrate::NO_TEST_EVIDENCE)
    });
    let snapshot = needs_test_evidence.then(|| crate::test_evidence::graph_snapshot(root));
    let fallback_edges = if snapshot.as_ref().is_some_and(|snapshot| {
        snapshot.status == crate::test_evidence::GraphStatus::Current && snapshot.edges.is_some()
    }) {
        None
    } else {
        Some(store::load(&store::graph_path(root)).unwrap_or_default())
    };
    let edges: &[Edge] = match snapshot.as_ref() {
        Some(snapshot) if snapshot.status == crate::test_evidence::GraphStatus::Current => {
            snapshot.edges.as_deref().unwrap_or(&[])
        }
        _ => fallback_edges.as_deref().unwrap_or(&[]),
    };
    if edges.is_empty() {
        return Vec::new();
    }

    let network = crate::net::build_network();
    for rule in &graph_rules {
        if network.add_rule((*rule).clone()).await.is_err() {
            return Vec::new();
        }
    }

    for edge in edges {
        // Host-derived evidence is never read from durable graph rows. A
        // forged or legacy row must not stand in for the checked resolver.
        if edge.p != crate::graph::hydrate::NO_TEST_EVIDENCE {
            let _ = network.assert_fact(edge.to_fact()).await;
        }
    }
    if let Some(snapshot) = snapshot
        .as_ref()
        .filter(|snapshot| snapshot.status == crate::test_evidence::GraphStatus::Current)
        && let (Some(checked_edges), Some(index)) =
            (snapshot.edges.as_deref(), snapshot.index.as_ref())
    {
        for function in
            crate::test_evidence::production_without_test_from_graph(root, checked_edges, index)
        {
            let _ = network
                .assert_fact(Fact {
                    id: format!("{}:{function}", crate::graph::hydrate::NO_TEST_EVIDENCE),
                    predicate: crate::graph::hydrate::NO_TEST_EVIDENCE.to_string(),
                    args: vec![function],
                    timestamp: 0,
                    source: Some("graph:evidence".to_string()),
                })
                .await;
        }
    }
    // The audit's defining move: every file is the edited file, so rules
    // scoped to the current edit match everywhere instead of nowhere.
    for file in files_in_graph(edges) {
        let _ = network
            .assert_fact(Fact {
                id: format!("{EDITED_FILE}:{file}"),
                predicate: EDITED_FILE.to_string(),
                args: vec![file],
                timestamp: 0,
                source: Some("graph:context".to_string()),
            })
            .await;
    }

    // Matches must reach the agenda before they can fire; without this the
    // network reports zero consequences with every fact correctly asserted.
    if network.update_agenda().await.is_err() {
        return Vec::new();
    }
    let Ok(consequences) = network.fire_all_consequences() else {
        return Vec::new();
    };

    let mut hits = Vec::new();
    for c in &consequences {
        let Some(logged) = crate::hook_logged::LoggedConsequence::from_consequence(c) else {
            continue;
        };
        if !matches!(
            logged.action_type.as_str(),
            "constraint_violation" | "constraint_warning"
        ) {
            continue;
        }
        // `?file` is the binding every structural rule opens on; without it
        // the finding cannot be attributed to a location.
        let Some(file) = logged.bindings.get("file").or(logged.bindings.get("?file")) else {
            continue;
        };
        hits.push(GraphHit {
            rule_id: logged.rule_id.to_string(),
            action_type: logged.action_type.clone(),
            file: file.clone(),
            detail: compact_detail(&logged.bindings),
        });
    }
    hits.sort_by(|a, b| (&a.rule_id, &a.file, &a.detail).cmp(&(&b.rule_id, &b.file, &b.detail)));
    hits.dedup();
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language_packs::graph_provider::LanguagePackGraphProvider;
    use phr::{Action, Condition};
    use tempfile::TempDir;

    /// The shipped untested-risky-call rule, in engine form.
    fn untested_rule() -> Rule {
        Rule {
            id: "warn-untested-risky-call".into(),
            priority: 20,
            conditions: vec![
                cond(EDITED_FILE, &["?file"]),
                cond("file_type", &["?file", "production"]),
                cond("defines_fn", &["?file", "?func"]),
                cond("calls_api", &["?func", "?api"]),
                cond("no_direct_test", &["?func"]),
            ],
            actions: vec![Action {
                action_type: "constraint_warning".into(),
                params: vec!["`?func` in ?file calls ?api untested".into()],
                data: None,
            }],
        }
    }

    fn cond(p: &str, args: &[&str]) -> Condition {
        Condition {
            predicate: p.into(),
            args: args.iter().map(|s| (*s).to_string()).collect(),
            script: None,
        }
    }

    fn evidence_only_rule() -> Rule {
        Rule {
            id: "evidence-only".into(),
            priority: 1,
            conditions: vec![
                cond(EDITED_FILE, &["?file"]),
                cond("no_test_evidence", &["?func"]),
            ],
            actions: vec![Action {
                action_type: "constraint_warning".into(),
                params: vec!["`?func` lacks test evidence".into()],
                data: None,
            }],
        }
    }

    fn evidence_scoped_risky_rule() -> Rule {
        Rule {
            id: "evidence-scoped-risk".into(),
            priority: 1,
            conditions: vec![
                cond(EDITED_FILE, &["?file"]),
                cond("file_type", &["?file", "production"]),
                cond("defines_fn", &["?file", "?func"]),
                cond("calls_api", &["?func", "unwrap"]),
                cond("no_test_evidence", &["?func"]),
            ],
            actions: vec![Action {
                action_type: "constraint_warning".into(),
                params: vec!["`?func` has no available test evidence".into()],
                data: None,
            }],
        }
    }

    fn content_rule() -> Rule {
        Rule {
            id: "content-only".into(),
            priority: 1,
            conditions: vec![cond("new_content_contains", &[".unwrap()"])],
            actions: vec![],
        }
    }

    fn query_only_diagnostic_rule() -> Rule {
        Rule {
            id: "unvalidated-lifecycle-gap".into(),
            priority: 1,
            conditions: vec![cond("generated_without_consumer", &["?artifact"])],
            actions: vec![],
        }
    }

    fn consumed_without_producer_rule() -> Rule {
        Rule {
            id: "unvalidated-consumed-without-producer".into(),
            priority: 1,
            conditions: vec![cond("consumed_without_producer", &["?artifact"])],
            actions: vec![Action {
                action_type: "constraint_warning".into(),
                params: vec!["consumed config without producer".into()],
                data: None,
            }],
        }
    }

    /// Two flaggable files plus one clean, so a whole-tree sweep has to find
    /// more than the single file a hook would look at.
    fn project() -> TempDir {
        let d = TempDir::new().expect("tempdir");
        std::fs::create_dir_all(d.path().join("src")).expect("mkdir");
        std::fs::write(
            d.path().join("src/one.rs"),
            "pub fn danger_one(v: Vec<u32>) -> u32 { *v.first().expect(\"e\") }\n",
        )
        .expect("one");
        std::fs::write(
            d.path().join("src/two.rs"),
            "pub fn danger_two(v: Vec<u32>) -> u32 { *v.first().expect(\"e\") }\n",
        )
        .expect("two");
        std::fs::write(d.path().join("src/clean.rs"), "pub fn ok() -> u32 { 1 }\n").expect("clean");
        phronesis_graph::sync::rebuild_with_provider(d.path(), &LanguagePackGraphProvider)
            .expect("rebuild");
        d
    }

    #[test]
    fn demanded_evidence_is_graph_hydration_without_a_persisted_relation() {
        let rule = evidence_only_rule();
        assert!(is_graph_rule(&rule));
        assert!(is_audit_eligible_graph_rule(&rule));
        assert!(crate::graph::hydrate::needed_relations(&[rule]).contains("no_test_evidence"));
        assert!(
            !crate::graph::hydrate::GRAPH_RELATIONS.contains(&"no_test_evidence"),
            "host-derived evidence must not enter persisted graph vocabulary"
        );
    }

    #[tokio::test]
    async fn binary_reach_suppresses_risky_function_in_audit() {
        let d = TempDir::new().expect("tempdir");
        std::fs::create_dir_all(d.path().join("src")).expect("src");
        std::fs::create_dir_all(d.path().join("tests")).expect("tests");
        std::fs::write(
            d.path().join("Cargo.toml"),
            "[package]\nname = \"evidence_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[[bin]]\nname = \"runner\"\npath = \"src/main.rs\"\n",
        )
        .expect("manifest");
        std::fs::write(
            d.path().join("src/lib.rs"),
            "pub fn risky(value: Option<u8>) -> u8 { value.unwrap() }\n",
        )
        .expect("library");
        std::fs::write(
            d.path().join("src/main.rs"),
            "fn main() { let _ = evidence_fixture::risky(Some(1)); }\n",
        )
        .expect("binary");
        std::fs::write(
            d.path().join("tests/cli.rs"),
            "#[test] fn launches() { let _ = std::process::Command::new(env!(\"CARGO_BIN_EXE_runner\")).status(); }\n",
        )
        .expect("test");
        phronesis_graph::sync::rebuild_with_provider(d.path(), &LanguagePackGraphProvider)
            .expect("graph");

        let hits = audit_graph_rules(d.path(), &[evidence_scoped_risky_rule()]).await;
        assert!(
            hits.iter().all(|hit| !hit.detail.contains("risky")),
            "binary reach should suppress the risky function: {hits:?}"
        );
    }

    #[tokio::test]
    async fn stale_evidence_demand_preserves_unrelated_graph_audit_rules() {
        let d = TempDir::new().expect("tempdir");
        std::fs::create_dir_all(d.path().join("src")).expect("src");
        std::fs::write(d.path().join("src/lib.rs"), "pub fn uncovered() {}\n").expect("source");
        phronesis_graph::sync::rebuild_with_provider(d.path(), &LanguagePackGraphProvider)
            .expect("graph");
        std::fs::write(
            d.path().join("src/lib.rs"),
            "pub fn uncovered() { let _ = 1; }\n",
        )
        .expect("make graph stale");

        let ordinary = Rule {
            id: "ordinary-graph-rule".into(),
            priority: 1,
            conditions: vec![
                cond("file_type", &["?file", "production"]),
                cond("defines_fn", &["?file", "?func"]),
            ],
            actions: vec![Action {
                action_type: "constraint_warning".into(),
                params: vec!["ordinary graph match".into()],
                data: None,
            }],
        };
        let hits = audit_graph_rules(d.path(), &[ordinary, evidence_only_rule()]).await;
        assert!(
            hits.iter()
                .any(|hit| { hit.rule_id == "ordinary-graph-rule" && hit.file == "src/lib.rs" }),
            "stale evidence must not suppress unrelated audit over existing graph rows: {hits:?}"
        );
        assert!(
            hits.iter().all(|hit| hit.rule_id != "evidence-only"),
            "stale graph cannot establish absence: {hits:?}"
        );
    }

    #[tokio::test]
    async fn persisted_no_test_evidence_rows_are_ignored() {
        let d = TempDir::new().expect("tempdir");
        std::fs::create_dir_all(d.path().join("src")).expect("src");
        std::fs::write(
            d.path().join("src/lib.rs"),
            "pub fn covered() {}\n#[cfg(test)] mod tests { #[test] fn calls_covered() { super::covered(); } }\n",
        )
        .expect("source");
        phronesis_graph::sync::rebuild_with_provider(d.path(), &LanguagePackGraphProvider)
            .expect("graph");
        let graph_path = crate::graph::store::graph_path(d.path());
        let mut edges = crate::graph::store::load(&graph_path).expect("load graph");
        edges.push(phronesis_graph::model::Edge::base(
            "no_test_evidence",
            &["rust:crate::covered"],
            "src/lib.rs",
        ));
        crate::graph::store::write_atomic(&graph_path, &edges).expect("write forged graph row");
        let bytes = std::fs::read(&graph_path).expect("graph bytes");
        let index_path = crate::graph::sync::index_path(d.path());
        let mut index = crate::graph::sync::load_index(&index_path).expect("index");
        index.entries.insert(
            crate::graph::store::GRAPH_REL_PATH.to_string(),
            crate::graph::sync::hash_bytes(&bytes),
        );
        crate::graph::sync::save_index(&index_path, &index).expect("index forged row");

        let hits = audit_graph_rules(d.path(), &[evidence_only_rule()]).await;
        assert!(
            hits.is_empty(),
            "persisted host-only fact was trusted: {hits:?}"
        );
    }

    #[tokio::test]
    async fn edited_file_and_unary_evidence_are_sufficient_for_a_graph_rule() {
        let d = TempDir::new().expect("tempdir");
        std::fs::create_dir_all(d.path().join("src")).expect("src");
        std::fs::write(d.path().join("src/lib.rs"), "pub fn uncovered() {}\n").expect("source");
        phronesis_graph::sync::rebuild_with_provider(d.path(), &LanguagePackGraphProvider)
            .expect("graph");

        let hits = audit_graph_rules(d.path(), &[evidence_only_rule()]).await;
        assert!(
            hits.iter()
                .any(|hit| hit.file == "src/lib.rs" && hit.detail.contains("uncovered")),
            "bare edited_file plus unary host evidence should match: {hits:?}"
        );
    }

    #[tokio::test]
    async fn indirect_test_evidence_suppresses_risky_function_in_audit() {
        let d = TempDir::new().expect("tempdir");
        std::fs::create_dir_all(d.path().join("src")).expect("src");
        std::fs::write(
            d.path().join("src/lib.rs"),
            "pub fn danger_uncovered(v: Option<u8>) -> u8 { v.unwrap() }\npub fn danger_reached(v: Option<u8>) -> u8 { v.unwrap() }\nfn helper() { let _ = danger_reached(Some(1)); }\n#[cfg(test)] mod tests { #[test] fn reaches() { super::helper(); } }\n",
        )
        .expect("source");
        std::fs::write(d.path().join("src/safe.rs"), "pub fn safe() -> u8 { 1 }\n")
            .expect("safe file");
        phronesis_graph::sync::rebuild_with_provider(d.path(), &LanguagePackGraphProvider)
            .expect("graph");

        let hits = audit_graph_rules(d.path(), &[evidence_scoped_risky_rule()]).await;
        assert!(
            hits.iter()
                .any(|hit| hit.detail.contains("danger_uncovered")),
            "uncovered risky function should warn: {hits:?}"
        );
        assert!(
            hits.iter()
                .all(|hit| !hit.detail.contains("danger_reached")),
            "static reach through a helper should suppress the warning: {hits:?}"
        );
        assert!(
            hits.iter().all(|hit| hit.file == "src/lib.rs"),
            "audit should scope the risky function to its defining file: {hits:?}"
        );
    }

    #[test]
    fn a_graph_rule_is_recognized() {
        assert!(is_graph_rule(&untested_rule()));
    }

    #[test]
    fn a_content_rule_is_not_a_graph_rule() {
        assert!(!is_graph_rule(&content_rule()));
    }

    #[test]
    fn unvalidated_diagnostics_are_queryable_but_not_audit_eligible() {
        let rule = query_only_diagnostic_rule();
        assert!(is_graph_rule(&rule));
        assert!(!is_audit_eligible_graph_rule(&rule));
    }

    #[test]
    fn both_lifecycle_relations_are_queryable_but_excluded_from_audit() {
        // The query-only mandate: a warning over *either* lifecycle relation is
        // a graph rule (so a hook could bind it) but is excluded from
        // whole-tree audit, so it can never become an audit headline. The
        // excluded relation is the predicate, not the action or phase.
        assert!(is_graph_rule(&query_only_diagnostic_rule()));
        assert!(!is_audit_eligible_graph_rule(&query_only_diagnostic_rule()));
        let consumed = consumed_without_producer_rule();
        assert!(is_graph_rule(&consumed));
        assert!(!is_audit_eligible_graph_rule(&consumed));
    }

    #[tokio::test]
    async fn the_audit_finds_every_offending_file_not_just_one() {
        let d = project();
        let hits = audit_graph_rules(d.path(), &[untested_rule()]).await;
        let files: BTreeSet<&str> = hits.iter().map(|h| h.file.as_str()).collect();
        assert!(files.contains("src/one.rs"), "hits: {hits:?}");
        assert!(files.contains("src/two.rs"), "hits: {hits:?}");
    }

    #[tokio::test]
    async fn a_clean_file_produces_no_hit() {
        let d = project();
        let hits = audit_graph_rules(d.path(), &[untested_rule()]).await;
        assert!(hits.iter().all(|h| h.file != "src/clean.rs"), "{hits:?}");
    }

    #[tokio::test]
    async fn every_hit_carries_the_rule_that_produced_it() {
        let d = project();
        let hits = audit_graph_rules(d.path(), &[untested_rule()]).await;
        assert!(!hits.is_empty());
        assert!(hits.iter().all(|h| h.rule_id == "warn-untested-risky-call"));
    }

    #[tokio::test]
    async fn the_detail_names_what_matched() {
        let d = project();
        let hits = audit_graph_rules(d.path(), &[untested_rule()]).await;
        let one = hits
            .iter()
            .find(|h| h.file == "src/one.rs")
            .expect("hit for one.rs");
        assert!(one.detail.contains("danger_one"), "detail: {}", one.detail);
        assert!(one.detail.contains("expect"), "detail: {}", one.detail);
    }

    #[tokio::test]
    async fn the_detail_omits_the_rule_prose() {
        // Audit lists many hits per rule; repeating the guidance paragraph
        // for each buries the only part that differs.
        let d = project();
        let hits = audit_graph_rules(d.path(), &[untested_rule()]).await;
        assert!(!hits.is_empty());
        for h in &hits {
            assert!(
                !h.detail.contains("no_direct_test"),
                "prose leaked: {}",
                h.detail
            );
            assert!(h.detail.len() < 120, "detail too long: {}", h.detail);
        }
    }

    #[tokio::test]
    async fn the_detail_omits_the_file_it_is_already_keyed_by() {
        let d = project();
        let hits = audit_graph_rules(d.path(), &[untested_rule()]).await;
        let one = hits
            .iter()
            .find(|h| h.file == "src/one.rs")
            .expect("hit for one.rs");
        assert!(!one.detail.contains("src/one.rs"), "detail: {}", one.detail);
    }

    #[tokio::test]
    async fn rules_that_do_not_read_the_graph_are_ignored() {
        let d = project();
        assert!(
            audit_graph_rules(d.path(), &[content_rule()])
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_project_with_no_graph_reports_nothing_rather_than_failing() {
        let d = TempDir::new().expect("tempdir");
        assert!(
            audit_graph_rules(d.path(), &[untested_rule()])
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn results_are_deterministic_across_runs() {
        let d = project();
        let a = audit_graph_rules(d.path(), &[untested_rule()]).await;
        let b = audit_graph_rules(d.path(), &[untested_rule()]).await;
        assert_eq!(a, b);
    }
}
