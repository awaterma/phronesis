//! The `PackGraphProvider` seam, driven by a fake provider.

use std::collections::BTreeSet;
use std::path::Path;

use phronesis_graph::model::Edge;
use phronesis_graph::store;
use phronesis_graph::sync::{self, Freshness};
use phronesis_graph::{
    NoopPackGraphProvider, PackGraphProvider, PackGraphSnapshot, PackLoadError, PackSource,
};

/// Claims `.toy` files; each contributes one `defines_fn` edge.
struct Toy {
    digest: &'static str,
    broken: bool,
}

struct ToySnapshot;

impl PackGraphSnapshot for ToySnapshot {
    fn graph_extensions(&self) -> BTreeSet<String> {
        BTreeSet::from(["toy".to_string()])
    }

    fn context_file_names(&self) -> BTreeSet<String> {
        BTreeSet::from(["toy.cfg".to_string()])
    }

    fn context_files_for(&self, rel: &str) -> Result<Option<Vec<String>>, String> {
        Ok(rel.ends_with(".toy").then(|| vec!["toy.cfg".to_string()]))
    }

    fn extract_source(&self, root: &Path, rel: &str) -> Result<Option<PackSource>, String> {
        if !rel.ends_with(".toy") {
            return Ok(None);
        }
        let content = std::fs::read_to_string(root.join(rel)).map_err(|e| e.to_string())?;
        let edges = vec![Edge::base("defines_fn", &[rel, "toy::f"], rel)];
        Ok(Some(PackSource { content, edges }))
    }
}

impl PackGraphProvider for Toy {
    fn load<'a>(&'a self, _root: &Path) -> Result<Box<dyn PackGraphSnapshot + 'a>, PackLoadError> {
        if self.broken {
            return Err(PackLoadError {
                drift_path: ".toy-packs/broken".to_string(),
                message: "toy pack is broken".to_string(),
            });
        }
        Ok(Box::new(ToySnapshot))
    }

    fn store_dir(&self) -> Option<&str> {
        Some(".toy-packs")
    }

    fn builtin_digests(&self) -> Vec<(String, String)> {
        vec![("toy".to_string(), self.digest.to_string())]
    }

    fn read_input(&self, root: &Path, rel: &str) -> Option<Vec<u8>> {
        std::fs::read(root.join(rel)).ok()
    }

    fn resolve_references(&self, base: &[Edge]) -> Vec<Edge> {
        if base.iter().any(|e| e.src == "a.toy") {
            vec![Edge::base("calls", &["toy::f", "toy::g"], "a.toy")]
        } else {
            Vec::new()
        }
    }
}

const TOY: Toy = Toy {
    digest: "v1",
    broken: false,
};

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.toy"), "f").expect("source");
    std::fs::write(dir.path().join("toy.cfg"), "cfg").expect("context");
    dir
}

fn edges(root: &Path) -> Vec<Edge> {
    store::load(&store::graph_path(root)).expect("graph")
}

fn index(root: &Path) -> sync::Index {
    sync::load_index(&sync::index_path(root)).expect("index")
}

#[test]
fn provider_supplies_edges_references_and_freshness_inputs() {
    let dir = project();
    sync::rebuild_with_provider(dir.path(), &TOY).expect("rebuild");

    let graph = edges(dir.path());
    assert!(
        graph
            .iter()
            .any(|e| e.p == "defines_fn" && e.src == "a.toy")
    );
    assert!(graph.iter().any(|e| e.p == "calls" && e.src == "a.toy"));
    let idx = index(dir.path());
    for key in ["a.toy", "toy.cfg", "@pack-builtin/toy"] {
        assert!(idx.entries.contains_key(key), "{key} missing: {idx:?}");
    }
    assert_eq!(
        sync::check_freshness_with_provider(dir.path(), &idx, &TOY),
        Freshness::Fresh
    );
}

#[test]
fn a_changed_builtin_digest_is_drift() {
    let dir = project();
    sync::rebuild_with_provider(dir.path(), &TOY).expect("rebuild");
    let upgraded = Toy {
        digest: "v2",
        broken: false,
    };
    assert_eq!(
        sync::check_freshness_with_provider(dir.path(), &index(dir.path()), &upgraded),
        Freshness::Stale(vec!["@pack-builtin/toy".to_string()])
    );
}

#[test]
fn a_load_failure_names_its_drift_path_and_refuses_rebuild() {
    let dir = project();
    sync::rebuild_with_provider(dir.path(), &TOY).expect("rebuild");
    let before = edges(dir.path());
    let broken = Toy {
        digest: "v1",
        broken: true,
    };

    let Freshness::Stale(files) =
        sync::check_freshness_with_provider(dir.path(), &index(dir.path()), &broken)
    else {
        panic!("a broken pack must be stale");
    };
    assert!(
        files.contains(&".toy-packs/broken".to_string()),
        "{files:?}"
    );
    let error = sync::rebuild_with_provider(dir.path(), &broken).expect_err("refused");
    assert_eq!(error.to_string(), "toy pack is broken");
    assert_eq!(edges(dir.path()), before);
}

#[test]
fn an_incremental_save_of_a_claimed_file_rebuilds() {
    let dir = project();
    sync::rebuild_with_provider(dir.path(), &TOY).expect("rebuild");
    std::fs::write(dir.path().join("b.toy"), "g").expect("source");
    std::fs::write(dir.path().join("a.toy"), "f2").expect("source");

    sync::on_save_with_provider(dir.path(), "a.toy", "f2", &TOY).expect("save");

    assert!(edges(dir.path()).iter().any(|e| e.src == "b.toy"));
}

#[test]
fn the_noop_provider_tracks_no_pack_files() {
    let dir = project();
    sync::rebuild_with_provider(dir.path(), &NoopPackGraphProvider).expect("rebuild");
    assert!(edges(dir.path()).iter().all(|e| e.src != "a.toy"));
    assert!(!index(dir.path()).entries.contains_key("a.toy"));
}
