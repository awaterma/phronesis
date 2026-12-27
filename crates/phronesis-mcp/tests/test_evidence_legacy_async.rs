//! Upgrading the collector must not turn a future constructor into evidence.
use std::fs;
use std::path::Path;
use std::process::Command;

use phronesis_mcp::coverage::{HitRecord, collect::collect_from_documents, import, select, store};
use phronesis_mcp::graph;
use phronesis_mcp::test_evidence::{
    CoverageStatus, EvidenceKind, FunctionStatus, production_without_test, query,
};
use serde_json::json;

const FILE: &str = "crates/demo/src/lib.rs";
const METHOD: &str = "rust:demo::Service::run";
const TEST: &str = "rust:demo::checks";
const SOURCE: &str = r#"pub /* async */ fn run() {}
pub struct Service;
impl Service {
    pub async fn run(flag: bool) { if flag { run(); } }
}
pub async fn linked() {}
#[test]
fn checks() { drop(linked()); }
"#;

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .expect("git command");
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).trim().into()
}

fn fixture() -> (tempfile::TempDir, String) {
    let root = tempfile::tempdir().expect("fixture directory");
    let path = root.path();
    fs::create_dir_all(path.join("crates/demo/src")).expect("source directory");
    fs::write(
        path.join("crates/demo/Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    fs::write(path.join(FILE), SOURCE).expect("source");
    git(path, &["init", "-q"]);
    git(path, &["add", "crates"]);
    git(
        path,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "fixture",
        ],
    );
    let revision = git(path, &["rev-parse", "HEAD"]);
    graph::sync::rebuild(path).expect("graph");
    (root, revision)
}

fn export(include_body: bool) -> serde_json::Value {
    let ordinary = SOURCE.lines().next().expect("ordinary function");
    let method = SOURCE.lines().nth(3).expect("async method");
    let brace = method.find('{').expect("body start") + 1;
    let mut functions = vec![json!({
        "name": "demo::run", "count": 1, "filenames": [FILE],
        "regions": [[1, 1, 1, ordinary.len() + 1, 1, 0, 0, 0]]
    })];
    if include_body {
        functions.push(json!({
            "name": "<demo::Service>::run::{closure#0}", "count": 1, "filenames": [FILE],
            "regions": [[4, brace, 4, brace + 1, 1, 0, 0, 0]],
            "branches": [[4, 39, 4, 43, 1, 0, 0, 0, 4]]
        }));
    }
    json!({"data": [{"functions": functions}]})
}

fn collect(root: &Path, revision: &str, include_body: bool) -> Vec<HitRecord> {
    let document = serde_json::from_value(export(include_body)).expect("export");
    collect_from_documents(root, revision, &[(TEST.into(), document)]).expect("collect")
}

#[test]
fn legacy_async_method_and_branch_do_not_hide_absence_at_unchanged_head() {
    let (root, revision) = fixture();
    let root = root.path();
    // The old collector used exactly these qualified IDs and line spans for a
    // one-line constructor. An upgrade at the same HEAD cannot tell them apart.
    let mut old = collect(root, &revision, true);
    assert_eq!(old.len(), 3, "{old:?}");
    for hit in &mut old {
        hit.tool = "cargo-llvm-cov".into();
    }
    import::import_records(root, old, 1).expect("legacy store");
    let ordinary = query(root, "rust:demo::run");
    assert!(
        ordinary
            .evidence
            .iter()
            .any(|row| row.kind == EvidenceKind::Observed)
    );
    let linked = query(root, "rust:demo::linked");
    assert!(
        linked
            .evidence
            .iter()
            .any(|row| row.kind == EvidenceKind::Direct && row.test == TEST),
        "{linked:?}"
    );
    let method = query(root, METHOD);
    assert_eq!(method.function_status, FunctionStatus::Known);
    assert_eq!(method.coverage.status, CoverageStatus::Current);
    let absent = production_without_test(root);
    assert!(
        method.evidence.is_empty() && absent.contains(METHOD),
        "query {method:?}, functions without evidence {absent:?}"
    );
    assert!(!absent.contains("rust:demo::run"));
    assert!(!absent.contains("rust:demo::linked"));
    assert_rerun_label(root);
}

#[test]
fn async_body_collection_marks_one_importable_batch() {
    let (root, revision) = fixture();
    let root = root.path();
    let ordinary = collect(root, &revision, false);
    assert_eq!(ordinary.len(), 1);
    assert_eq!(ordinary[0].tool, "cargo-llvm-cov");
    let mixed = collect(root, &revision, true);
    assert_eq!(mixed.len(), 3);
    assert!(
        mixed.iter().all(|hit| hit.tool == "cargo-llvm-cov+body-v1"),
        "{mixed:?}"
    );
    import::import_records(root, mixed, 2).expect("single-tool batch");
    let method = query(root, METHOD);
    assert_eq!(method.evidence.len(), 1, "{method:?}");
    let row = &method.evidence[0];
    assert_eq!(row.kind, EvidenceKind::Observed);
    assert_eq!(row.test, TEST);
    assert_eq!(row.revision.as_ref(), Some(&revision));
    assert_eq!(row.regions.as_ref().expect("regions").len(), 2);
    assert!(!production_without_test(root).contains(METHOD));
    assert_rerun_label(root);
}

#[test]
fn dirty_async_batch_keeps_rerun_labels_but_no_credit_after_restore() {
    let (root, _) = fixture();
    let root = root.path();
    let exports = tempfile::tempdir().expect("exports");
    fs::write(
        exports.path().join(format!("cov-{TEST}.json")),
        export(true).to_string(),
    )
    .expect("export");
    fs::write(root.join(FILE), format!("{SOURCE}\n")).expect("dirty source");
    let output = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
        .args(["coverage", "collect", "--allow-dirty", "--from-dir"])
        .arg(exports.path())
        .arg("--path")
        .arg(root)
        .output()
        .expect("run coverage collector");
    assert!(output.status.success(), "{output:?}");
    let store::StoreState::Loaded { index, hits } = store::load_store(root) else {
        panic!("expected a valid mixed store");
    };
    assert_eq!(hits.len(), 3);
    assert_eq!(index.tool, "cargo-llvm-cov+body-v1+unverified");
    fs::write(root.join(FILE), SOURCE).expect("restore source");
    let method = query(root, METHOD);
    assert_eq!(method.coverage.status, CoverageStatus::Current);
    assert!(method.evidence.is_empty());
    assert!(production_without_test(root).contains(METHOD));
    assert!(query(root, "rust:demo::run").evidence.is_empty());
    assert_rerun_label(root);
}

fn assert_rerun_label(root: &Path) {
    fs::write(root.join(FILE), SOURCE.replace("if flag", "if !flag")).expect("edit");
    let selection = select::select(root, None).expect("selection");
    assert!(
        selection
            .tests
            .iter()
            .any(|test| test.test == TEST && test.evidence == "coverage_observation")
    );
    assert!(select::render_table(&selection).contains(TEST));
}

#[test]
fn branch_only_marker_checks_apply_to_the_exact_cargo_producer() {
    let (root, revision) = fixture();
    let root = root.path();
    let mut branch = collect(root, &revision, true)
        .into_iter()
        .find(|hit| hit.hit_kind == "branch")
        .expect("branch");
    for (tool, eligible) in [
        ("cargo-llvm-cov", false),
        ("cargo-llvm-cov+body-v10", false),
        ("cargo-llvm-cov+body-v1", true),
        ("other-coverage", true),
    ] {
        branch.tool = tool.into();
        import::import_records(root, vec![branch.clone()], 4).expect("branch store");
        let method = query(root, METHOD);
        assert_eq!(method.coverage.status, CoverageStatus::Current);
        assert_eq!(!method.evidence.is_empty(), eligible, "{tool}: {method:?}");
        assert_eq!(
            production_without_test(root).contains(METHOD),
            !eligible,
            "{tool}"
        );
    }
}
