//! Rust async coverage must be attributed to the body only when polled.

use phronesis_mcp::coverage::collect::{LlvmCovDocument, collect_from_documents};
use serde_json::{Value, json};

const FILE: &str = "crates/async-sample/src/lib.rs";
const SOURCE: &str = r#"pub struct Endpoint;
impl Endpoint {
    pub async fn run(flag: bool) -> i32 { if flag { 42 } else { 0 } }

    pub async fn idle() -> i32 { 9 }

    pub unsafe /* async */ extern "C" fn sync() -> i32 { 3 }
}
"#;

fn put_source(root: &std::path::Path) {
    let path = root.join(FILE);
    std::fs::create_dir_all(path.parent().expect("source parent")).unwrap();
    std::fs::write(path, SOURCE).unwrap();
}

fn line_and_open_brace(needle: &str) -> (u64, u64) {
    let (line, text) = SOURCE
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(needle))
        .expect("source line");
    let column = text.find('{').expect("opening brace") as u64 + 1;
    (line as u64 + 1, column)
}

fn entry(name: &str, count: u64, regions: Vec<Vec<u64>>) -> Value {
    entry_with_branches(name, count, regions, Vec::new())
}

fn entry_with_branches(
    name: &str,
    count: u64,
    regions: Vec<Vec<u64>>,
    branches: Vec<Vec<u64>>,
) -> Value {
    json!({
        "name": name,
        "count": count,
        "regions": regions,
        "branches": branches,
        "filenames": [FILE],
    })
}

fn document(entries: Vec<Value>) -> LlvmCovDocument {
    serde_json::from_value(json!({"data": [{"functions": entries}]}))
        .expect("synthetic llvm-cov document")
}

fn body_region(method: &str, count: u64) -> Vec<u64> {
    let (line, column) = line_and_open_brace(&format!("fn {method}"));
    vec![line, column, line, column + 1, count, 0, 0, 0]
}

fn signature_region(method: &str) -> Vec<u64> {
    let (line, _) = line_and_open_brace(&format!("fn {method}"));
    vec![line, 0, line, 1, 1, 0, 0, 0]
}

#[test]
fn polled_async_body_is_attributed_at_its_open_brace() {
    let root = tempfile::tempdir().unwrap();
    put_source(root.path());
    let docs = vec![(
        "polls_run".to_string(),
        document(vec![entry_with_branches(
            "_RNCNvMCs1bG7qzir6QY_9awaitableNtB4_8Endpoint3run0B4_",
            1,
            vec![body_region("run", 1)],
            vec![vec![3, 1, 3, 20, 1]],
        )]),
    )];

    let records = collect_from_documents(root.path(), &"a".repeat(40), &docs).unwrap();

    assert_eq!(
        records.len(),
        2,
        "body and branch should both be observed: {records:?}"
    );
    let body = records
        .iter()
        .find(|record| record.hit_kind == "region")
        .expect("async body hit");
    assert_eq!(body.test, "polls_run");
    assert_eq!(body.file, FILE);
    assert_eq!(body.region, format!("fn:{FILE}::Endpoint::run"));
    let branch = records
        .iter()
        .find(|record| record.hit_kind == "branch")
        .expect("async body branch hit");
    assert!(
        branch
            .region
            .starts_with(&format!("branch:{FILE}::Endpoint::run:"))
    );
}

#[test]
fn dropped_async_future_constructor_does_not_create_a_hit() {
    let root = tempfile::tempdir().unwrap();
    put_source(root.path());
    let docs = vec![(
        "drops_idle".to_string(),
        document(vec![entry(
            "<async_sample::Endpoint>::idle",
            1,
            vec![signature_region("idle")],
        )]),
    )];

    let records = collect_from_documents(root.path(), &"b".repeat(40), &docs).unwrap();

    assert!(
        records.is_empty(),
        "constructing and dropping the future is not a body hit: {records:?}"
    );
}

#[test]
fn async_text_in_a_comment_does_not_hide_an_ordinary_function_hit() {
    let root = tempfile::tempdir().unwrap();
    put_source(root.path());
    let docs = vec![(
        "calls_sync".to_string(),
        document(vec![entry(
            "<async_sample::Endpoint>::sync",
            1,
            vec![signature_region("sync")],
        )]),
    )];

    let records = collect_from_documents(root.path(), &"d".repeat(40), &docs).unwrap();

    assert_eq!(
        records.len(),
        1,
        "a comment cannot turn an ordinary function into async"
    );
    assert_eq!(records[0].region, format!("fn:{FILE}::Endpoint::sync"));
}

#[test]
fn unrelated_closure_symbols_are_skipped_before_reading_the_source() {
    let root = tempfile::tempdir().unwrap();
    let docs = vec![(
        "has_other_closure".to_string(),
        document(vec![entry(
            "async_sample::not_async::{closure#1}",
            1,
            vec![vec![1, 1, 1, 2, 1, 0, 0, 0]],
        )]),
    )];

    let records = collect_from_documents(root.path(), &"e".repeat(40), &docs).unwrap();

    assert!(
        records.is_empty(),
        "ordinary closure symbols are not named body evidence"
    );
}

/// Give each candidate its own collection. Deduplication against a valid
/// record must never make a false positive look like a passing negative case.
fn collect_one(source: &str, candidate: Value) -> Vec<String> {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join(FILE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, source).unwrap();
    let docs = [("isolated".into(), document(vec![candidate]))];
    collect_from_documents(root.path(), &"c".repeat(40), &docs)
        .unwrap()
        .into_iter()
        .map(|record| record.region)
        .collect()
}

const RUN: &str = "<async_sample::Endpoint>::run::{closure#0}";

#[test]
fn async_body_matching_rejects_zero_count_mismatch_and_nested_closures() {
    let mut shifted = body_region("run", 1);
    shifted[1] += 1;
    let invalid = [
        entry(RUN, 0, vec![body_region("run", 1)]),
        entry(RUN, 1, vec![body_region("run", 0)]),
        entry(RUN, 1, vec![shifted]),
        entry(RUN, 1, vec![body_region("idle", 1)]),
        entry(
            "<async_sample::Endpoint>::idle::{closure#0}",
            1,
            vec![body_region("run", 1)],
        ),
        entry(
            "<async_sample::Endpoint>::run::{closure#0}::{closure#0}",
            1,
            vec![body_region("run", 1)],
        ),
        entry(
            "<async_sample::Endpoint>::run::{closure#1}",
            1,
            vec![body_region("run", 1)],
        ),
        entry(
            "<async_sample::Endpoint>::sync::{closure#0}",
            1,
            vec![body_region("sync", 1)],
        ),
        entry(
            "async_sample::macro_origin::{closure#0}",
            1,
            vec![body_region("run", 1)],
        ),
    ];
    for candidate in invalid {
        assert!(
            collect_one(SOURCE, candidate.clone()).is_empty(),
            "{candidate}"
        );
    }
}

#[test]
fn async_body_requires_a_valid_file_id() {
    for id in [1, u64::MAX] {
        let mut region = body_region("run", 1);
        region[5] = id;
        let hits = collect_one(SOURCE, entry(RUN, 1, vec![region]));
        assert!(hits.is_empty(), "invalid index {id} credited {hits:?}");
    }
}

#[test]
fn async_body_requires_an_explicit_file_id() {
    let mut missing = body_region("run", 1);
    missing.truncate(5);
    assert!(collect_one(SOURCE, entry(RUN, 1, vec![missing])).is_empty());
}

fn with_expansion(mut candidate: Value) -> Value {
    candidate["filenames"] = json!([FILE, "crates/async-sample/src/macros.rs"]);
    candidate
}

#[test]
fn expansion_region_cannot_credit_primary_async_body() {
    let mut region = body_region("run", 1);
    region[5] = 1;
    let hits = collect_one(SOURCE, with_expansion(entry(RUN, 1, vec![region])));
    assert!(hits.is_empty(), "other file credited {hits:?}");
}

#[test]
fn branch_file_id_follows_both_counts_and_must_match_the_body() {
    for id in [0, 1, u64::MAX] {
        let candidate = entry_with_branches(
            RUN,
            1,
            vec![body_region("run", 1)],
            vec![vec![3, 45, 3, 49, 1, 2, id, 0, 4]],
        );
        let hits = collect_one(SOURCE, with_expansion(candidate));
        assert_eq!(hits[0], format!("fn:{FILE}::Endpoint::run"));
        assert_eq!(
            hits.len(),
            if id == 0 { 2 } else { 1 },
            "file id {id}: {hits:?}"
        );
    }
}

#[test]
fn ambiguous_or_mismatched_file_cannot_credit_an_ordinary_method_or_branch() {
    let mut other = signature_region("sync");
    other[5] = 1;
    let sync = "<async_sample::Endpoint>::sync";
    assert!(collect_one(SOURCE, with_expansion(entry(sync, 1, vec![other]))).is_empty());

    let candidate = entry_with_branches(
        RUN,
        1,
        vec![body_region("run", 1)],
        vec![vec![3, 45, 3, 49, 1]],
    );
    let hits = collect_one(SOURCE, with_expansion(candidate));
    assert_eq!(hits, [format!("fn:{FILE}::Endpoint::run")]);
}

#[test]
fn module_paths_are_not_explicit_receivers() {
    let source = "mod routes { pub async fn run<T>() {} }";
    let column = source.rfind('{').unwrap() as u64 + 1;
    let region = vec![1, column, 1, column + 1, 1, 0, 0, 0];
    let generic = "async_sample[1234]::routes::run::<alloc::vec::Vec<u8>>::{closure#0}";
    assert_eq!(
        collect_one(source, entry(generic, 1, vec![region.clone()])),
        [format!("fn:{FILE}::routes::run")]
    );
    let method = "<async_sample::routes>::run::{closure#0}";
    assert!(collect_one(source, entry(method, 1, vec![region])).is_empty());
}

#[test]
fn conflicting_method_receiver_cannot_claim_an_exact_async_brace() {
    let candidate = entry(
        "<async_sample::Other>::run::{closure#0}",
        1,
        vec![body_region("run", 1)],
    );
    let hits = collect_one(SOURCE, candidate);
    assert!(hits.is_empty(), "wrong receiver credited {hits:?}");
}

#[test]
fn async_method_qualification_handles_nested_type_arguments_and_trait_names() {
    let source =
        "struct Endpoint<T>(T);\nimpl<T> Serve<T> for Endpoint<T> {\n    async fn run() {}\n}\n";
    let collect = |name| collect_one(source, entry(name, 1, vec![vec![3, 20, 3, 21, 1, 0, 0, 0]]));
    let expected = format!("fn:{FILE}::Endpoint-T-.as.Serve-T-::run");
    assert_eq!(
        collect(
            "<async_sample[1234]::Endpoint<alloc::vec::Vec<u8>> as api[1234]::Serve<alloc::vec::Vec<u8>>>::run::{closure#0}"
        ),
        [expected]
    );
    assert!(collect("<async_sample::Endpoint<u8> as api::Other<u8>>::run::{closure#0}").is_empty());
    assert!(collect("<async_sample::Other<u8> as api::Serve<u8>>::run::{closure#0}").is_empty());
}

#[test]
fn dropped_constructor_cannot_credit_a_shorter_same_line_method() {
    let source = "struct A; struct B;\nimpl A { fn run() {} } impl B { async fn run() {\n} }\n";
    let line = source.lines().nth(1).unwrap();
    let collect = |name, offset: usize| {
        let column = offset as u64 + 1;
        collect_one(
            source,
            entry(name, 1, vec![vec![2, column, 2, column + 1, 1, 0, 0, 0]]),
        )
    };
    let constructor = line.find("async fn").unwrap();
    let hits = collect("<async_sample::B>::run", constructor);
    assert!(hits.is_empty(), "dropped future credited {hits:?}");
    assert!(collect("async_sample::run", constructor).is_empty());
    // Even an explicit ordinary receiver conflicts with this location.
    assert!(collect("<async_sample::A>::run", constructor).is_empty());
    assert_eq!(
        collect("<async_sample::A>::run", line.find("fn run").unwrap()),
        [format!("fn:{FILE}::A::run")]
    );
    assert_eq!(
        collect(
            "<async_sample::B>::run::{closure#0}",
            line.rfind('{').unwrap()
        ),
        [format!("fn:{FILE}::B::run")]
    );
}

#[test]
fn expansion_tail_does_not_supply_the_end_line_of_a_primary_hit() {
    let root = tempfile::tempdir().unwrap();
    put_source(root.path());
    let primary = body_region("run", 1);
    let foreign = vec![1, 1, 90, 1, 1, 1, 0, 0];
    let candidate = with_expansion(entry(RUN, 1, vec![primary.clone(), foreign]));
    let docs = [("isolated".into(), document(vec![candidate]))];
    let hits = collect_from_documents(root.path(), &"c".repeat(40), &docs).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].end_line, primary[2]);
}

#[test]
fn default_trait_method_compares_the_trait_not_the_concrete_receiver() {
    let source = "trait Serve { async fn run() {} }";
    let column = source.rfind('{').unwrap() as u64 + 1;
    let collect = |name| {
        collect_one(
            source,
            entry(name, 1, vec![vec![1, column, 1, column + 1, 1, 0, 0, 0]]),
        )
    };
    assert_eq!(
        collect("<async_sample::Endpoint as api::Serve>::run::{closure#0}"),
        [format!("fn:{FILE}::Serve::run")]
    );
    assert!(collect("<async_sample::Endpoint as api::Other>::run::{closure#0}").is_empty());
}
