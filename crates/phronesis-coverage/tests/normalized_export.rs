use phronesis_coverage::collect::write_export;
use phronesis_coverage::import::import_export;
use phronesis_coverage::store::load_hits;
use phronesis_coverage::{COVERAGE_FORMAT, HitRecord};

#[test]
fn public_export_round_trips_multiple_named_tests() -> anyhow::Result<()> {
    let project = tempfile::tempdir()?;
    let export = project.path().join("exports/hits.jsonl");
    let records = ["rust:sample::first", "rust:sample::second"].map(|test| HitRecord {
        v: COVERAGE_FORMAT,
        kind: "hit".into(),
        test: test.into(),
        region: "fn:src/lib.rs::calculate".into(),
        file: "src/lib.rs".into(),
        start_line: 3,
        end_line: 5,
        hit_kind: "region".into(),
        revision: "a".repeat(40),
        tool: "cargo-llvm-cov".into(),
    });

    write_export(&records, &export)?;
    let summary = import_export(project.path(), &export, 1)?;

    assert_eq!(summary.tests, 2);
    assert_eq!(summary.records, 2);
    assert_eq!(load_hits(project.path())?, records);
    Ok(())
}
