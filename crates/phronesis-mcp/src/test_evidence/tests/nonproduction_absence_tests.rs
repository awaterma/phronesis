use std::fs;

use tempfile::TempDir;

use super::super::production_without_test;

#[test]
fn explicit_build_and_example_files_are_not_production_absence_targets() {
    let root = TempDir::new().expect("fixture tempdir");
    fs::create_dir_all(root.path().join("examples")).expect("examples directory");
    fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"nonprod_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n\n[[example]]\nname = \"try_me\"\npath = \"examples/try_me.rs\"\n",
    )
    .expect("manifest");
    fs::write(
        root.path().join("build.rs"),
        "fn build_only() {}\nfn main() { build_only(); }\n",
    )
    .expect("build script");
    fs::write(
        root.path().join("examples/try_me.rs"),
        "fn example_only() {}\nfn main() { example_only(); }\n",
    )
    .expect("example");
    crate::graph::sync::rebuild(root.path()).expect("graph");
    let edges = crate::graph::store::load(&crate::graph::store::graph_path(root.path()))
        .expect("graph edges");
    assert!(
        edges
            .iter()
            .any(|edge| { edge.p == "file_type" && edge.a == ["build.rs", "build"] }),
        "fixture must classify the build script explicitly"
    );
    assert!(
        edges
            .iter()
            .any(|edge| { edge.p == "file_type" && edge.a == ["examples/try_me.rs", "example"] }),
        "fixture must classify the example explicitly"
    );
    assert!(
        !edges
            .iter()
            .any(|edge| edge.p == "file_type"
                && edge.a.get(1).is_some_and(|kind| kind == "production")),
        "fixture must contain no production file"
    );

    assert!(
        production_without_test(root.path()).is_empty(),
        "only explicitly production-classified functions may become absence findings"
    );
}
