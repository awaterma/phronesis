//! Shared, read-only explanation of static and observed evidence for one function.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use phronesis_coverage::{HitRecord, store};
use serde::Serialize;

use crate::graph::{self, Edge};

mod observations;
use observations::observations_for_functions;
#[cfg(test)]
use observations::{map_site_targets, observation_record_eligible, path_batches};

#[cfg(test)]
std::thread_local! {
    static GRAPH_SNAPSHOT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_graph_snapshot_calls() {
    GRAPH_SNAPSHOT_CALLS.with(|calls| calls.set(0));
}

#[cfg(test)]
pub(crate) fn graph_snapshot_calls() -> usize {
    GRAPH_SNAPSHOT_CALLS.with(std::cell::Cell::get)
}

#[cfg(test)]
std::thread_local! {
    static OBSERVATION_TARGETS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn reset_observation_targets() {
    OBSERVATION_TARGETS.with(|targets| targets.borrow_mut().clear());
}

#[cfg(test)]
pub(crate) fn observation_targets() -> Vec<String> {
    OBSERVATION_TARGETS.with(|targets| targets.borrow().clone())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphStatus {
    Current,
    Stale,
    Outdated,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageStatus {
    Current,
    Stale,
    Missing,
    Busy,
    Corrupt,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FunctionStatus {
    Known,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    Direct,
    StaticReach,
    BinaryReach,
    Observed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphReport {
    pub status: GraphStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CoverageReport {
    pub status: CoverageStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvidenceRow {
    pub test: String,
    pub kind: EvidenceKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regions: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvidenceReport {
    pub schema_version: u8,
    pub function: String,
    pub function_status: FunctionStatus,
    pub graph: GraphReport,
    pub coverage: CoverageReport,
    pub evidence: Vec<EvidenceRow>,
}

/// Return sorted, independent evidence kinds for one canonical graph identity.
pub fn query(root: &Path, function: &str) -> EvidenceReport {
    let graph = graph_snapshot(root);
    let (coverage, hits, head) = read_coverage(root);
    let Some(edges) = graph.edges.as_deref() else {
        return EvidenceReport {
            schema_version: 1,
            function: function.to_string(),
            function_status: FunctionStatus::Unknown,
            graph: GraphReport {
                status: graph.status,
            },
            coverage,
            evidence: Vec::new(),
        };
    };
    let known = edges
        .iter()
        .any(|edge| edge.p == "defines_fn" && edge.a.get(1).is_some_and(|name| name == function));
    if !known {
        return EvidenceReport {
            schema_version: 1,
            function: function.to_string(),
            function_status: FunctionStatus::Unknown,
            graph: GraphReport {
                status: graph.status,
            },
            coverage,
            evidence: Vec::new(),
        };
    }
    let helpers: BTreeSet<&str> = edges
        .iter()
        .filter(|edge| edge.p == "rust_test_helper" && edge.a.len() == 1)
        .map(|edge| edge.a[0].as_str())
        .collect();
    let mut kinds = BTreeSet::new();
    for edge in edges {
        match (edge.p.as_str(), edge.a.as_slice()) {
            ("tested_by", [target, test])
                if target == function && !helpers.contains(test.as_str()) =>
            {
                kinds.insert((test.clone(), EvidenceKind::Direct));
            }
            ("test_reaches", [test, target])
                if target == function && !helpers.contains(test.as_str()) =>
            {
                kinds.insert((test.clone(), EvidenceKind::StaticReach));
            }
            _ => {}
        }
    }
    let mains: BTreeSet<&str> = edges
        .iter()
        .filter(|edge| edge.p == "bin_reaches" && edge.a.len() == 2 && edge.a[1] == function)
        .map(|edge| edge.a[0].as_str())
        .collect();
    for edge in edges
        .iter()
        .filter(|edge| edge.p == "test_reaches" && edge.a.len() == 2)
    {
        if mains.contains(edge.a[1].as_str()) && !helpers.contains(edge.a[0].as_str()) {
            kinds.insert((edge.a[0].clone(), EvidenceKind::BinaryReach));
        }
    }
    let targets = BTreeSet::from([function.to_string()]);
    let (coverage, matches) = if coverage.status == CoverageStatus::Current {
        let (status, matches) = observations_for_functions(
            root,
            &targets,
            edges,
            graph.index.as_ref(),
            coverage.clone(),
            &hits,
            head.as_deref(),
        );
        let mut report = coverage;
        report.status = status;
        (report, matches)
    } else {
        (coverage, BTreeMap::new())
    };
    let mut evidence: Vec<EvidenceRow> = kinds
        .into_iter()
        .map(|(test, kind)| EvidenceRow {
            test,
            kind,
            revision: None,
            regions: None,
        })
        .collect();
    for (test, entries) in matches {
        let regions: Vec<String> = entries
            .into_iter()
            .filter_map(|(owner, region)| (owner == function).then_some(region))
            .collect();
        if !regions.is_empty() {
            evidence.push(EvidenceRow {
                test,
                kind: EvidenceKind::Observed,
                revision: coverage.revision.clone(),
                regions: Some(regions),
            });
        }
    }
    evidence.sort_by(|a, b| (&a.test, a.kind, &a.regions).cmp(&(&b.test, b.kind, &b.regions)));
    EvidenceReport {
        schema_version: 1,
        function: function.to_string(),
        function_status: FunctionStatus::Known,
        graph: GraphReport {
            status: graph.status,
        },
        coverage,
        evidence,
    }
}

/// Production functions for which no available static or current observed evidence exists.
/// An untrusted graph produces an empty set because absence cannot be established.
pub fn production_without_test(root: &Path) -> BTreeSet<String> {
    let graph = graph_snapshot(root);
    let (Some(edges), Some(index)) = (graph.edges.as_deref(), graph.index.as_ref()) else {
        return BTreeSet::new();
    };
    production_without_test_from_graph(root, edges, index)
}

/// Derive the host-only absence projection from graph values already checked
/// by the core loader or `graph_snapshot`. This function performs no graph IO.
pub(crate) fn production_without_test_from_graph(
    root: &Path,
    edges: &[Edge],
    index: &graph::sync::Index,
) -> BTreeSet<String> {
    production_without_test_from_graph_limited(root, edges, index, None)
}

/// Hook-only projection for rules whose positive calls_api join bounds the
/// function identities that can consume no_test_evidence facts.
pub(crate) fn production_without_test_from_graph_for_apis(
    root: &Path,
    edges: &[Edge],
    index: &graph::sync::Index,
    apis: &BTreeSet<String>,
) -> BTreeSet<String> {
    let functions: BTreeSet<String> = edges
        .iter()
        .filter(|edge| edge.p == "calls_api" && edge.a.len() == 2 && apis.contains(&edge.a[1]))
        .map(|edge| edge.a[0].clone())
        .collect();
    production_without_test_from_graph_limited(root, edges, index, Some(&functions))
}

fn production_without_test_from_graph_limited(
    root: &Path,
    edges: &[Edge],
    index: &graph::sync::Index,
    allowed_functions: Option<&BTreeSet<String>>,
) -> BTreeSet<String> {
    let production_files: BTreeSet<&str> = edges
        .iter()
        .filter(|edge| edge.p == "file_type" && edge.a.len() == 2 && edge.a[1] == "production")
        .map(|edge| edge.a[0].as_str())
        .collect();
    let helpers: BTreeSet<&str> = edges
        .iter()
        .filter(|edge| edge.p == "rust_test_helper" && edge.a.len() == 1)
        .map(|edge| edge.a[0].as_str())
        .collect();
    let candidates: BTreeSet<String> = edges
        .iter()
        .filter(|edge| edge.p == "defines_fn" && edge.a.len() == 2)
        .filter(|edge| production_files.contains(edge.a[0].as_str()))
        .filter(|edge| !helpers.contains(edge.a[1].as_str()))
        .filter(|edge| allowed_functions.is_none_or(|allowed| allowed.contains(&edge.a[1])))
        .map(|edge| edge.a[1].clone())
        .collect();
    let mut has_evidence = BTreeSet::new();
    for edge in edges {
        match (edge.p.as_str(), edge.a.as_slice()) {
            ("tested_by", [function, test]) if !helpers.contains(test.as_str()) => {
                has_evidence.insert(function.clone());
            }
            ("test_reaches", [test, function]) if !helpers.contains(test.as_str()) => {
                has_evidence.insert(function.clone());
            }
            _ => {}
        }
    }
    let mut functions_by_main: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for edge in edges
        .iter()
        .filter(|edge| edge.p == "bin_reaches" && edge.a.len() == 2)
    {
        functions_by_main
            .entry(edge.a[0].as_str())
            .or_default()
            .push(edge.a[1].as_str());
    }
    let reached_mains: BTreeSet<&str> = edges
        .iter()
        .filter(|edge| {
            edge.p == "test_reaches" && edge.a.len() == 2 && !helpers.contains(edge.a[0].as_str())
        })
        .map(|edge| edge.a[1].as_str())
        .collect();
    for main in reached_mains {
        if let Some(functions) = functions_by_main.get(main) {
            has_evidence.extend(functions.iter().map(|function| (*function).to_string()));
        }
    }
    let observation_candidates: BTreeSet<String> =
        candidates.difference(&has_evidence).cloned().collect();
    if !observation_candidates.is_empty() {
        let (coverage, hits, head) = read_coverage(root);
        if coverage.status == CoverageStatus::Current {
            #[cfg(test)]
            OBSERVATION_TARGETS.with(|targets| {
                *targets.borrow_mut() = observation_candidates.iter().cloned().collect()
            });
            let (_observation_status, observations) = observations_for_functions(
                root,
                &observation_candidates,
                edges,
                Some(index),
                coverage,
                &hits,
                head.as_deref(),
            );
            has_evidence.extend(
                observations
                    .into_values()
                    .flatten()
                    .map(|(function, _region)| function),
            );
        }
    }
    candidates.difference(&has_evidence).cloned().collect()
}

pub(crate) struct GraphSnapshot {
    pub(crate) status: GraphStatus,
    pub(crate) edges: Option<Vec<Edge>>,
    pub(crate) index: Option<graph::sync::Index>,
}

pub(crate) fn graph_snapshot(root: &Path) -> GraphSnapshot {
    #[cfg(test)]
    GRAPH_SNAPSHOT_CALLS.with(|calls| calls.set(calls.get() + 1));
    let index_path = root.join(graph::sync::INDEX_REL_PATH);
    let graph_path = root.join(graph::store::GRAPH_REL_PATH);
    if !index_path.is_file() || !graph_path.is_file() {
        return GraphSnapshot {
            status: GraphStatus::Unavailable,
            edges: None,
            index: None,
        };
    }
    let Ok(index) = graph::sync::load_index(&index_path) else {
        return GraphSnapshot {
            status: GraphStatus::Unavailable,
            edges: None,
            index: None,
        };
    };
    match graph::sync::check_freshness(root, &index) {
        graph::sync::Freshness::Fresh => {}
        graph::sync::Freshness::Stale(_) => {
            return GraphSnapshot {
                status: GraphStatus::Stale,
                edges: None,
                index: Some(index),
            };
        }
        graph::sync::Freshness::Outdated { .. } => {
            return GraphSnapshot {
                status: GraphStatus::Outdated,
                edges: None,
                index: Some(index),
            };
        }
    }
    let Ok(body) = std::fs::read_to_string(graph_path) else {
        return GraphSnapshot {
            status: GraphStatus::Unavailable,
            edges: None,
            index: Some(index),
        };
    };
    if index.entries.get(graph::store::GRAPH_REL_PATH).copied()
        != Some(graph::sync::hash_content(&body))
    {
        return GraphSnapshot {
            status: GraphStatus::Stale,
            edges: None,
            index: Some(index),
        };
    }
    let (edges, rejected) = graph::model::parse_jsonl(&body);
    if rejected != 0 {
        return GraphSnapshot {
            status: GraphStatus::Unavailable,
            edges: None,
            index: Some(index),
        };
    }
    let Ok(index_after) = graph::sync::load_index(&root.join(graph::sync::INDEX_REL_PATH)) else {
        return GraphSnapshot {
            status: GraphStatus::Unavailable,
            edges: None,
            index: Some(index),
        };
    };
    if index_after != index
        || graph::sync::check_freshness(root, &index_after) != graph::sync::Freshness::Fresh
    {
        return GraphSnapshot {
            status: GraphStatus::Stale,
            edges: None,
            index: Some(index_after),
        };
    }
    GraphSnapshot {
        status: GraphStatus::Current,
        edges: Some(edges),
        index: Some(index),
    }
}

fn read_coverage(root: &Path) -> (CoverageReport, Vec<HitRecord>, Option<String>) {
    match store::load_store(root) {
        store::StoreState::Missing => (
            CoverageReport {
                status: CoverageStatus::Missing,
                revision: None,
            },
            Vec::new(),
            None,
        ),
        store::StoreState::Busy => (
            CoverageReport {
                status: CoverageStatus::Busy,
                revision: None,
            },
            Vec::new(),
            None,
        ),
        store::StoreState::Corrupt(_) => (
            CoverageReport {
                status: CoverageStatus::Corrupt,
                revision: None,
            },
            Vec::new(),
            None,
        ),
        store::StoreState::Loaded { index, hits } => {
            let head = crate::lifecycle::outcome::git_head(root);
            let Some(head_sha) = head.as_deref() else {
                return (
                    CoverageReport {
                        status: CoverageStatus::Unavailable,
                        revision: None,
                    },
                    Vec::new(),
                    None,
                );
            };
            if store::is_stale(&index, Some(head_sha)) {
                return (
                    CoverageReport {
                        status: CoverageStatus::Stale,
                        revision: Some(index.revision),
                    },
                    Vec::new(),
                    head,
                );
            }
            (
                CoverageReport {
                    status: CoverageStatus::Current,
                    revision: Some(index.revision),
                },
                hits,
                head,
            )
        }
    }
}

#[cfg(test)]
#[path = "test_evidence/tests.rs"]
mod tests;
