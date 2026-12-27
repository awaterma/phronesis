use super::{Freshness, check_freshness, index_path, load_index, on_save, rebuild};
use crate::model::Edge;
use crate::store;
use std::collections::BTreeSet;
use std::path::Path;
use tempfile::TempDir;

const MANIFEST: &str = "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

fn fixture() -> TempDir {
    let root = TempDir::new().expect("tempdir");
    write(root.path(), "Cargo.toml", MANIFEST);
    root
}

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(path, body).expect("write");
}

fn edges(root: &Path) -> Vec<Edge> {
    store::load(&store::graph_path(root)).expect("load graph")
}

fn edge_set(root: &Path) -> BTreeSet<(String, Vec<String>, String, bool)> {
    edges(root)
        .into_iter()
        .map(|edge| (edge.p, edge.a, edge.src, edge.d))
        .collect()
}

fn has(root: &Path, relation: &str, args: &[&str]) -> bool {
    edges(root)
        .iter()
        .any(|edge| edge.p == relation && edge.a == args)
}

fn freshness(root: &Path) -> Freshness {
    let index = load_index(&index_path(root)).expect("load index");
    check_freshness(root, &index)
}

#[test]
fn buffered_root_test_owner_matches_clean_rebuild_after_disk_catches_up() {
    let buffered = fixture();
    let clean = fixture();
    let child = "fn helper() { crate::engine(); }\n#[test] fn actual() { helper(); }\n";
    for root in [buffered.path(), clean.path()] {
        write(root, "src/child.rs", child);
        rebuild(root).expect("initial graph without lib.rs");
    }

    let owner = "pub fn engine() {}\n#[cfg(test)] mod child;\n";
    on_save(buffered.path(), "src/lib.rs", owner).expect("buffered owner save");
    assert!(matches!(freshness(buffered.path()), Freshness::Stale(_)));
    write(buffered.path(), "src/lib.rs", owner);
    write(clean.path(), "src/lib.rs", owner);
    rebuild(clean.path()).expect("clean rebuild after owner lands on disk");

    assert_eq!(freshness(buffered.path()), Freshness::Fresh);
    assert_eq!(freshness(clean.path()), Freshness::Fresh);
    assert_eq!(edge_set(buffered.path()), edge_set(clean.path()));
    let helper = "rust:tool::child::helper";
    let actual = "rust:tool::child::actual";
    assert!(has(
        buffered.path(),
        "rust_module_target",
        &["src/lib.rs", "rust:tool", "child", "src/child.rs"]
    ));
    assert!(has(buffered.path(), "rust_test_helper", &[helper]));
    assert!(!has(
        buffered.path(),
        "defines_fn",
        &["src/child.rs", helper]
    ));
    assert!(has(
        buffered.path(),
        "defines_test",
        &["src/child.rs", actual]
    ));
    assert!(has(buffered.path(), "calls", &[actual, helper]));
}

fn assert_buffered_owner_transition(before: &str, after: &str, test_only: bool) {
    let buffered = fixture();
    let clean = fixture();
    let child = "fn helper() { crate::engine(); }\n#[test] fn actual() { helper(); }\n";
    for root in [buffered.path(), clean.path()] {
        write(root, "src/lib.rs", before);
        write(root, "src/child.rs", child);
        rebuild(root).expect("initial rebuild");
    }

    on_save(buffered.path(), "src/lib.rs", after).expect("buffered owner replacement");
    write(buffered.path(), "src/lib.rs", after);
    write(clean.path(), "src/lib.rs", after);
    rebuild(clean.path()).expect("clean rebuild after owner replacement");

    assert_eq!(freshness(buffered.path()), Freshness::Fresh);
    assert_eq!(freshness(clean.path()), Freshness::Fresh);
    assert_eq!(edge_set(buffered.path()), edge_set(clean.path()));
    let helper = "rust:tool::child::helper";
    assert_eq!(
        has(buffered.path(), "rust_test_helper", &[helper]),
        test_only
    );
    assert_eq!(
        has(buffered.path(), "defines_fn", &["src/child.rs", helper]),
        !test_only
    );
}

#[test]
fn buffered_existing_owner_test_gate_changes_both_directions_match_rebuild() {
    assert_buffered_owner_transition(
        "pub fn engine() {}\nmod child;\n",
        "pub fn engine() {}\n#[cfg(test)] mod child;\n",
        true,
    );
    assert_buffered_owner_transition(
        "pub fn engine() {}\n#[cfg(test)] mod child;\n",
        "pub fn engine() {}\nmod child;\n",
        false,
    );
}

#[test]
fn buffered_body_only_owner_save_preserves_unnotified_child_incrementality() {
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

    write(
        root.path(),
        "src/child.rs",
        "pub fn old_target() {}\npub fn new_target() {}\npub fn stable() { new_target(); }\n",
    );
    let owner = "pub fn engine() { let _value = 1; }\nmod child;\n";
    on_save(root.path(), "src/lib.rs", owner).expect("buffered body-only owner save");
    write(root.path(), "src/lib.rs", owner);

    let stable = "rust:tool::child::stable";
    assert!(has(
        root.path(),
        "calls",
        &[stable, "rust:tool::child::old_target"]
    ));
    assert!(!has(
        root.path(),
        "calls",
        &[stable, "rust:tool::child::new_target"]
    ));
    assert_eq!(
        freshness(root.path()),
        Freshness::Stale(vec!["src/child.rs".into()])
    );
}

#[test]
fn ignored_existing_owner_cannot_reclassify_a_tracked_child() {
    let root = fixture();
    write(root.path(), ".ignore", "src/lib.rs\n");
    write(
        root.path(),
        "src/lib.rs",
        "pub fn engine() {}\nmod child;\n",
    );
    write(
        root.path(),
        "src/child.rs",
        "fn helper() { crate::engine(); }\n#[test] fn actual() { helper(); }\n",
    );
    rebuild(root.path()).expect("initial graph respects ignore rules");
    let expected_edges = edge_set(root.path());

    let owner = "pub fn engine() {}\n#[cfg(test)] mod child;\n";
    on_save(root.path(), "src/lib.rs", owner).expect("save ignored owner buffer");
    write(root.path(), "src/lib.rs", owner);

    assert_eq!(freshness(root.path()), Freshness::Fresh);
    assert_eq!(edge_set(root.path()), expected_edges);
    assert!(!has(
        root.path(),
        "rust_test_helper",
        &["rust:tool::child::helper"]
    ));
    assert!(has(
        root.path(),
        "defines_fn",
        &["src/child.rs", "rust:tool::child::helper"]
    ));
}

#[test]
fn buffered_owner_removal_of_missing_child_matches_clean_rebuild() {
    let root = fixture();
    let clean = fixture();
    let owner_before = "pub fn engine() {}\nmod child;\n";
    let child = "fn helper() { crate::engine(); }\n#[test] fn actual() { helper(); }\n";
    for project in [root.path(), clean.path()] {
        write(project, "src/lib.rs", owner_before);
        write(project, "src/child.rs", child);
        rebuild(project).expect("initial rebuild");
    }

    std::fs::remove_file(root.path().join("src/child.rs")).expect("delete child");
    std::fs::remove_file(clean.path().join("src/child.rs")).expect("delete clean child");
    let owner_after = "pub fn engine() {}\n";
    on_save(root.path(), "src/lib.rs", owner_after).expect("buffered owner deletion");
    write(root.path(), "src/lib.rs", owner_after);
    write(clean.path(), "src/lib.rs", owner_after);
    rebuild(clean.path()).expect("clean rebuild after owner update");

    assert_eq!(freshness(root.path()), Freshness::Fresh);
    assert_eq!(edge_set(root.path()), edge_set(clean.path()));
    assert!(!has(
        root.path(),
        "rust_module_target",
        &["src/lib.rs", "rust:tool", "child", "src/child.rs"]
    ));
}

/// Check the editor transition before and after the write. A clean rescan of
/// the same tree must produce every edge and classification already indexed.
fn assert_first_save_matches_rebuild(root: &Path, rel: &str, body: &str, ignored: bool) {
    rebuild(root).expect("initial graph");
    let before = edge_set(root);
    on_save(root, rel, body).expect("buffered save");
    assert!(!root.join(rel).exists(), "the graph must not write sources");
    let buffered = edge_set(root);
    let context = || {
        load_index(&index_path(root)).expect("load index").entries
            [super::RUST_MODULE_CONTEXT_INDEX_KEY]
    };
    let buffered_context = context();
    if ignored {
        assert_eq!(freshness(root), Freshness::Fresh);
        assert_eq!(buffered, before);
    } else {
        assert!(matches!(freshness(root), Freshness::Stale(_)));
    }
    write(root, rel, body);
    assert_eq!(freshness(root), Freshness::Fresh);
    rebuild(root).expect("clean rebuild");
    assert_eq!(freshness(root), Freshness::Fresh);
    assert_eq!(buffered, edge_set(root));
    assert_eq!(buffered_context, context());
}

fn assert_buffered_child_owner(declaration: &str, name: &str) {
    let project = fixture();
    let root = project.path();
    write(root, "src/lib.rs", declaration);
    write(root, "src/support/leaf.rs", "fn helper() {}\n");
    assert_first_save_matches_rebuild(root, "src/support.rs", "mod leaf;\nfn middle() {}\n", false);
    assert!(has(
        root,
        "rust_module_target",
        &["src/lib.rs", "rust:tool", name, "src/support.rs"]
    ));
    assert!(has(
        root,
        "rust_test_helper",
        &[&format!("rust:tool::{name}::middle")]
    ));
    assert!(has(
        root,
        "rust_test_helper",
        &["rust:tool::support::leaf::helper"]
    ));
    assert!(!edges(root).iter().any(|edge| edge.p == "defines_fn"));
}

#[test]
fn first_save_of_child_owner_inherits_test_gate_and_propagates_it_to_leaf() {
    assert_buffered_child_owner("#[cfg(test)] mod support;\n", "support");
}

#[test]
fn first_save_of_explicit_target_uses_declared_name_and_inherits_gate() {
    assert_buffered_child_owner(
        "#[path = \"./support.rs\"] #[cfg(test)] mod renamed;\n",
        "renamed",
    );
}

#[test]
fn first_save_introducing_a_second_default_target_retracts_the_old_choice() {
    let project = fixture();
    let root = project.path();
    write(root, "src/lib.rs", "#[cfg(test)] mod support;\n");
    write(root, "src/support/mod.rs", "fn old() {}\n");
    assert_first_save_matches_rebuild(root, "src/support.rs", "fn other() {}\n", false);
    assert!(
        !edges(root)
            .iter()
            .any(|edge| edge.p == "rust_module_target")
    );
}

fn assert_ignored_missing_owner(ignore_file: &str) {
    let project = fixture();
    let root = project.path();
    if ignore_file == ".gitignore" {
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(root)
                .status()
                .expect("git init")
                .success()
        );
    }
    write(root, ignore_file, "/src/lib.rs\n");
    write(root, "src/child.rs", "fn helper() {}\n");
    assert_first_save_matches_rebuild(root, "src/lib.rs", "#[cfg(test)] mod child;\n", true);
    assert!(has(
        root,
        "defines_fn",
        &["src/child.rs", "rust:tool::child::helper"]
    ));
}

#[test]
fn first_save_of_ignored_owner_keeps_child_in_production() {
    assert_ignored_missing_owner(".ignore");
}

#[test]
fn first_save_of_gitignored_owner_keeps_child_in_production() {
    assert_ignored_missing_owner(".gitignore");
}

#[test]
fn ignored_explicit_target_leaves_no_ghost_edges_even_after_it_exists() {
    let project = fixture();
    let root = project.path();
    write(root, ".ignore", "/src/ignored.rs\n");
    write(
        root,
        "src/lib.rs",
        "#[path = \"ignored.rs\"] mod ignored;\n",
    );
    write(root, "src/ignored.rs", "fn hidden() {}\n");
    rebuild(root).expect("clean graph");
    assert!(
        !edges(root)
            .iter()
            .any(|edge| matches!(edge.p.as_str(), "includes_file" | "rust_module_target"))
    );
}

#[test]
fn safe_dot_relative_owner_save_updates_the_discovered_file() {
    let project = fixture();
    let root = project.path();
    write(root, "src/lib.rs", "mod child;\n");
    write(root, "src/child.rs", "fn helper() {}\n");
    rebuild(root).expect("initial graph");
    let body = "#[cfg(test)] mod child;\n";
    on_save(root, "./src/lib.rs", body).expect("relative save");
    assert!(matches!(freshness(root), Freshness::Stale(_)));
    write(root, "src/lib.rs", body);
    assert_eq!(freshness(root), Freshness::Fresh);
    let buffered = edge_set(root);
    rebuild(root).expect("clean graph");
    assert_eq!(buffered, edge_set(root));
    assert!(has(root, "rust_test_helper", &["rust:tool::child::helper"]));
}

#[test]
fn missing_file_discovery_respects_ignored_directories_hidden_paths_and_git_excludes() {
    let project = fixture();
    let root = project.path();
    write(root, ".ignore", "generated/\n!generated/new.rs\n");
    write(root, ".git/info/exclude", "/src/excluded.rs\n");
    for path in [
        "src/generated/new.rs",
        ".cache/new.rs",
        "src/.private.rs",
        "src/excluded.rs",
        "src/node_modules/new.rs",
    ] {
        assert_first_save_matches_rebuild(root, path, "fn ignored() {}", true);
    }
}

#[test]
fn missing_file_discovery_honors_nested_negation_and_git_repository_boundaries() {
    let project = fixture();
    let root = project.path();
    write(root, ".gitignore", "*.rs\n");
    assert_first_save_matches_rebuild(root, "src/without_git.rs", "fn visible() {}", false);
    write(root, ".git/info/exclude", "");
    write(root, ".ignore", "*.rs\n");
    write(root, "nested/.ignore", "!keep.rs\n");
    assert_first_save_matches_rebuild(root, "nested/keep.rs", "fn visible() {}", false);
    assert_first_save_matches_rebuild(root, "nested/other.rs", "fn ignored() {}", true);
}

#[test]
fn missing_explicit_target_can_create_directories_without_changing_the_choice() {
    let project = fixture();
    let root = project.path();
    write(
        root,
        "src/lib.rs",
        "#[cfg(test)] #[path = \"new/deep.rs\"] mod checks;\n",
    );
    write(root, "src/checks.rs", "fn possible() {}\n");
    assert_first_save_matches_rebuild(root, "src/new/deep.rs", "fn helper() {}", false);
    assert!(has(
        root,
        "rust_test_helper",
        &["rust:tool::checks::helper"]
    ));
    assert!(!has(
        root,
        "rust_test_helper",
        &["rust:tool::checks::possible"]
    ));
}

#[test]
fn missing_explicit_target_must_have_a_single_owner() {
    let project = fixture();
    let root = project.path();
    write(
        root,
        "src/lib.rs",
        "#[cfg(test)] #[path = \"shared.rs\"] mod tests;\n",
    );
    write(
        root,
        "src/main.rs",
        "#[path = \"shared.rs\"] mod runtime;\n",
    );
    assert_first_save_matches_rebuild(root, "src/shared.rs", "fn shared() {}", false);
    assert!(
        !edges(root)
            .iter()
            .any(|edge| matches!(edge.p.as_str(), "rust_module_target" | "rust_test_helper"))
    );
}

#[cfg(unix)]
#[test]
fn rust_buffer_cannot_create_edges_for_traversal_outside_paths_or_links() {
    let project = fixture();
    let root = project.path();
    let outside = fixture();
    let target = outside.path().join("foreign.rs");
    write(
        root,
        "src/lib.rs",
        "#[path = \"link/foreign.rs\"] mod foreign;\n",
    );
    std::os::unix::fs::symlink(outside.path(), root.join("src/link")).expect("symlink");
    rebuild(root).expect("baseline");
    let before = edge_set(root);
    for path in [
        "src/../other.rs",
        target.to_str().expect("path"),
        "src/link/foreign.rs",
    ] {
        on_save(root, path, "fn foreign() {}").expect("rejected save");
        assert_eq!(edge_set(root), before);
        assert_eq!(freshness(root), Freshness::Fresh);
    }
}

#[test]
fn changing_ignore_policy_before_the_write_never_certifies_old_discovery() {
    for initially_ignored in [true, false] {
        let project = fixture();
        let root = project.path();
        let policy = |ignored| if ignored { "/src/lib.rs\n" } else { "" };
        let body = "#[cfg(test)] mod child;\n";
        write(root, "src/child.rs", "fn helper() {}\n");
        write(root, ".ignore", policy(initially_ignored));
        rebuild(root).expect("initial graph");
        on_save(root, "src/lib.rs", body).expect("buffered owner");
        write(root, ".ignore", policy(!initially_ignored));
        write(root, "src/lib.rs", body);
        assert_eq!(freshness(root), Freshness::Stale(vec!["src/lib.rs".into()]));
        rebuild(root).expect("reconcile with disk");
        assert_eq!(freshness(root), Freshness::Fresh);
        assert_eq!(
            has(root, "rust_test_helper", &["rust:tool::child::helper"]),
            initially_ignored
        );
    }
}

#[test]
fn linked_worktree_excludes_cannot_leave_a_falsely_fresh_buffer() {
    let project = fixture();
    let root = project.path();
    // Model a Git worktree without touching an actual shared repository.
    let git = TempDir::new().expect("isolated common directory");
    write(git.path(), "worktrees/linked/commondir", "../..\n");
    write(git.path(), "info/exclude", "/src/lib.rs\n");
    let linked = git.path().join("worktrees/linked");
    write(root, ".git", &format!("gitdir: {}\n", linked.display()));
    write(root, "src/child.rs", "fn helper() {}\n");
    rebuild(root).expect("initial graph");
    let before = edge_set(root);
    let body = "#[cfg(test)] mod child;\n";
    on_save(root, "src/lib.rs", body).expect("buffered owner");
    write(root, "src/lib.rs", body);
    let status = freshness(root);
    let buffered = edge_set(root);
    rebuild(root).expect("reconcile worktree excludes");
    assert_eq!(freshness(root), Freshness::Fresh);
    assert_eq!(edge_set(root), before);
    if buffered != before {
        assert_eq!(status, Freshness::Stale(vec!["src/lib.rs".into()]));
    }
}

#[test]
fn first_owner_save_can_walk_up_only_from_directories_the_write_creates() {
    let project = fixture();
    let root = project.path();
    write(root, "src/support.rs", "fn helper() {}\n");
    write(root, "src/other.rs", "fn ordinary() {}\n");
    let owner = "src/new/nested/owner.rs";
    let body = "#[cfg(test)] #[path = \"../../support.rs\"] mod checks;\n\
                #[cfg(test)] #[path = \"absent/../../../other.rs\"] mod unresolved;\n";
    assert_first_save_matches_rebuild(root, owner, body, false);
    assert!(has(root, "includes_file", &[owner, "src/support.rs"]));
    assert!(!has(root, "includes_file", &[owner, "src/other.rs"]));
    assert!(edges(root).iter().any(|edge| {
        edge.p == "rust_test_helper"
            && edge
                .a
                .first()
                .is_some_and(|id| id.ends_with("::checks::helper"))
    }));
}
