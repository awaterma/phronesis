//! Graph behaviour that depends on host types: embedded language packs, the
//! rules writer, coverage command rendering and the audit's relation list.

#[cfg(all(feature = "go-grammar", feature = "rhai"))]
use super::{Edge, store};
use super::{audit, extract, ownership, sync, typescript, unit};
use std::collections::BTreeMap;
use std::path::Path;
use tempfile::TempDir;

fn project() -> TempDir {
    let d = TempDir::new().expect("tempdir");
    std::fs::create_dir_all(d.path().join("src")).expect("mkdir src");
    d
}

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(p, body).expect("write");
}

#[cfg(all(feature = "go-grammar", feature = "rhai"))]
fn edges(root: &Path) -> Vec<Edge> {
    store::load(&store::graph_path(root)).expect("load")
}

fn index(root: &Path) -> sync::Index {
    sync::load_index(&sync::index_path(root)).expect("index")
}

fn builtin_keys(index: &sync::Index) -> Vec<String> {
    index
        .entries
        .keys()
        .filter(|key| key.starts_with(phronesis_graph::mcp_support::BUILTIN_PACK_KEY_PREFIX))
        .cloned()
        .collect()
}

#[test]
fn native_incremental_save_keeps_embedded_pack_input_fresh() {
    let d = project();
    write(d.path(), "src/lib.rs", "fn first() {}\n");
    sync::rebuild(d.path()).expect("rebuild");
    let before = builtin_keys(&index(d.path()));
    let changed = "fn second() {}\n";
    write(d.path(), "src/lib.rs", changed);
    sync::on_save(d.path(), "src/lib.rs", changed).expect("incremental save");
    assert_eq!(
        sync::check_freshness(d.path(), &index(d.path())),
        sync::Freshness::Fresh
    );
    assert_eq!(builtin_keys(&index(d.path())), before);
    #[cfg(feature = "go-grammar")]
    assert!(!before.is_empty(), "the embedded Go pack is an input");
}

/// A graph built under an older embedded pack (a binary upgrade that changes
/// the bundled Go assets) must not be certified fresh by a native incremental
/// save. The save re-extracts only its own file, so it must rebuild first
/// when the stored embedded digests differ.
#[cfg(all(feature = "go-grammar", feature = "rhai"))]
#[test]
fn incremental_save_rebuilds_when_embedded_pack_digests_changed() {
    let d = project();
    write(d.path(), "src/lib.rs", "fn first() {}\n");
    write(d.path(), "a.go", "package main\n\nfunc A() {}\n");
    sync::rebuild(d.path()).expect("rebuild");
    let go_edges = |root: &Path| edges(root).iter().filter(|e| e.src == "a.go").count();
    assert!(go_edges(d.path()) > 0, "the Go pack contributes edges");

    // Simulate a graph produced by a binary whose embedded Go pack differs:
    // its Go edges are gone (stand-ins for edges the old pack produced) and
    // the index records another digest. Everything else stays consistent.
    let kept: Vec<Edge> = edges(d.path())
        .into_iter()
        .filter(|e| e.src != "a.go")
        .collect();
    store::write_atomic(&store::graph_path(d.path()), &kept).expect("write graph");
    let ipath = sync::index_path(d.path());
    let mut stale = index(d.path());
    let graph_bytes = std::fs::read(store::graph_path(d.path())).expect("graph bytes");
    stale.entries.insert(
        store::GRAPH_REL_PATH.to_string(),
        sync::hash_bytes(&graph_bytes),
    );
    for key in builtin_keys(&stale) {
        stale.entries.insert(key, 0);
    }
    sync::save_index(&ipath, &stale).expect("save index");

    let changed = "fn second() {}\n";
    write(d.path(), "src/lib.rs", changed);
    sync::on_save(d.path(), "src/lib.rs", changed).expect("incremental save");
    assert!(
        go_edges(d.path()) > 0,
        "stale embedded-pack evidence was certified instead of re-extracted"
    );
    assert_eq!(
        sync::check_freshness(d.path(), &index(d.path())),
        sync::Freshness::Fresh
    );
}

#[test]
fn writing_rules_reconciles_without_advancing_the_graph() {
    let d = project();
    write(d.path(), "src/lib.rs", "pub fn late_rule_target() {}\n");
    sync::rebuild(d.path()).expect("rebuild");
    let generation = index(d.path()).generation;

    let source: crate::rules_file::SourceRule = serde_json::from_value(serde_json::json!({
        "id": "late-rule",
        "phase": "pre",
        "when": [{"new_content_contains": "late_rule_target("}],
        "then": {"block": "target contract"}
    }))
    .expect("rule");
    crate::rules_file::write_source(&crate::rules_file::default_path(d.path()), &[source])
        .expect("rules write");

    let set = super::bindings::load(&super::bindings::bindings_path(d.path()))
        .expect("load")
        .expect("bindings");
    assert_eq!(set.generation, generation);
    assert_eq!(set.bindings.len(), 1);
    assert_eq!(set.bindings[0].symbol, "late_rule_target");
}

#[test]
fn typescript_test_ids_render_runnable_vitest_commands() {
    let file = "tests/store.test.ts";
    let context = unit::UnitContext {
        id: "typescript:myapp".to_string(),
        module_base: "src".to_string(),
        siblings: BTreeMap::new(),
        ts: unit::TsConfig {
            base_url: "src".to_string(),
            paths: BTreeMap::new(),
        },
        files: [file.to_string()].into_iter().collect(),
        lua_files: Vec::new(),
        cue_files: Vec::new(),
        test_target: false,
    };
    let out: extract::Extracted = typescript::extract_typescript(
        file,
        r#"
        describe('first::scope', () => { describe('nested', () => { it('loads', () => load()); }); });
        describe('second', () => { it('loads', () => load()); });
        it('outside', () => load());
        describe(dynamicName, () => { it('unknown', () => load()); });
        describe(`dynamic ${name}`, () => { it('unknownTemplate', () => load()); });
    "#,
        &context,
    );
    let titles: Vec<_> = out
        .edges
        .iter()
        .filter(|e| e.p == "defines_test")
        .map(|e| e.a[1].clone())
        .collect();
    assert_eq!(titles.len(), 3, "{titles:?}");
    for title in ["first::scope nested loads", "second loads", "outside"] {
        let id = titles
            .iter()
            .find(|id| id.ends_with(title))
            .expect("full title");
        let command =
            crate::coverage::language::typescript::render_command_with_tool(id, file, "c8+vitest")
                .expect("command");
        assert!(command.ends_with(&format!("-t '^{title}$'")), "{command}");
    }
}

// Pins spec §11: Phase One relations are query-only, and membership in
// QUERY_ONLY_RELATIONS is the only thing that keeps them out of audit.
#[test]
fn every_ownership_relation_is_query_only() {
    for relation in ownership::OWNERSHIP_RELATIONS {
        assert!(
            audit::QUERY_ONLY_RELATIONS.contains(relation),
            "{relation} must be query-only until precision is measured (§11)"
        );
    }
}
