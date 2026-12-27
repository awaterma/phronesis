use std::collections::BTreeSet;
use std::fs;
use std::process::Command;

use phronesis_coverage::{CoverageIndex, HitRecord, region_map::extract_rust_region_sites, store};
use tempfile::TempDir;

use super::{CoverageReport, CoverageStatus, EvidenceKind, query};

fn run(root: &TempDir, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(root.path())
        .output()
        .expect("git command");
    assert!(
        output.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn exact_enclosing_item_prevents_top_level_hit_from_covering_method() {
    let root = TempDir::new().expect("fixture tempdir");
    fs::create_dir_all(root.path().join("src")).expect("src directory");
    fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"evidence_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    let source = "pub fn run() {}\npub struct Service;\nimpl Service { pub fn run(flag: bool) { if flag {} if flag {} } }\n";
    fs::write(root.path().join("src/lib.rs"), source).expect("source");
    run(&root, &["init", "-q"]);
    run(&root, &["add", "Cargo.toml", "src/lib.rs"]);
    run(
        &root,
        &[
            "-c",
            "user.name=resolver",
            "-c",
            "user.email=resolver@example.invalid",
            "commit",
            "-q",
            "-m",
            "fixture",
        ],
    );
    let revision = run(&root, &["rev-parse", "HEAD"]);
    crate::graph::sync::rebuild(root.path()).expect("build graph");
    let edges = crate::graph::store::load(&root.path().join(crate::graph::store::GRAPH_REL_PATH))
        .expect("read graph");
    let method = edges
        .iter()
        .find(|edge| {
            edge.p == "defines_fn"
                && edge
                    .a
                    .get(1)
                    .is_some_and(|id| id.ends_with("::Service::run"))
        })
        .and_then(|edge| edge.a.get(1))
        .expect("method identity")
        .clone();
    let top_level = edges
        .iter()
        .find(|edge| {
            edge.p == "defines_fn"
                && edge
                    .a
                    .get(1)
                    .is_some_and(|id| id.ends_with("::run") && !id.ends_with("::Service::run"))
        })
        .and_then(|edge| edge.a.get(1))
        .expect("top-level identity")
        .clone();
    let (sites, _) = extract_rust_region_sites(source).expect("map regions");
    let top_site = sites
        .iter()
        .find(|site| site.item_path == "run")
        .expect("top-level region");
    let test = "rust:evidence_fixture#test:unit::runs";
    let mut records = vec![HitRecord {
        v: 1,
        kind: "hit".into(),
        test: test.into(),
        region: top_site.region_id("src/lib.rs"),
        file: "src/lib.rs".into(),
        start_line: top_site.start_line,
        end_line: top_site.end_line,
        hit_kind: "region".into(),
        revision: revision.clone(),
        tool: "cargo".into(),
    }];
    let method_site = sites
        .iter()
        .find(|site| site.item_path == "Service::run")
        .expect("method region");
    records.push(HitRecord {
        v: 1,
        kind: "hit".into(),
        test: test.into(),
        region: method_site.region_id("src/lib.rs"),
        file: "src/lib.rs".into(),
        start_line: method_site.start_line,
        end_line: method_site.end_line,
        hit_kind: "region".into(),
        revision: revision.clone(),
        tool: "cargo".into(),
    });
    let mut branch_ids: Vec<String> = extract_rust_region_sites(source)
        .expect("map branches")
        .1
        .into_iter()
        .filter(|branch| branch.function == "Service::run")
        .map(|branch| branch.region_id("src/lib.rs"))
        .collect();
    branch_ids.sort();
    assert_eq!(
        branch_ids.len(),
        2,
        "identical branch anchors receive ordinals"
    );
    for region in &branch_ids {
        records.push(HitRecord {
            v: 1,
            kind: "hit".into(),
            test: test.into(),
            region: region.clone(),
            file: "src/lib.rs".into(),
            start_line: method_site.start_line,
            end_line: method_site.end_line,
            hit_kind: "branch".into(),
            revision: revision.clone(),
            tool: "cargo".into(),
        });
    }
    records.push(HitRecord {
        v: 1,
        kind: "hit".into(),
        test: "rust:evidence_fixture#test:unit::wrong_lines".into(),
        region: method_site.region_id("src/lib.rs"),
        file: "src/lib.rs".into(),
        start_line: top_site.start_line,
        end_line: top_site.end_line,
        hit_kind: "region".into(),
        revision: revision.clone(),
        tool: "cargo".into(),
    });
    let other_site = extract_rust_region_sites("pub fn run() {}\n")
        .expect("map foreign region")
        .0
        .remove(0);
    records.push(HitRecord {
        v: 1,
        kind: "hit".into(),
        test: "rust:evidence_fixture#test:unit::wrong_file".into(),
        region: other_site.region_id("src/other.rs"),
        file: "src/other.rs".into(),
        start_line: other_site.start_line,
        end_line: other_site.end_line,
        hit_kind: "region".into(),
        revision: revision.clone(),
        tool: "cargo".into(),
    });
    store::write_store(
        root.path(),
        &records,
        &CoverageIndex {
            format: 1,
            revision: revision.clone(),
            imported_at: 1,
            tool: "cargo".into(),
        },
    )
    .expect("write verified coverage");

    let method_report = query(root.path(), &method);
    let method_observed = method_report
        .evidence
        .iter()
        .find(|row| row.kind == EvidenceKind::Observed)
        .expect("method observation");
    let method_regions = method_observed.regions.as_ref().expect("method regions");
    assert!(method_regions.contains(&method_site.region_id("src/lib.rs")));
    assert!(
        branch_ids
            .iter()
            .all(|region| method_regions.contains(region))
    );
    assert!(!method_regions.contains(&top_site.region_id("src/lib.rs")));
    assert!(
        !method_report
            .evidence
            .iter()
            .any(|row| row.kind == EvidenceKind::Observed && row.test.ends_with("wrong_lines"))
    );
    assert!(
        !method_report
            .evidence
            .iter()
            .any(|row| row.kind == EvidenceKind::Observed && row.test.ends_with("wrong_file"))
    );
    let top_report = query(root.path(), &top_level);
    let top_observed = top_report
        .evidence
        .iter()
        .find(|row| row.kind == EvidenceKind::Observed)
        .expect("top-level observation");
    assert_eq!(
        top_observed.regions.as_deref(),
        Some(&[top_site.region_id("src/lib.rs")][..])
    );

    // The checked-out file still matches HEAD even while the index has a
    // staged alternate. This must preserve current evidence.
    fs::write(
        root.path().join("src/lib.rs"),
        format!("{source}pub fn staged_only() {{}}\n"),
    )
    .expect("staged edit");
    run(&root, &["add", "src/lib.rs"]);
    run(
        &root,
        &["restore", "--worktree", "--source=HEAD", "--", "src/lib.rs"],
    );
    let staged_report = query(root.path(), &top_level);
    assert_eq!(
        staged_report.coverage.status,
        super::CoverageStatus::Current
    );
    assert!(
        staged_report
            .evidence
            .iter()
            .any(|row| row.kind == EvidenceKind::Observed)
    );

    // `assume-unchanged` must not hide a working-file change from the
    // exact HEAD blob comparison; a fresh graph still cannot vouch for
    // the imported old revision's region identity.
    run(&root, &["update-index", "--assume-unchanged", "src/lib.rs"]);
    fs::write(
        root.path().join("src/lib.rs"),
        format!("{source}pub fn unstaged_hidden() {{}}\n"),
    )
    .expect("hidden edit");
    crate::graph::sync::rebuild(root.path()).expect("rebuild changed source graph");
    let changed_report = query(root.path(), &top_level);
    assert_eq!(changed_report.graph.status, super::GraphStatus::Current);
    assert_eq!(changed_report.coverage.status, super::CoverageStatus::Stale);
    assert!(
        !changed_report
            .evidence
            .iter()
            .any(|row| row.kind == EvidenceKind::Observed)
    );
}

#[test]
fn trait_qualified_method_hit_preserves_exact_function_and_branch_regions() {
    let root = TempDir::new().expect("fixture tempdir");
    fs::create_dir_all(root.path().join("src")).expect("src directory");
    fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"evidence_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    let source = "pub trait Deserialize<'de> { fn deserialize(input: &'de str) -> Self; }\npub struct WhenClause;\nimpl<'de> Deserialize<'de> for WhenClause { fn deserialize(input: &'de str) -> Self { if input.is_empty() { WhenClause } else { WhenClause } } }\n";
    fs::write(root.path().join("src/lib.rs"), source).expect("source");
    run(&root, &["init", "-q"]);
    run(&root, &["add", "Cargo.toml", "src/lib.rs"]);
    run(
        &root,
        &[
            "-c",
            "user.name=resolver",
            "-c",
            "user.email=resolver@example.invalid",
            "commit",
            "-q",
            "-m",
            "trait fixture",
        ],
    );
    let revision = run(&root, &["rev-parse", "HEAD"]);
    crate::graph::sync::rebuild(root.path()).expect("build graph");
    let edges = crate::graph::store::load(&root.path().join(crate::graph::store::GRAPH_REL_PATH))
        .expect("read graph");
    let target = edges
        .iter()
        .find(|edge| {
            edge.p == "defines_fn"
                && edge
                    .a
                    .get(1)
                    .is_some_and(|id| id.ends_with("::WhenClause::deserialize"))
        })
        .and_then(|edge| edge.a.get(1))
        .expect("trait method graph identity")
        .clone();
    let (sites, branches) = extract_rust_region_sites(source).expect("map regions");
    let site = sites
        .iter()
        .find(|site| site.item_path == "WhenClause.as.Deserialize--de-::deserialize")
        .expect("trait-qualified function region");
    let branch = branches
        .iter()
        .find(|branch| branch.function == site.item_path)
        .expect("trait-qualified branch region");
    let test = "rust:evidence_fixture#test:unit::deserializes_when_clause";
    let records = vec![
        HitRecord {
            v: 1,
            kind: "hit".into(),
            test: test.into(),
            region: site.region_id("src/lib.rs"),
            file: "src/lib.rs".into(),
            start_line: site.start_line,
            end_line: site.end_line,
            hit_kind: "region".into(),
            revision: revision.clone(),
            tool: "cargo".into(),
        },
        HitRecord {
            v: 1,
            kind: "hit".into(),
            test: test.into(),
            region: branch.region_id("src/lib.rs"),
            file: "src/lib.rs".into(),
            start_line: branch.start_line,
            end_line: branch.end_line,
            hit_kind: "branch".into(),
            revision: revision.clone(),
            tool: "cargo".into(),
        },
    ];
    store::write_store(
        root.path(),
        &records,
        &CoverageIndex {
            format: 1,
            revision: revision.clone(),
            imported_at: 1,
            tool: "cargo".into(),
        },
    )
    .expect("write verified coverage");

    let report = query(root.path(), &target);
    let observed = report
        .evidence
        .iter()
        .find(|row| row.kind == EvidenceKind::Observed)
        .expect("trait method observation");
    let mut expected_regions = vec![site.region_id("src/lib.rs"), branch.region_id("src/lib.rs")];
    expected_regions.sort();
    assert_eq!(observed.regions.as_ref(), Some(&expected_regions));

    let snapshot = super::graph_snapshot(root.path());
    let mut raced_index = snapshot.index.expect("graph index");
    raced_index.entries.insert("src/lib.rs".to_string(), 0);
    let (status, raced_matches) = super::observations_for_functions(
        root.path(),
        &BTreeSet::from([target]),
        &edges,
        Some(&raced_index),
        CoverageReport {
            status: CoverageStatus::Current,
            revision: Some(revision.clone()),
        },
        &records,
        Some(&revision),
    );
    assert_eq!(status, CoverageStatus::Stale);
    assert!(
        raced_matches.is_empty(),
        "source bytes that differ from the graph snapshot must not earn credit"
    );
}

#[test]
fn trait_inherent_and_duplicate_ordinal_collisions_suppress_observations() {
    let root = TempDir::new().expect("fixture tempdir");
    fs::create_dir_all(root.path().join("src")).expect("src directory");
    fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"evidence_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("manifest");
    let source = "pub trait First { fn read(&self); }\npub trait Second { fn read(&self); }\npub struct Item;\nimpl First for Item { fn read(&self) {} fn read(&self) {} }\nimpl Second for Item { fn read(&self) {} }\nimpl Item { pub fn read(&self) {} }\n";
    fs::write(root.path().join("src/lib.rs"), source).expect("source");
    run(&root, &["init", "-q"]);
    run(&root, &["add", "Cargo.toml", "src/lib.rs"]);
    run(
        &root,
        &[
            "-c",
            "user.name=resolver",
            "-c",
            "user.email=resolver@example.invalid",
            "commit",
            "-q",
            "-m",
            "ambiguous trait fixture",
        ],
    );
    let revision = run(&root, &["rev-parse", "HEAD"]);
    crate::graph::sync::rebuild(root.path()).expect("build graph");
    let edges = crate::graph::store::load(&root.path().join(crate::graph::store::GRAPH_REL_PATH))
        .expect("read graph");
    let target = edges
        .iter()
        .find(|edge| {
            edge.p == "defines_fn" && edge.a.get(1).is_some_and(|id| id.ends_with("::Item::read"))
        })
        .and_then(|edge| edge.a.get(1))
        .expect("ambiguous graph identity")
        .clone();
    let (sites, _) = extract_rust_region_sites(source).expect("map regions");
    let first_trait_site = sites
        .iter()
        .find(|site| site.item_path == "Item.as.First::read")
        .expect("one exact trait site");
    assert!(
        sites.iter().filter(|site| site.name() == "read").count() >= 4,
        "fixture must include two trait impls, an inherent method, and an ordinal duplicate"
    );
    store::write_store(
        root.path(),
        &[HitRecord {
            v: 1,
            kind: "hit".into(),
            test: "rust:evidence_fixture#test:unit::reads_item".into(),
            region: first_trait_site.region_id("src/lib.rs"),
            file: "src/lib.rs".into(),
            start_line: first_trait_site.start_line,
            end_line: first_trait_site.end_line,
            hit_kind: "region".into(),
            revision: revision.clone(),
            tool: "cargo".into(),
        }],
        &CoverageIndex {
            format: 1,
            revision,
            imported_at: 1,
            tool: "cargo".into(),
        },
    )
    .expect("write verified coverage");

    let report = query(root.path(), &target);
    assert_eq!(report.coverage.status, super::CoverageStatus::Current);
    assert!(
        !report
            .evidence
            .iter()
            .any(|row| row.kind == EvidenceKind::Observed),
        "one hit cannot disambiguate multiple parsed sites for a canonical graph identity"
    );
}
