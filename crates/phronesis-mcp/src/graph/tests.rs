//! Graph behaviour that depends on host types: embedded language packs, the
//! rules writer, coverage command rendering and the audit's relation list.

#[cfg(all(feature = "go-grammar", feature = "rhai"))]
use super::{Edge, store};
use super::{audit, extract, ownership, sync, typescript, unit};
use phr::{Condition, Rule};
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

fn relation_rule(id: &str, predicate: &str, args: &[&str]) -> Rule {
    Rule {
        id: id.to_string(),
        priority: 1,
        conditions: vec![Condition {
            predicate: predicate.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            script: None,
        }],
        actions: Vec::new(),
    }
}

#[test]
fn no_test_evidence_is_hydrated_only_when_demanded() {
    let d = project();
    write(
        d.path(),
        "Cargo.toml",
        "[package]\nname = \"evidence_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(
        d.path(),
        "src/lib.rs",
        "pub fn uncovered() {}\npub fn reached() {}\n#[cfg(test)] mod tests { #[test] fn reaches() { super::reached(); } }\n",
    );
    sync::rebuild(d.path()).expect("rebuild");

    let rule = relation_rule("needs-evidence", "no_test_evidence", &["?func"]);
    crate::test_evidence::reset_graph_snapshot_calls();
    let hydration = super::hydrate::hydrate(d.path(), &[rule], None);

    assert_eq!(
        crate::test_evidence::graph_snapshot_calls(),
        0,
        "absence projection must reuse the graph already validated for hydration"
    );
    assert!(
        hydration.verified_fresh,
        "new evidence demand must verify graph freshness"
    );
    assert!(
        hydration.facts.iter().any(|fact| {
            fact.predicate == "no_test_evidence"
                && fact.args.as_slice() == ["rust:evidence_fixture::uncovered"]
        }),
        "uncovered function fact missing: {:?}",
        hydration.facts
    );
    assert!(
        !hydration.facts.iter().any(|fact| {
            fact.predicate == "no_test_evidence"
                && fact.args.as_slice() == ["rust:evidence_fixture::reached"]
        }),
        "static reach must suppress absence: {:?}",
        hydration.facts
    );

    let unrelated = relation_rule("content-only", "new_content_contains", &["needle"]);
    crate::test_evidence::reset_graph_snapshot_calls();
    let hydration = super::hydrate::hydrate(d.path(), &[unrelated], None);
    assert_eq!(
        crate::test_evidence::graph_snapshot_calls(),
        0,
        "unrelated rules must not load a host graph snapshot"
    );
    assert!(
        !hydration.verified_fresh,
        "unrelated rules must not check the graph"
    );
    assert!(
        hydration.facts.is_empty(),
        "unrelated rules must not load evidence"
    );
}

#[test]
fn no_test_evidence_is_not_derived_from_an_unavailable_graph() {
    let d = project();
    write(d.path(), "src/lib.rs", "pub fn uncovered() {}\n");
    let rule = relation_rule("needs-evidence", "no_test_evidence", &["?func"]);
    crate::test_evidence::reset_graph_snapshot_calls();
    let hydration = super::hydrate::hydrate(d.path(), &[rule], None);

    assert!(!hydration.fresh, "an absent graph is not verified fresh");
    assert!(
        !hydration
            .facts
            .iter()
            .any(|fact| fact.predicate == "no_test_evidence"),
        "unavailable graph must not establish absence"
    );
    assert_eq!(
        crate::test_evidence::graph_snapshot_calls(),
        0,
        "unavailable evidence demand must not perform a second graph read"
    );
}

#[test]
fn no_direct_test_remains_a_distinct_direct_only_relation() {
    let d = project();
    write(
        d.path(),
        "src/lib.rs",
        "pub fn direct() {}\npub fn indirect() { direct(); }\n#[cfg(test)] mod tests { #[test] fn calls_direct() { super::direct(); } }\n",
    );
    sync::rebuild(d.path()).expect("rebuild");
    let rule = relation_rule("direct-only", "no_direct_test", &["?func"]);
    let hydration = super::hydrate::hydrate(d.path(), &[rule], None);
    assert!(
        hydration.facts.iter().any(|fact| {
            fact.predicate == "no_direct_test"
                && fact.args.iter().any(|arg| arg.ends_with("::indirect"))
        }),
        "indirect-only function must retain legacy direct-only status"
    );
    assert!(
        !hydration.facts.iter().any(|fact| {
            fact.predicate == "no_direct_test"
                && fact.args.iter().any(|arg| arg.ends_with("::direct"))
        }),
        "directly tested function must not be called untested by the legacy relation"
    );
}

#[test]
fn no_test_evidence_is_not_derived_from_a_stale_graph() {
    let d = project();
    write(d.path(), "src/lib.rs", "pub fn uncovered() {}\n");
    sync::rebuild(d.path()).expect("rebuild");
    write(
        d.path(),
        "src/lib.rs",
        "pub fn uncovered() { let _ = 1; }\n",
    );

    let rule = relation_rule("needs-evidence", "no_test_evidence", &["?func"]);
    crate::test_evidence::reset_graph_snapshot_calls();
    let hydration = super::hydrate::hydrate(d.path(), &[rule], None);

    assert_eq!(
        crate::test_evidence::graph_snapshot_calls(),
        0,
        "stale evidence demand must not load a second graph snapshot"
    );
    assert!(!hydration.fresh, "stale graph must not establish absence");
    assert!(
        !hydration
            .facts
            .iter()
            .any(|fact| fact.predicate == "no_test_evidence")
    );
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

#[test]
fn risky_api_rules_limit_hook_observation_targets_to_joined_functions() {
    use phronesis_coverage::{
        CoverageIndex, HitRecord, region_map::extract_rust_region_sites, store,
    };
    use std::process::Command;

    fn git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .expect("git command");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    let d = project();
    write(
        d.path(),
        "Cargo.toml",
        "[package]\nname = \"scopehits_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(
        d.path(),
        "src/lib.rs",
        "pub fn unwrap_risk() { let _ = Some(1).unwrap(); }\npub fn expect_risk() { let _ = Some(1).expect(\"value\"); }\npub fn observed_risk() { let _ = Some(1).unwrap(); }\npub fn safe() {}\n",
    );
    write(d.path(), "src/other.rs", "pub fn unrelated_hit() {}\n");
    git(d.path(), &["init", "-q"]);
    git(
        d.path(),
        &["add", "Cargo.toml", "src/lib.rs", "src/other.rs"],
    );
    git(
        d.path(),
        &[
            "-c",
            "user.name=scopehits",
            "-c",
            "user.email=scopehits@example.invalid",
            "commit",
            "-q",
            "-m",
            "fixture",
        ],
    );
    let revision = git(d.path(), &["rev-parse", "HEAD"]);
    sync::rebuild(d.path()).expect("build graph");
    let hit_site = extract_rust_region_sites("pub fn unrelated_hit() {}\n")
        .expect("extract unrelated hit region")
        .0
        .remove(0);
    let observed_site = extract_rust_region_sites(
        "pub fn unwrap_risk() { let _ = Some(1).unwrap(); }\npub fn expect_risk() { let _ = Some(1).expect(\"value\"); }\npub fn observed_risk() { let _ = Some(1).unwrap(); }\npub fn safe() {}\n",
    )
    .expect("extract observed hit region")
    .0
    .into_iter()
    .find(|site| site.name() == "observed_risk")
    .expect("observed risky function region");
    store::write_store(
        d.path(),
        &[
            HitRecord {
                v: 1,
                kind: "hit".into(),
                test: "rust:scopehits_fixture#test:unit::unrelated".into(),
                region: hit_site.region_id("src/other.rs"),
                file: "src/other.rs".into(),
                start_line: hit_site.start_line,
                end_line: hit_site.end_line,
                hit_kind: "region".into(),
                revision: revision.clone(),
                tool: "cargo".into(),
            },
            HitRecord {
                v: 1,
                kind: "hit".into(),
                test: "rust:scopehits_fixture#test:unit::observed".into(),
                region: observed_site.region_id("src/lib.rs"),
                file: "src/lib.rs".into(),
                start_line: observed_site.start_line,
                end_line: observed_site.end_line,
                hit_kind: "region".into(),
                revision: revision.clone(),
                tool: "cargo".into(),
            },
        ],
        &CoverageIndex {
            format: 1,
            revision,
            imported_at: 1,
            tool: "cargo".into(),
        },
    )
    .expect("write trusted store with unrelated hit");

    write(
        d.path(),
        ".phronesis/rules.fixture",
        &serde_json::to_string(&crate::init::Pack::Structural.rules())
            .expect("serialize structural pack"),
    );
    let disk_rules = crate::rules_file::read(&d.path().join(".phronesis/rules.fixture"))
        .expect("read and expand shipped structural rules");
    let rules: Vec<_> = disk_rules
        .rules
        .iter()
        .filter(|rule| rule.phase == "pre")
        .map(|rule| crate::rules_file::rule_from_disk(rule).0)
        .collect();
    crate::test_evidence::reset_observation_targets();
    let hydration = super::hydrate::hydrate(d.path(), &rules, None);

    assert!(hydration.verified_fresh);
    assert_eq!(
        crate::test_evidence::observation_targets(),
        [
            "rust:scopehits_fixture::expect_risk",
            "rust:scopehits_fixture::observed_risk",
            "rust:scopehits_fixture::unwrap_risk",
        ],
        "the shipped union should exclude safe functions despite unrelated hit files"
    );
    assert!(
        hydration.facts.iter().any(|fact| {
            fact.predicate == "no_test_evidence"
                && fact.args == ["rust:scopehits_fixture::expect_risk"]
        }),
        "unobserved expect target should retain the no-evidence fact"
    );
    assert!(
        hydration.facts.iter().any(|fact| {
            fact.predicate == "no_test_evidence"
                && fact.args == ["rust:scopehits_fixture::unwrap_risk"]
        }),
        "unobserved unwrap target should retain the no-evidence fact"
    );
    assert!(
        !hydration.facts.iter().any(|fact| {
            fact.predicate == "no_test_evidence"
                && fact.args == ["rust:scopehits_fixture::observed_risk"]
        }),
        "a valid exact observation must remove its no-evidence fact"
    );
    assert!(
        !hydration.facts.iter().any(|fact| {
            fact.predicate == "no_test_evidence" && fact.args == ["rust:scopehits_fixture::safe"]
        }),
        "safe function is outside the shipped risky call union"
    );

    let unbounded = Rule {
        id: "unbounded-no-test".into(),
        priority: 1,
        conditions: vec![Condition {
            predicate: "no_test_evidence".into(),
            args: vec!["?func".into()],
            script: None,
        }],
        actions: Vec::new(),
    };
    crate::test_evidence::reset_observation_targets();
    let fallback = super::hydrate::hydrate(d.path(), &[unbounded], None);
    let full_targets = crate::test_evidence::observation_targets();
    assert_eq!(
        full_targets.len(),
        5,
        "an unsupported consumer must use the full production projection"
    );
    assert!(fallback.facts.iter().any(|fact| {
        fact.predicate == "no_test_evidence" && fact.args == ["rust:scopehits_fixture::safe"]
    }));
    assert!(!fallback.facts.iter().any(|fact| {
        fact.predicate == "no_test_evidence"
            && fact.args == ["rust:scopehits_fixture::observed_risk"]
    }));
}

#[test]
fn shipped_risky_api_rules_prove_literal_binders_after_or_expansion() {
    let d = project();
    write(
        d.path(),
        ".phronesis/rules.fixture",
        &serde_json::to_string(&crate::init::Pack::Structural.rules())
            .expect("serialize structural pack"),
    );
    let disk_rules = crate::rules_file::read(&d.path().join(".phronesis/rules.fixture"))
        .expect("read and expand shipped structural rules");
    let rules: Vec<_> = disk_rules
        .rules
        .iter()
        .filter(|rule| rule.phase == "pre")
        .map(|rule| crate::rules_file::rule_from_disk(rule).0)
        .collect();

    let apis = super::hydrate::bounded_no_test_evidence_apis(&rules)
        .expect("shipped risky-call rules should have bounded literal binders");
    assert_eq!(
        apis,
        [
            "expect",
            "non_null_assertion",
            "panic",
            "todo",
            "unimplemented",
            "unwrap"
        ]
        .into_iter()
        .map(str::to_string)
        .collect()
    );
}

#[test]
fn unsupported_absence_joins_fall_back_to_the_complete_projection() {
    let direct_rule = |call_function: &str, api: &str, no_test: &str, script: Option<&str>| {
        let mut conditions = vec![
            Condition {
                predicate: "calls_api".into(),
                args: vec![call_function.into(), api.into()],
                script: None,
            },
            Condition {
                predicate: "no_test_evidence".into(),
                args: vec![no_test.into()],
                script: None,
            },
        ];
        if let Some(script) = script {
            conditions.push(Condition {
                predicate: "guard".into(),
                args: vec![no_test.into()],
                script: Some(script.to_string()),
            });
        }
        Rule {
            id: "shape".into(),
            priority: 1,
            conditions,
            actions: Vec::new(),
        }
    };
    let api_alias_rule = Rule {
        id: "api-alias".into(),
        priority: 1,
        conditions: vec![
            Condition {
                predicate: "calls_api".into(),
                args: vec!["?func".into(), "?api".into()],
                script: None,
            },
            Condition {
                predicate: "api_alias".into(),
                args: vec!["?api".into(), "unwrap".into()],
                script: None,
            },
            Condition {
                predicate: "no_test_evidence".into(),
                args: vec!["?func".into()],
                script: None,
            },
        ],
        actions: Vec::new(),
    };
    let unbounded_rule = Rule {
        id: "unbounded".into(),
        priority: 1,
        conditions: vec![Condition {
            predicate: "no_test_evidence".into(),
            args: vec!["?func".into()],
            script: None,
        }],
        actions: Vec::new(),
    };

    assert!(
        super::hydrate::bounded_no_test_evidence_apis(&[api_alias_rule]).is_none(),
        "a variable API joined through a literal alias is still not a direct literal call"
    );
    assert!(
        super::hydrate::bounded_no_test_evidence_apis(&[direct_rule(
            "?other", "unwrap", "?func", None
        )])
        .is_none(),
        "a different function variable cannot bound the absence row"
    );
    assert!(
        super::hydrate::bounded_no_test_evidence_apis(&[direct_rule("?func", "unwrap", "?", None)])
            .is_none(),
        "anonymous variables cannot establish an exact function join"
    );
    assert!(
        super::hydrate::bounded_no_test_evidence_apis(&[direct_rule(
            "?func",
            "unwrap",
            "?func",
            Some("true")
        )])
        .is_none(),
        "scripted consumers must keep full projection"
    );
    assert!(
        super::hydrate::bounded_no_test_evidence_apis(&[
            direct_rule("?func", "unwrap", "?func", None),
            unbounded_rule,
        ])
        .is_none(),
        "one unbounded consumer must make a mixed rule set use full projection"
    );
}
