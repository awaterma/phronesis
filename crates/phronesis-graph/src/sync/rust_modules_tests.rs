//! Rust test-module attribution and binary-local module resolution regressions.

use super::*;
use crate::model::Edge;
use crate::store;
use std::collections::BTreeSet;
use tempfile::TempDir;

const MANIFEST: &str = "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(path, body).expect("write");
}

fn fixture() -> TempDir {
    let root = TempDir::new().expect("tempdir");
    write(root.path(), "Cargo.toml", MANIFEST);
    root
}

fn edges(root: &Path) -> Vec<Edge> {
    store::load(&store::graph_path(root)).expect("load graph")
}

fn has(graph: &[Edge], relation: &str, args: &[&str]) -> bool {
    graph
        .iter()
        .any(|edge| edge.p == relation && edge.a == args)
}

fn reached(graph: &[Edge], test: &str) -> BTreeSet<String> {
    graph
        .iter()
        .filter(|edge| edge.p == "test_reaches" && edge.a[0] == test)
        .map(|edge| edge.a[1].clone())
        .collect()
}

#[test]
fn a_cfg_test_external_module_and_nested_child_keep_helpers_out_of_test_origins() {
    let root = fixture();
    write(
        root.path(),
        "src/lib.rs",
        "pub fn engine() {}\n#[cfg(test)]\nmod tests;\n",
    );
    write(
        root.path(),
        "src/tests.rs",
        "mod nested;\nfn setup() { nested::exercise(); }\n#[test]\nfn test_uses_setup() { setup(); }\n",
    );
    write(
        root.path(),
        "src/tests/nested.rs",
        "pub(super) fn exercise() { crate::engine(); }\n",
    );

    rebuild(root.path()).expect("rebuild");
    let graph = edges(root.path());
    let test = "rust:tool::tests::test_uses_setup";
    let setup = "rust:tool::tests::setup";
    let nested = "rust:tool::tests::nested::exercise";
    let engine = "rust:tool::engine";

    assert!(has(&graph, "rust_test_helper", &[setup]));
    assert!(has(&graph, "rust_test_helper", &[nested]));
    assert!(!has(&graph, "defines_fn", &["src/tests.rs", setup]));
    assert!(!has(&graph, "defines_fn", &["src/tests/nested.rs", nested]));
    assert!(has(&graph, "tested_by", &[engine, nested]));
    assert!(has(&graph, "calls", &[test, setup]));
    assert!(has(&graph, "calls", &[setup, nested]));
    assert!(
        reached(&graph, test).contains(engine),
        "calls={:?}; tested_by={:?}; module targets={:?}",
        graph
            .iter()
            .filter(|edge| edge.p == "calls")
            .map(|edge| &edge.a)
            .collect::<Vec<_>>(),
        graph
            .iter()
            .filter(|edge| edge.p == "tested_by")
            .map(|edge| &edge.a)
            .collect::<Vec<_>>(),
        graph
            .iter()
            .filter(|edge| edge.p == "rust_module_target")
            .map(|edge| &edge.a)
            .collect::<Vec<_>>(),
    );
    assert!(!reached(&graph, setup).contains(engine));
    assert!(
        !graph
            .iter()
            .any(|edge| edge.p == "no_direct_test" && edge.a == [setup])
    );
}

#[test]
fn a_binary_local_module_call_is_rejected_when_a_library_defines_the_same_id() {
    let root = fixture();
    write(
        root.path(),
        "src/main.rs",
        "mod cli;\nfn main() { cli::run(); }\n",
    );
    write(
        root.path(),
        "src/cli.rs",
        "pub fn run() {}\npub struct Service;\nimpl Service { pub fn run(&self) {} }\nmod nested;\n",
    );
    write(root.path(), "src/cli/nested.rs", "pub fn run() {}\n");
    write(
        root.path(),
        "src/lib.rs",
        "pub mod cli { pub fn run() {} }\n",
    );

    rebuild(root.path()).expect("rebuild");
    let graph = edges(root.path());
    assert!(!graph.iter().any(|edge| {
        edge.p == "calls"
            && edge
                .a
                .first()
                .is_some_and(|id| id == "rust:tool#bin:tool::main")
    }));
}

#[test]
fn binary_cli_call_chain_keeps_the_package_module_namespace() {
    let root = fixture();
    write(
        root.path(),
        "src/main.rs",
        "mod cli;\nfn main() { cli::run(); }\n",
    );
    write(
        root.path(),
        "src/cli/mod.rs",
        "mod coverage;\npub fn run() { coverage::handle_coverage(); }\n",
    );
    write(
        root.path(),
        "src/cli/coverage.rs",
        "pub fn handle_coverage() {}\n",
    );

    rebuild(root.path()).expect("rebuild");
    let graph = edges(root.path());
    let main = "rust:tool#bin:tool::main";
    let run = "rust:tool::cli::run";
    let handle = "rust:tool::cli::coverage::handle_coverage";
    assert!(has(&graph, "calls", &[main, run]));
    assert!(has(&graph, "calls", &[run, handle]));
    assert!(has(&graph, "bin_reaches", &[main, handle]));
}

#[test]
fn a_same_named_binary_file_without_a_module_declaration_is_not_a_call_target() {
    let root = fixture();
    write(root.path(), "src/main.rs", "fn main() { cli::run(); }\n");
    write(root.path(), "src/cli.rs", "pub fn run() {}\n");

    rebuild(root.path()).expect("rebuild");
    let graph = edges(root.path());
    assert!(!graph.iter().any(|edge| {
        edge.p == "calls"
            && edge
                .a
                .first()
                .is_some_and(|id| id == "rust:tool#bin:tool::main")
    }));
}

#[test]
fn a_cfg_that_is_not_definitely_test_only_does_not_reclassify_its_external_module() {
    let root = fixture();
    write(
        root.path(),
        "src/lib.rs",
        "#[cfg(any(test, feature = \"diagnostics\"))]\nmod support;\n",
    );
    write(root.path(), "src/support.rs", "pub fn helper() {}\n");

    rebuild(root.path()).expect("rebuild");
    let graph = edges(root.path());
    assert!(has(&graph, "file_type", &["src/support.rs", "production"]));
    assert!(!graph.iter().any(|edge| edge.p == "rust_test_helper"));
}

#[test]
fn removing_an_external_test_gate_reclassifies_incrementally_like_a_rebuild() {
    let incremental = fixture();
    let rebuilt = fixture();
    for root in [incremental.path(), rebuilt.path()] {
        write(
            root,
            "src/lib.rs",
            "pub fn engine() {}\n#[cfg(test)]\n#[allow(dead_code)]\nmod tests;\n",
        );
        write(
            root,
            "src/tests.rs",
            "#[test]\nfn test_calls_helper() { helper(); }\nfn helper() { crate::engine(); }\n",
        );
        rebuild(root).expect("initial rebuild");
        let graph = edges(root);
        assert!(
            graph.iter().any(|edge| {
                edge.p == "rust_test_helper" && edge.a == ["rust:tool::tests::helper"]
            }),
            "cfg(test) must survive an intervening module attribute"
        );
    }

    let updated = "pub fn engine() {}\n";
    write(incremental.path(), "src/lib.rs", updated);
    on_save(incremental.path(), "src/lib.rs", updated).expect("incremental save");
    write(rebuilt.path(), "src/lib.rs", updated);
    rebuild(rebuilt.path()).expect("clean rebuild");

    assert_eq!(
        edge_set(&edges(incremental.path())),
        edge_set(&edges(rebuilt.path()))
    );
    assert!(
        !edges(incremental.path())
            .iter()
            .any(|edge| edge.p == "rust_test_helper"),
        "the removed parent declaration must retract inherited test-only classification"
    );
}

fn edge_set(graph: &[Edge]) -> BTreeSet<(String, Vec<String>, String, bool)> {
    graph
        .iter()
        .map(|edge| (edge.p.clone(), edge.a.clone(), edge.src.clone(), edge.d))
        .collect()
}

#[test]
fn a_binary_module_call_does_not_guess_a_nested_or_method_leaf() {
    let root = fixture();
    write(
        root.path(),
        "src/main.rs",
        "mod cli;\nfn main() { cli::run(); }\n",
    );
    write(
        root.path(),
        "src/cli.rs",
        "pub struct Service;\nimpl Service { pub fn run(&self) {} }\nmod nested;\n",
    );
    write(root.path(), "src/cli/nested.rs", "pub fn run() {}\n");

    rebuild(root.path()).expect("rebuild");
    let graph = edges(root.path());
    assert!(!graph.iter().any(|edge| {
        edge.p == "calls"
            && edge
                .a
                .first()
                .is_some_and(|id| id == "rust:tool#bin:tool::main")
            && edge.a.get(1).is_some_and(|id| id.ends_with("::run"))
    }));
}

#[test]
fn an_unresolved_explicit_path_does_not_fall_back_to_a_default_file() {
    let root = fixture();
    write(
        root.path(),
        "src/main.rs",
        "#[path = \"missing.rs\"]\nmod cli;\nfn main() { cli::run(); }\n",
    );
    write(root.path(), "src/cli.rs", "pub fn run() {}\n");

    rebuild(root.path()).expect("rebuild");
    let graph = edges(root.path());
    assert!(!graph.iter().any(|edge| {
        edge.p == "calls"
            && edge
                .a
                .first()
                .is_some_and(|id| id == "rust:tool#bin:tool::main")
            && edge.a.get(1).is_some_and(|id| id.ends_with("::run"))
    }));
}

#[test]
fn cfg_gated_helpers_are_not_test_entries_and_real_tests_reach_lexical_helpers() {
    let root = fixture();
    write(
        root.path(),
        "src/lib.rs",
        "pub fn through() -> u32 { Some(1).expect(\"a\") }\n\
         pub fn orphan_target() -> u32 { Some(2).expect(\"b\") }\n\
         pub fn via_named() -> u32 { Some(3).expect(\"c\") }\n\
         pub fn via_qualified() -> u32 { Some(4).expect(\"d\") }\n\
         pub fn shadowed() -> u32 { Some(5).expect(\"e\") }\n\
         #[cfg(test)] fn orphan() -> u32 { orphan_target() }\n\
         #[cfg(test)] fn helper_fn() -> u32 { through() }\n\
         #[cfg(test)] mod checks {\n\
             fn shadowed() -> u32 { super::via_named() }\n\
             fn bridge() -> u32 { super::via_qualified() }\n\
             #[test] fn test_qualified() { assert_eq!(self::bridge(), 4); }\n\
             #[test] fn test_named() { assert_eq!(shadowed(), 3); }\n\
             #[test] fn test_parent() { assert_eq!(super::helper_fn(), 1); }\
         }\n",
    );

    rebuild(root.path()).expect("rebuild");
    let graph = edges(root.path());
    let helpers = graph
        .iter()
        .filter(|edge| edge.p == "rust_test_helper")
        .filter_map(|edge| edge.a.first().cloned())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        helpers,
        BTreeSet::from([
            "rust:tool::orphan".to_string(),
            "rust:tool::helper_fn".to_string(),
            "rust:tool::checks::shadowed".to_string(),
            "rust:tool::checks::bridge".to_string(),
        ])
    );

    let tests = graph
        .iter()
        .filter(|edge| edge.p == "defines_test")
        .filter_map(|edge| edge.a.get(1).cloned())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        tests,
        BTreeSet::from([
            "rust:tool::checks::test_qualified".to_string(),
            "rust:tool::checks::test_named".to_string(),
            "rust:tool::checks::test_parent".to_string(),
        ])
    );

    let reaches = graph
        .iter()
        .filter(|edge| edge.p == "test_reaches")
        .map(|edge| (edge.a[0].clone(), edge.a[1].clone()))
        .collect::<BTreeSet<_>>();
    assert_eq!(
        reaches,
        BTreeSet::from([
            (
                "rust:tool::checks::test_qualified".to_string(),
                "rust:tool::checks::bridge".to_string(),
            ),
            (
                "rust:tool::checks::test_qualified".to_string(),
                "rust:tool::via_qualified".to_string(),
            ),
            (
                "rust:tool::checks::test_named".to_string(),
                "rust:tool::checks::shadowed".to_string(),
            ),
            (
                "rust:tool::checks::test_named".to_string(),
                "rust:tool::via_named".to_string(),
            ),
            (
                "rust:tool::checks::test_parent".to_string(),
                "rust:tool::helper_fn".to_string(),
            ),
            (
                "rust:tool::checks::test_parent".to_string(),
                "rust:tool::through".to_string(),
            ),
        ])
    );

    for (caller, helper) in [
        (
            "rust:tool::checks::test_qualified",
            "rust:tool::checks::bridge",
        ),
        (
            "rust:tool::checks::test_named",
            "rust:tool::checks::shadowed",
        ),
        ("rust:tool::checks::test_parent", "rust:tool::helper_fn"),
    ] {
        assert!(has(&graph, "calls", &[caller, helper]));
    }
    for (callee, helper) in [
        ("rust:tool::orphan_target", "rust:tool::orphan"),
        ("rust:tool::through", "rust:tool::helper_fn"),
        ("rust:tool::via_named", "rust:tool::checks::shadowed"),
        ("rust:tool::via_qualified", "rust:tool::checks::bridge"),
    ] {
        assert!(has(&graph, "tested_by", &[callee, helper]));
    }
    assert!(
        graph
            .iter()
            .any(|edge| { edge.p == "no_direct_test" && edge.a == ["rust:tool::shadowed"] })
    );
}

#[test]
fn adding_nested_external_child_under_inline_test_module_rebuilds_incrementally() {
    let incremental = fixture();
    let rebuilt = fixture();
    for root in [incremental.path(), rebuilt.path()] {
        write(
            root,
            "src/lib.rs",
            "pub fn engine() {}\n#[cfg(test)] mod checks {}\n",
        );
        write(
            root,
            "src/checks/inner.rs",
            "pub(super) fn helper() { crate::engine(); }\n",
        );
        rebuild(root).expect("initial rebuild");
    }

    let updated = "pub fn engine() {}\n#[cfg(test)] mod checks { mod inner; }\n";
    write(incremental.path(), "src/lib.rs", updated);
    on_save(incremental.path(), "src/lib.rs", updated).expect("incremental save");
    write(rebuilt.path(), "src/lib.rs", updated);
    rebuild(rebuilt.path()).expect("clean rebuild");

    let incremental_graph = edges(incremental.path());
    assert_eq!(
        edge_set(&incremental_graph),
        edge_set(&edges(rebuilt.path()))
    );
    let helper = "rust:tool::checks::inner::helper";
    assert!(has(&incremental_graph, "rust_test_helper", &[helper]));
    assert!(!has(
        &incremental_graph,
        "defines_fn",
        &["src/checks/inner.rs", helper]
    ));
}

#[test]
fn adding_a_late_external_test_module_matches_a_clean_rebuild() {
    let incremental = fixture();
    let rebuilt = fixture();
    let initial = "pub fn engine() {}\n#[cfg(test)] mod checks;\n";
    for root in [incremental.path(), rebuilt.path()] {
        write(root, "src/lib.rs", initial);
        rebuild(root).expect("initial rebuild without the module file");
    }

    let module = "fn helper() { crate::engine(); }\n";
    write(incremental.path(), "src/checks.rs", module);
    on_save(incremental.path(), "src/checks.rs", module).expect("save newly created module");
    write(rebuilt.path(), "src/checks.rs", module);
    rebuild(rebuilt.path()).expect("clean rebuild with the module file");

    let incremental_graph = edges(incremental.path());
    assert_eq!(
        edge_set(&incremental_graph),
        edge_set(&edges(rebuilt.path()))
    );
    assert!(has(
        &incremental_graph,
        "rust_test_helper",
        &["rust:tool::checks::helper"]
    ));
}

#[test]
fn path_attribute_is_found_before_a_later_cfg_attribute() {
    let root = fixture();
    write(
        root.path(),
        "src/lib.rs",
        "pub fn engine() {}\n#[path = \"actual.rs\"]\n// The path attribute may be separated from cfg by a comment.\n#[cfg(test)]\nmod checks;\n",
    );
    write(
        root.path(),
        "src/actual.rs",
        "pub(super) fn helper() { crate::engine(); }\n",
    );
    write(
        root.path(),
        "src/checks.rs",
        "pub(super) fn decoy() { crate::engine(); }\n",
    );

    rebuild(root.path()).expect("rebuild");
    let graph = edges(root.path());
    assert!(has(
        &graph,
        "rust_module_target",
        &["src/lib.rs", "rust:tool", "checks", "src/actual.rs"]
    ));
    assert!(has(
        &graph,
        "rust_test_helper",
        &["rust:tool::checks::helper"]
    ));
    assert!(!has(
        &graph,
        "rust_test_helper",
        &["rust:tool::checks::decoy"]
    ));
}

#[test]
fn inner_cfg_file_root_propagates_to_external_child_and_real_test_calls() {
    let root = fixture();
    write(
        root.path(),
        "src/lib.rs",
        "pub fn engine() {}\n#[path = \"tests.rs\"] mod tests;\npub fn sibling() {}\n",
    );
    write(
        root.path(),
        "src/tests.rs",
        "#![cfg(test)]\nmod nested;\n#[test] fn actual() { nested::helper(); }\n",
    );
    write(
        root.path(),
        "src/tests/nested.rs",
        "pub(super) fn helper() { crate::engine(); }\n",
    );

    rebuild(root.path()).expect("rebuild");
    let graph = edges(root.path());
    let test = "rust:tool::tests::actual";
    let helper = "rust:tool::tests::nested::helper";
    assert!(has(
        &graph,
        "defines_fn",
        &["src/lib.rs", "rust:tool::sibling"]
    ));
    assert!(has(
        &graph,
        "rust_module_target",
        &[
            "src/tests.rs",
            "rust:tool::tests",
            "nested",
            "src/tests/nested.rs"
        ]
    ));
    assert!(has(&graph, "rust_test_helper", &[helper]));
    assert!(!has(&graph, "defines_fn", &["src/nested.rs", helper]));
    assert!(has(&graph, "defines_test", &["src/tests.rs", test]));
    assert!(has(&graph, "calls", &[test, helper]));
    assert!(reached(&graph, test).contains("rust:tool::engine"));
}

#[test]
fn changing_inner_external_module_gate_incrementally_matches_clean_rebuild() {
    let incremental = fixture();
    let rebuilt = fixture();
    for root in [incremental.path(), rebuilt.path()] {
        write(
            root,
            "src/lib.rs",
            "pub fn engine() {}\nmod tests;\npub fn sibling() {}\n",
        );
        write(
            root,
            "src/tests.rs",
            "#![cfg(test)]\nmod nested;\n#[test] fn actual() { nested::helper(); }\n",
        );
        write(
            root,
            "src/tests/nested.rs",
            "fn helper() { crate::engine(); }\n",
        );
        rebuild(root).expect("initial rebuild");
    }
    let tests = "mod nested;\n#[test] fn actual() { nested::helper(); }\n";
    write(incremental.path(), "src/tests.rs", tests);
    on_save(incremental.path(), "src/tests.rs", tests).expect("remove inner test gate");
    write(rebuilt.path(), "src/tests.rs", tests);
    rebuild(rebuilt.path()).expect("clean rebuild after gate removal");
    assert_eq!(
        edge_set(&edges(incremental.path())),
        edge_set(&edges(rebuilt.path()))
    );
    assert!(has(
        &edges(incremental.path()),
        "defines_fn",
        &["src/tests/nested.rs", "rust:tool::tests::nested::helper"]
    ));
    assert!(
        !edges(incremental.path())
            .iter()
            .any(|edge| edge.p == "rust_test_helper"
                && edge.a == ["rust:tool::tests::nested::helper"])
    );
}

#[test]
fn body_only_module_owner_save_does_not_rebuild_unnotified_child_and_keeps_owner_rows() {
    let root = fixture();
    write(
        root.path(),
        "src/lib.rs",
        "pub fn engine() {}\nmod child;\n",
    );
    write(
        root.path(),
        "src/child.rs",
        "pub fn old_target() {}\npub fn new_target() {}\npub fn stable() { old_target(); }\n",
    );
    rebuild(root.path()).expect("initial rebuild");

    let stale_child =
        "pub fn old_target() {}\npub fn new_target() {}\npub fn stable() { new_target(); }\n";
    write(root.path(), "src/child.rs", stale_child);
    let owner = "pub fn engine() { let _value = 1; }\nmod child;\n";
    write(root.path(), "src/lib.rs", owner);
    on_save(root.path(), "src/lib.rs", owner).expect("body-only owner save");

    let graph = edges(root.path());
    let stable = "rust:tool::child::stable";
    assert!(
        has(&graph, "calls", &[stable, "rust:tool::child::old_target"]),
        "incremental path preserves the prior unnotified child rows"
    );
    assert!(
        !has(&graph, "calls", &[stable, "rust:tool::child::new_target"]),
        "a full rebuild would expose the direct child edit"
    );
    assert!(has(
        &graph,
        "includes_file",
        &["src/lib.rs", "src/child.rs"]
    ));
    assert!(has(
        &graph,
        "rust_module_target",
        &["src/lib.rs", "rust:tool", "child", "src/child.rs"]
    ));
}

#[test]
fn markerless_format_27_context_rebuilds_before_incremental_owner_save() {
    let root = fixture();
    write(
        root.path(),
        "src/lib.rs",
        "mod child;\npub fn engine() {}\n",
    );
    write(
        root.path(),
        "src/child.rs",
        "pub fn old_target() {}\npub fn new_target() {}\npub fn stable() { old_target(); }\n",
    );
    rebuild(root.path()).expect("initial rebuild");

    let index_path = root.path().join(super::INDEX_REL_PATH);
    let index_text = std::fs::read_to_string(&index_path).expect("read graph index");
    let marker = format!(" {}", super::RUST_MODULE_CONTEXT_INDEX_KEY);
    let markerless = index_text
        .lines()
        .filter(|line| !line.ends_with(&marker))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&index_path, format!("{markerless}\n")).expect("remove durable context marker");

    let child =
        "pub fn old_target() {}\npub fn new_target() {}\npub fn stable() { new_target(); }\n";
    write(root.path(), "src/child.rs", child);
    let owner = "mod child;\npub fn engine() { let _value = 1; }\n";
    write(root.path(), "src/lib.rs", owner);
    on_save(root.path(), "src/lib.rs", owner).expect("owner save with markerless index");

    let graph = edges(root.path());
    assert!(has(
        &graph,
        "calls",
        &["rust:tool::child::stable", "rust:tool::child::new_target"]
    ));
    assert!(has(
        &graph,
        "rust_module_target",
        &["src/lib.rs", "rust:tool", "child", "src/child.rs"]
    ));
    assert!(
        crate::sync::load_index(&index_path)
            .expect("rebuilt index")
            .entries
            .contains_key(super::RUST_MODULE_CONTEXT_INDEX_KEY)
    );
}

#[test]
fn non_rust_body_save_remains_incremental_with_an_unnotified_sibling() {
    let root = fixture();
    let before = "def old_target():\n    return 1\ndef new_target():\n    return 2\ndef stable():\n    return old_target()\n";
    write(root.path(), "src/other.py", before);
    write(
        root.path(),
        "src/edited.py",
        "def changed():\n    return 0\n",
    );
    rebuild(root.path()).expect("initial rebuild");
    let previous = edges(root.path())
        .into_iter()
        .filter(|edge| edge.src == "src/other.py")
        .map(|edge| (edge.p, edge.a, edge.src, edge.d))
        .collect::<BTreeSet<_>>();

    let after = "def old_target():\n    return 1\ndef new_target():\n    return 2\ndef stable():\n    return new_target()\n";
    write(root.path(), "src/other.py", after);
    let edited = "def changed():\n    return 1\n";
    write(root.path(), "src/edited.py", edited);
    on_save(root.path(), "src/edited.py", edited).expect("ordinary Python save");

    let current = edges(root.path())
        .into_iter()
        .filter(|edge| edge.src == "src/other.py")
        .map(|edge| (edge.p, edge.a, edge.src, edge.d))
        .collect::<BTreeSet<_>>();
    assert_eq!(
        previous, current,
        "non-Rust save must not broaden the incremental parse scope"
    );
}
