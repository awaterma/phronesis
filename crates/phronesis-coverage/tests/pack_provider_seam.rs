//! The `PackSelectionProvider` seam: what selection and region mapping ask of
//! language packs, supplied here by a fake instead of a real pack registry.

use std::path::Path;
use std::process::Command;

use anyhow::Result;
#[cfg(feature = "go-grammar")]
use phronesis_coverage::region_map::{changed_regions_in, changed_regions_in_with_provider};
use phronesis_coverage::select::{
    FileDiff, NoopPackSelectionProvider, PackChangedSymbol, PackSelectionProvider,
    PackSelectionSnapshot, select, select_with_provider,
};
use phronesis_graph::model::Edge;
use phronesis_graph::{NoopPackGraphProvider, PackGraphProvider};

struct FakePacks;

impl PackSelectionProvider for FakePacks {
    fn load<'a>(&'a self, _root: &Path) -> Result<Box<dyn PackSelectionSnapshot + 'a>> {
        Ok(Box::new(FakeSnapshot))
    }

    fn graph_provider(&self) -> &dyn PackGraphProvider {
        &NoopPackGraphProvider
    }

    fn render_test_command(&self, _: &str, _: &str, _: &[String]) -> Option<String> {
        Some("fake".into())
    }
}

struct FakeSnapshot;

impl PackSelectionSnapshot for FakeSnapshot {
    fn owns_path(&self, path: &str) -> bool {
        path.ends_with(".fake")
    }

    fn changed_pack_symbols(&self, _: &Path, _: &[FileDiff]) -> Result<Vec<PackChangedSymbol>> {
        Ok(Vec::new())
    }

    fn graph_records(&self, _: &Path, _: &str, _: &str) -> Result<Option<Vec<Edge>>> {
        Ok(None)
    }
}

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn repo_with_edited_pack_source() -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("root");
    std::fs::write(root.path().join("a.fake"), "one\n").expect("write");
    git(root.path(), &["init", "-q"]);
    git(root.path(), &["add", "a.fake"]);
    git(root.path(), &["commit", "-qm", "init"]);
    std::fs::write(root.path().join("a.fake"), "two\n").expect("edit");
    root
}

#[test]
fn provider_owned_sources_are_reported_as_dynamic_unsupported() {
    let root = repo_with_edited_pack_source();
    let selection = select_with_provider(root.path(), None, &FakePacks).expect("select");
    assert_eq!(selection.dynamic_coverage_unsupported, ["a.fake"]);
    assert!(selection.change.starts_with("head:") && selection.change.len() == 17);
}

#[test]
fn default_provider_knows_no_packs() {
    let root = repo_with_edited_pack_source();
    let selection = select(root.path(), Some("c1")).expect("select");
    assert!(selection.dynamic_coverage_unsupported.is_empty());
    assert!(
        NoopPackSelectionProvider
            .render_test_command(".", "go", &[])
            .is_none()
    );
}

#[cfg(feature = "go-grammar")]
#[test]
fn go_region_mapping_needs_a_provider_that_supplies_the_pack() {
    let root = tempfile::tempdir().expect("root");
    for result in [
        changed_regions_in(root.path(), "a.go", "", "package a\nfunc F() {}\n"),
        changed_regions_in_with_provider(
            root.path(),
            "a.go",
            "",
            "package a\nfunc F() {}\n",
            &FakePacks,
        ),
    ] {
        let message = result.err().expect("no go pack").to_string();
        assert!(
            message.contains("Go graph pack is not available"),
            "{message}"
        );
    }
}
