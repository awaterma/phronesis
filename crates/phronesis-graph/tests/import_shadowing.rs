//! A Rust call can refer to a different value than an import with the same name.
use phronesis_graph::{store, sync};
use std::collections::BTreeSet;
use std::fs;

fn directly_tested(lib: &str, test: &str) -> BTreeSet<String> {
    let project = tempfile::tempdir().expect("fixture");
    let root = project.path();
    fs::create_dir(root.join("src")).expect("src");
    fs::create_dir(root.join("tests")).expect("tests");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"shadow\"\nversion=\"0.1.0\"\nedition=\"2024\"\n",
    )
    .expect("manifest");
    fs::write(root.join("src/lib.rs"), lib).expect("library");
    fs::write(root.join("tests/public.rs"), test).expect("test");
    sync::rebuild(root).expect("rebuild");
    store::load(&store::graph_path(root))
        .expect("load graph")
        .into_iter()
        .filter(|edge| edge.p == "tested_by" && edge.a[1] == "rust:shadow#test:public::exercise")
        .map(|edge| edge.a[0].clone())
        .collect()
}

#[test]
fn a_local_closure_shadows_an_imported_function() {
    let targets = directly_tested(
        "pub fn risk(x: Option<u8>) -> u8 { x.expect(\"missing\") }
         pub fn marker() -> u8 { 9 }",
        "use shadow::risk as verify;
         #[test] fn exercise() {
             let _saved: fn(Option<u8>) -> u8 = verify;
             let verify = |x: Option<u8>| x.unwrap_or_default();
             assert_eq!(verify(None), 0);
             assert_eq!(shadow::marker(), 9);
         }",
    );
    assert_eq!(targets, BTreeSet::from(["rust:shadow::marker".into()]));
}

#[test]
fn a_local_module_alias_cannot_redirect_an_earlier_import() {
    let targets = directly_tested(
        "pub mod real { pub fn run(x: Option<u8>) -> u8 { x.expect(\"missing\") } }
         pub mod decoy {
             pub fn run(_: Option<u8>) -> u8 { panic!(\"wrong target\") }
             pub fn marker() -> u8 { 9 }
         }",
        "use shadow::real as api;
         use api::run as check;
         #[test] fn exercise() {
             use shadow::decoy as api;
             assert_eq!(api::marker(), 9);
             assert_eq!(check(Some(7)), 7);
         }",
    );
    assert_eq!(
        targets,
        BTreeSet::from([
            "rust:shadow::real::run".into(),
            "rust:shadow::decoy::marker".into()
        ])
    );
}

#[test]
fn each_link_in_an_import_chain_uses_its_own_scope() {
    let targets = directly_tested(
        "pub mod real { pub mod api { pub fn run() {} } }
         pub mod decoy { pub mod api { pub fn run() {} } }",
        "use shadow::real as root;
         use root::api as service;
         #[test] fn exercise() {
             use shadow::decoy as root;
             use service::run as check;
             check();
             root::api::run();
         }",
    );
    assert_eq!(
        targets,
        BTreeSet::from([
            "rust:shadow::real::api::run".into(),
            "rust:shadow::decoy::api::run".into(),
        ])
    );
}

#[test]
fn a_nested_use_takes_precedence_over_an_outer_value_only_in_its_block() {
    let targets = directly_tested(
        "pub fn outer() -> u8 { 1 } pub fn inner() -> u8 { 2 }",
        "use shadow::outer as pick;
         #[test] fn exercise() {
             let pick = || 3;
             { use shadow::inner as pick; assert_eq!(pick(), 2); }
             let result = pick();
             assert_eq!(result, 3);
         }",
    );
    assert_eq!(targets, BTreeSet::from(["rust:shadow::inner".into()]));
}

#[test]
fn a_conditional_module_alias_cannot_establish_a_unique_target() {
    let targets = directly_tested(
        "pub mod a { pub fn run() {} }
         pub mod b { pub fn run() {} }
         pub fn marker() {}",
        "#[cfg(unix)] use shadow::a as api;
         #[cfg(not(unix))] use shadow::b as api;
         use api::run as check;
         #[test] fn exercise() { check(); shadow::marker(); }",
    );
    // The static graph has no target configuration to choose a branch.
    assert_eq!(targets, BTreeSet::from(["rust:shadow::marker".into()]));
}

#[test]
fn a_conflicting_function_alias_cannot_fall_back_to_a_same_named_function() {
    let targets = directly_tested(
        "pub mod a {
             pub fn run() -> bool { true }
             pub fn check() -> bool { panic!(\"unrelated\") }
         }
         pub mod b { pub fn run() -> bool { true } }
         pub fn marker() {}",
        "#[cfg(unix)] use shadow::a::run as check;
         #[cfg(not(unix))] use shadow::b::run as check;
         #[test] fn exercise() { assert!(check()); shadow::marker(); }",
    );
    assert_eq!(targets, BTreeSet::from(["rust:shadow::marker".into()]));
}
