//! Public-surface characterization for the clusters about to move out of
//! `phronesis-mcp` into `phronesis-syntax`, `-drift`, `-graph`, and
//! `-coverage`. Every path is spelled through `phronesis_mcp::*`, so a move
//! that drops or renames a re-export fails to compile here, and one that
//! changes behavior fails an assertion.

use std::path::Path;
use std::process::Command;

use tempfile::{TempDir, tempdir};

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("fixture path has a parent")).expect("mkdir");
    std::fs::write(path, content).expect("write fixture");
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

mod syntax {
    use phronesis_mcp::syntax::parsed::ParsedFile;
    use phronesis_mcp::syntax::{self, SyntaxFacts};

    fn root_kind(parsed: Option<ParsedFile>) -> (&'static str, bool) {
        let (tree, _source) = match parsed.expect("parse") {
            ParsedFile::Rust { tree, source }
            | ParsedFile::Swift { tree, source }
            | ParsedFile::Python { tree, source }
            | ParsedFile::TypeScript { tree, source }
            | ParsedFile::Java { tree, source }
            | ParsedFile::Lua { tree, source } => (tree, source),
        };
        (tree.root_node().kind(), tree.root_node().has_error())
    }

    #[test]
    fn parsed_file_parses_every_language_with_its_own_grammar() {
        assert_eq!(
            root_kind(ParsedFile::parse_rust("fn a() {}")),
            ("source_file", false)
        );
        assert_eq!(
            root_kind(ParsedFile::parse_python("def a():\n    pass\n")),
            ("module", false)
        );
        assert_eq!(
            root_kind(ParsedFile::parse_typescript("const a: number = 1;", false)),
            ("program", false)
        );
        assert_eq!(
            root_kind(ParsedFile::parse_typescript("const a = <div />;", true)),
            ("program", false)
        );
        assert_eq!(
            root_kind(ParsedFile::parse_swift("func a() {}")),
            ("source_file", false)
        );
        assert_eq!(
            root_kind(ParsedFile::parse_java("class A { void a() {} }")),
            ("program", false)
        );
        assert_eq!(
            root_kind(ParsedFile::parse_lua("local function a() end")),
            ("chunk", false)
        );
    }

    #[test]
    fn parsed_file_keeps_variant_and_source() {
        let source = "fn a() {}";
        match ParsedFile::parse_rust(source) {
            Some(ParsedFile::Rust { source: kept, .. }) => assert_eq!(kept, source),
            _ => panic!("parse_rust must yield the Rust variant"),
        }
    }

    #[test]
    fn extract_dispatches_on_extension_and_emits_facts() {
        let facts = syntax::extract(
            "src/a.rs",
            "pub async fn load() -> Result<u8, String> { Ok(1) }\n",
        );
        assert_eq!(facts.functions_returning_result_string, ["load"]);

        let all = facts.all_facts("src/a.rs");
        let has = |predicate: &str| {
            all.iter()
                .any(|f| f.predicate == predicate && f.args == ["src/a.rs", "load"])
        };
        assert!(has("function_returns_result_string"), "{all:?}");
        assert!(has("function_is_public"), "{all:?}");
        assert!(has("function_is_async"), "{all:?}");
        assert!(SyntaxFacts::PREDICATES.contains(&"function_returns_result_string"));
    }

    #[test]
    fn extract_returns_empty_facts_for_unhandled_extensions() {
        assert_eq!(
            syntax::extract("notes.txt", "fn a() -> Result<(), String> {}"),
            SyntaxFacts::default()
        );
    }
}

mod diff_extract {
    use phronesis_mcp::diff_extract::{
        DiffFacts, extract, rust_test_block_keep_mask_for, strip_test_blocks,
    };

    use super::strings;

    #[test]
    fn a_write_reports_everything_as_added() {
        let facts = extract("src/a.rs", None, "use std::fs;\nfn one() {}\n");
        assert_eq!(facts.functions_added, ["one"]);
        assert_eq!(facts.imports_added, ["std::fs"]);
        assert!(facts.functions_removed.is_empty());
        assert!(facts.imports_removed.is_empty());
    }

    #[test]
    fn an_edit_reports_the_set_difference_both_ways() {
        let facts = extract(
            "pkg/a.py",
            Some("import os\ndef old():\n    pass\n"),
            "import sys\ndef new():\n    pass\n",
        );
        assert_eq!(
            facts,
            DiffFacts {
                functions_added: strings(&["new"]),
                functions_removed: strings(&["old"]),
                imports_added: strings(&["sys"]),
                imports_removed: strings(&["os"]),
            }
        );
    }

    #[test]
    fn unknown_extensions_yield_no_diff_facts() {
        assert_eq!(extract("a.txt", None, "fn one() {}"), DiffFacts::default());
    }

    #[test]
    fn rust_test_blocks_are_masked_line_by_line() {
        let src = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\nfn b() {}\n";
        assert_eq!(
            rust_test_block_keep_mask_for(src),
            [true, false, false, false, false, true]
        );
        assert_eq!(strip_test_blocks("a.rs", src), "fn a() {}\nfn b() {}");
        assert_eq!(strip_test_blocks("a.py", src), src);
    }
}

const RULES: &str = r#"{"rules":[{
  "id": "no-unwrap-in-src",
  "phase": "pre",
  "priority": 10,
  "conditions": [{"predicate": "new_content_contains", "args": ["unwrap"]}],
  "actions": [{"action_type": "constraint_violation", "params": ["Avoid unwrap in production source"]}]
}]}"#;

fn adr(id: &str, status: &str, enforces: &str, body: &str) -> String {
    format!(
        "---\nid: {id}\ndate: 2026-12-01\nstatus: {status}\nenforces: [{enforces}]\n---\n\n{body}\n"
    )
}

/// A project with one rule, two decisions, one guidance file, and a memory
/// directory passed explicitly so nothing reads the real home directory.
fn drift_fixture() -> (TempDir, TempDir) {
    let project = tempdir().expect("project");
    let memory = tempdir().expect("memory");
    let root = project.path();
    write(root, ".phronesis/rules.json", RULES);
    write(
        root,
        "docs/decisions/no-unwrap.md",
        &adr(
            "no-unwrap",
            "accepted",
            "no-unwrap-in-src",
            "Handle errors.",
        ),
    );
    write(
        root,
        "docs/decisions/orphan.md",
        &adr("orphan", "accepted", "", "Quarterly zebra migration."),
    );
    write(
        root,
        "CLAUDE.md",
        "- Avoid unwrap in production source\n- Never deploy zebras on fridays\n",
    );
    write(
        memory.path(),
        "tone.md",
        "---\nname: tone\ndescription: terse replies\nmetadata:\n  type: user\n---\nKeep it short.\n",
    );
    (project, memory)
}

mod decisions {
    use phronesis_mcp::decision_store;
    use phronesis_mcp::wiki::{
        self, CANONICAL_DECISIONS_REL, DecisionStatus, DuplicatePolicy, LEGACY_DECISIONS_REL,
    };
    use tempfile::tempdir;

    use super::{adr, write};

    #[test]
    fn decision_directory_constants_and_helpers_agree() {
        let root = tempdir().expect("root");
        assert_eq!(CANONICAL_DECISIONS_REL, "docs/decisions");
        assert_eq!(LEGACY_DECISIONS_REL, ".phronesis/wiki/decisions");
        assert_eq!(
            wiki::canonical_decisions_dir(root.path()),
            root.path().join(CANONICAL_DECISIONS_REL)
        );
        assert_eq!(
            wiki::legacy_decisions_dir(root.path()),
            root.path().join(LEGACY_DECISIONS_REL)
        );
        assert_eq!(
            wiki::default_wiki_dir(root.path()),
            root.path().join(".phronesis/wiki")
        );
    }

    #[test]
    fn a_scaffolded_adr_parses_and_resolves_from_the_creation_directory() {
        let root = tempdir().expect("root");
        let legacy = decision_store::creation_directory(root.path(), None).expect("dir");
        assert_eq!(legacy, wiki::legacy_decisions_dir(root.path()));

        std::fs::create_dir_all(wiki::canonical_decisions_dir(root.path())).expect("mkdir");
        let canonical = decision_store::creation_directory(root.path(), None).expect("dir");
        assert_eq!(canonical, wiki::canonical_decisions_dir(root.path()));

        write(&canonical, "a.md", &adr("a", "proposed", "r1", "Body."));
        let decision = wiki::parse_decision_file(&canonical.join("a.md")).expect("parse");
        assert_eq!(decision.frontmatter.id, "a");
        assert_eq!(decision.frontmatter.status, DecisionStatus::Proposed);
        assert_eq!(decision.frontmatter.status.as_str(), "proposed");
        assert_eq!(decision.frontmatter.enforces, ["r1"]);
        assert_eq!(decision.body.trim(), "Body.");

        let set = wiki::resolve_decisions(root.path(), None, DuplicatePolicy::Reject).expect("set");
        assert_eq!(set.decisions.len(), 1);
        assert!(set.conflicts.is_empty());
    }

    #[test]
    fn an_unknown_status_is_a_frontmatter_error() {
        let root = tempdir().expect("root");
        write(root.path(), "bad.md", &adr("bad", "draft", "", "Body."));
        let err = wiki::parse_decision_file(&root.path().join("bad.md")).expect_err("reject");
        assert!(matches!(err, wiki::WikiError::Frontmatter { .. }), "{err}");
    }

    #[test]
    fn the_canonical_copy_wins_a_differing_duplicate() {
        let root = tempdir().expect("root");
        write(
            &wiki::canonical_decisions_dir(root.path()),
            "a.md",
            &adr("a", "accepted", "", "New."),
        );
        write(
            &wiki::legacy_decisions_dir(root.path()),
            "a.md",
            &adr("a", "accepted", "", "Old."),
        );
        let set = wiki::resolve_decisions_lenient(root.path());
        assert_eq!(set.decisions.len(), 1);
        assert_eq!(set.decisions[0].body.trim(), "New.");
        assert_eq!(set.conflicts.len(), 1);
        assert_eq!(set.conflicts[0].id, "a");
    }

    #[test]
    fn an_explicit_store_override_is_relative_to_the_root() {
        let root = tempdir().expect("root");
        let explicit = std::path::Path::new("adr");
        assert_eq!(
            decision_store::CONFIG_PATH,
            ".phronesis/decision-store.json"
        );
        assert_eq!(
            decision_store::configured_directory(root.path()).expect("unconfigured"),
            None
        );
        assert_eq!(
            decision_store::override_directory(root.path(), Some(explicit)).expect("override"),
            Some(root.path().join("adr"))
        );
    }
}

mod drift {
    use phronesis_mcp::drift::{
        self, Availability, MissingReason, Source, SourceInputs, Verdict, render_json,
    };
    use phronesis_mcp::{claude_md_drift, memory_drift, wiki_drift};
    use tempfile::tempdir;

    use super::drift_fixture;

    #[test]
    fn claude_md_drift_scores_imperatives_against_rules() {
        let (project, _memory) = drift_fixture();
        let report = claude_md_drift::run(project.path()).expect("run");
        assert_eq!(report.items.len(), 2);
        assert_eq!(report.coverage_threshold, 0.15);

        let covered = &report.items[0];
        assert_eq!(covered.imperative, "Avoid unwrap in production source");
        let matched = covered.best_match.as_ref().expect("match");
        assert_eq!(matched.rule_id.as_str(), "no-unwrap-in-src");
        assert!(covered.similarity >= report.coverage_threshold);

        let uncovered = &report.items[1];
        assert_eq!(uncovered.imperative, "Never deploy zebras on fridays");
        assert!(uncovered.similarity < report.coverage_threshold);

        let discovered = claude_md_drift::run_discovered(project.path()).expect("discovered");
        assert_eq!(discovered.items.len(), 2);
        assert_eq!(discovered.items[0].guidance_paths, ["CLAUDE.md"]);
    }

    #[test]
    fn memory_drift_classifies_a_user_entry_as_personal() {
        let (project, memory) = drift_fixture();
        let report = memory_drift::run_with_dir(project.path(), memory.path()).expect("run");
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].entry.name, "tone");
        assert_eq!(report.items[0].entry.memory_type, "user");
        assert_eq!(report.items[0].bucket, memory_drift::Bucket::Personal);
    }

    #[test]
    fn wiki_drift_buckets_declared_and_orphan_decisions() {
        let (project, _memory) = drift_fixture();
        let report = wiki_drift::run(project.path()).expect("run");
        let bucket = |id: &str| {
            report
                .items
                .iter()
                .find(|i| i.decision.frontmatter.id == id)
                .expect("decision")
                .bucket
        };
        assert_eq!(bucket("no-unwrap"), wiki_drift::Bucket::Covered);
        assert_eq!(bucket("orphan"), wiki_drift::Bucket::Uncovered);
    }

    #[test]
    fn consolidated_drift_runs_every_source_over_one_fixture() {
        let (project, memory) = drift_fixture();
        let inputs = SourceInputs {
            project_root: project.path(),
            claude_md: None,
            memory_dir: Some(memory.path()),
            wiki_dir: None,
            suggest: false,
        };
        let report = drift::run_all(Source::ALL, &inputs, drift::DEFAULT_LIMIT);

        assert_eq!(report.totals.sources_present, 3);
        assert_eq!(report.totals.sources_missing, 1);
        assert_eq!(report.totals.sources_errored, 0);
        assert_eq!(report.totals.uncovered_total, 2);
        assert!(!report.truncated);

        let order: Vec<&str> = report.sources.iter().map(|r| r.source.as_str()).collect();
        assert_eq!(order, ["claude_md", "memory", "wiki", "code"]);
        assert_eq!(
            report.sources[3].availability,
            Availability::Missing {
                reason: MissingReason::NoGraph
            }
        );
        let wiki = &report.sources[2];
        assert_eq!(wiki.availability, Availability::Present { scanned: 2 });
        assert_eq!(wiki.items[0].subject, "orphan");
        assert_eq!(wiki.items[0].verdict, Verdict::Uncovered);
        assert!(wiki.items.iter().all(|i| i.suggestion.is_none()));

        let json: serde_json::Value = serde_json::from_str(&render_json(&report)).expect("json");
        assert!(json.is_object());
    }

    #[test]
    fn absent_corpora_are_reported_as_missing_not_errored() {
        let empty = tempdir().expect("empty");
        let no_memory = empty.path().join("no-memory");
        let inputs = SourceInputs {
            project_root: empty.path(),
            claude_md: None,
            memory_dir: Some(&no_memory),
            wiki_dir: None,
            suggest: false,
        };
        let report = drift::run_all(Source::ALL, &inputs, 1);
        assert_eq!(report.totals.sources_missing, 4);
        assert_eq!(report.totals.sources_errored, 0);
    }
}

const LIB_RS: &str = "pub fn safe_divide(a: u32, b: u32) -> u32 {
    a / b.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn divides() {
        assert_eq!(safe_divide(4, 2), 2);
    }
}
";

fn cargo_fixture() -> TempDir {
    let dir = tempdir().expect("project");
    write(
        dir.path(),
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(dir.path(), "src/lib.rs", LIB_RS);
    dir
}

mod graph {
    /// Every `pub` item `bindings`, `hydrate` and `sync` offered before the
    /// extraction. Compiling this is the assertion.
    #[allow(unused_imports)]
    mod facade_parity {
        use phronesis_mcp::graph::bindings::{
            BINDINGS_REL_PATH, BINDINGS_VERSION, Binding, BindingSet, BindingState, ReconcileStamp,
            bindings_path, extract, load, load_recovering, reconcile, reconcile_with, rule_hash,
            stale_rules, store_atomic,
        };
        use phronesis_mcp::graph::hydrate::{
            EDITED_FILE, GRAPH_RELATIONS, Hydration, graph_rule_ids, hydrate, needed_relations,
        };
        use phronesis_mcp::graph::sync::{
            Freshness, GRAPH_FORMAT, INDEX_REL_PATH, Index, PerFileResolution,
            RESOLUTION_STATS_REL_PATH, SaveOutcome, TRACKED_EXTENSIONS, check_freshness,
            deprecated_graph_rule_predicates, graph_file_unverified, hash_bytes, hash_content,
            index_path, load_index, load_resolution_stats, on_save, rebuild, reconcile_rules,
            record_from_disk, resolution_stats_path, save_index, save_resolution_stats,
        };
    }

    use phronesis_mcp::graph::bindings::{self, BindingSet, BindingState};
    use phronesis_mcp::graph::hydrate::GRAPH_RELATIONS;
    use phronesis_mcp::graph::model::{Edge, parse_jsonl, to_jsonl};
    use phronesis_mcp::graph::query::{Pattern, query};
    use phronesis_mcp::graph::sync::{self, Freshness};
    use phronesis_mcp::graph::{ownership, store};

    use super::{cargo_fixture, strings, write};

    #[test]
    fn edges_round_trip_and_become_attributed_facts() {
        let edge = Edge::base("defines_fn", &["src/a.rs", "rust:a::f"], "src/a.rs");
        let derived = Edge::derived("no_direct_test", &["rust:a::f"]);
        let (parsed, skipped) =
            parse_jsonl(&(to_jsonl(&[edge.clone(), derived.clone()]) + "junk\n"));
        assert_eq!(parsed, [edge.clone(), derived.clone()]);
        assert_eq!(skipped, 1);

        let fact = edge.to_fact();
        assert_eq!(fact.predicate, "defines_fn");
        assert_eq!(fact.args, edge.a);
        assert_eq!(fact.source.as_deref(), Some("graph:src/a.rs"));
        assert_eq!(
            derived.to_fact().source.as_deref(),
            Some("graph:structural")
        );
    }

    #[test]
    fn rebuild_is_fresh_and_queryable_by_bare_name() {
        let project = cargo_fixture();
        let root = project.path();
        sync::rebuild(root).expect("rebuild");

        assert_eq!(store::graph_path(root), root.join(".phronesis/graph.jsonl"));
        assert_eq!(sync::index_path(root), root.join(".phronesis/graph.index"));
        let index = sync::load_index(&sync::index_path(root)).expect("index");
        assert_eq!(sync::check_freshness(root, &index), Freshness::Fresh);

        let edges = store::load(&store::graph_path(root)).expect("load");
        let find = |tokens: &[&str]| query(&edges, &Pattern::parse(&strings(tokens)), 0);

        let defines = find(&["defines_fn", "src/lib.rs", "safe_divide"]);
        assert_eq!(defines.len(), 1, "{edges:?}");
        assert_eq!(defines[0].a[1], "rust:fixture::safe_divide");
        let tested = find(&["tested_by", "safe_divide", "*"]);
        assert_eq!(tested.len(), 1, "{edges:?}");
        assert!(tested[0].a[1].ends_with("::divides"), "{tested:?}");
        // A suffix that does not start at a `:` boundary is not a match.
        assert!(find(&["defines_fn", "*", "divide"]).is_empty());

        assert!(GRAPH_RELATIONS.contains(&"defines_fn"));
        assert!(GRAPH_RELATIONS.contains(&"tested_by"));

        write(root, "src/lib.rs", "pub fn changed() {}\n");
        assert_eq!(
            sync::check_freshness(root, &index),
            Freshness::Stale(strings(&["src/lib.rs"]))
        );
    }

    #[test]
    fn a_missing_graph_loads_as_empty() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(
            store::load(&store::graph_path(dir.path()))
                .expect("load")
                .is_empty()
        );
    }

    #[test]
    fn bindings_round_trip_through_their_atomic_store() {
        let dir = tempfile::tempdir().expect("dir");
        let path = bindings::bindings_path(dir.path());
        assert_eq!(path, dir.path().join(".phronesis/bindings.json"));
        assert_eq!(bindings::load(&path).expect("absent"), None);

        let set = BindingSet {
            generation: 7,
            bindings: vec![bindings::Binding {
                rule: "r".to_string(),
                rule_hash: "h".to_string(),
                symbol: "f".to_string(),
                bound_to: strings(&["rust:a::f"]),
                surviving: Vec::new(),
                relocated: Vec::new(),
                bound_at: 1,
                stale_at: Some(2),
                state: BindingState::Stale,
            }],
            ..BindingSet::default()
        };
        bindings::store_atomic(&path, &set).expect("store");
        assert_eq!(bindings::load(&path).expect("load"), Some(set));
    }

    #[test]
    fn ownership_is_disabled_until_configured() {
        let dir = tempfile::tempdir().expect("dir");
        assert_eq!(ownership::config::CONFIG_REL_PATH, ".phronesis/graph.toml");
        assert!(
            !ownership::config::load(dir.path())
                .expect("default")
                .enabled
        );
        let report = ownership::query::load(dir.path(), "*", 0).expect("report");
        assert_eq!(report.matched_functions, 0);
        assert!(report.functions.is_empty());
        assert!(ownership::OWNERSHIP_RELATIONS.contains(&ownership::CLONE_SITE));
    }

    #[test]
    fn the_java_grammar_loads_into_a_parser() {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&phronesis_mcp::graph::java::grammar::language())
            .expect("abi");
        let tree = parser.parse("record R(int a) {}", None).expect("parse");
        assert!(!tree.root_node().has_error());
    }
}

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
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
    assert!(status.status.success(), "git {args:?}: {status:?}");
}

mod coverage {
    use std::process::Command;

    use phronesis_mcp::coverage::region_map::{
        ChangedRegions, changed_regions_in, function_region_id, repo_relative_path,
    };
    use phronesis_mcp::coverage::{COVERAGE_FORMAT, CoverageIndex, HitRecord, select, store};
    use phronesis_mcp::graph::sync;
    use tempfile::tempdir;

    use super::{LIB_RS, cargo_fixture, git, write};

    const REGION: &str = "fn:src/lib.rs::safe_divide";

    #[test]
    fn paths_are_repo_relative_and_outside_paths_are_rejected() {
        let root = tempdir().expect("root");
        let abs = root.path().join("src/lib.rs");
        for input in ["src/lib.rs", "./src/../src/lib.rs", abs.to_str().unwrap()] {
            assert_eq!(
                repo_relative_path(root.path(), input).as_deref(),
                Some("src/lib.rs"),
                "{input}"
            );
        }
        assert_eq!(repo_relative_path(root.path(), "../elsewhere.rs"), None);
    }

    #[test]
    fn an_edited_body_line_flags_only_its_function() {
        let root = tempdir().expect("root");
        let old = "fn a() {\n    1;\n}\n\nfn b() {\n    2;\n}\n";
        let new = old.replace("    2;", "    3;");
        let regions = changed_regions_in(root.path(), "src/x.rs", old, &new).expect("map");
        assert_eq!(function_region_id("src/x.rs", "b"), "fn:src/x.rs::b");
        assert_eq!(regions.functions, ["fn:src/x.rs::b"]);
        assert!(regions.branches.is_empty());
        assert!(regions.files.is_empty());

        let whole = ChangedRegions::whole_file("src/x.rs");
        assert_eq!(whole.all().collect::<Vec<_>>(), ["file:src/x.rs"]);
    }

    fn hit(revision: &str) -> HitRecord {
        HitRecord {
            v: COVERAGE_FORMAT,
            kind: "hit".to_string(),
            test: "rust:fixture::tests::divides".to_string(),
            region: REGION.to_string(),
            file: "src/lib.rs".to_string(),
            start_line: 1,
            end_line: 3,
            hit_kind: "region".to_string(),
            revision: revision.to_string(),
            tool: "cargo-llvm-cov".to_string(),
        }
    }

    #[test]
    fn the_store_round_trips_validated_hits() {
        let root = tempdir().expect("root");
        assert_eq!(store::load_store(root.path()), store::StoreState::Missing);

        let revision = "a".repeat(40);
        let record = hit(&revision);
        store::validate_record(&record).expect("valid");
        let index = CoverageIndex {
            format: COVERAGE_FORMAT,
            revision: revision.clone(),
            imported_at: 1,
            tool: "cargo-llvm-cov".to_string(),
        };
        store::write_store(root.path(), std::slice::from_ref(&record), &index).expect("write");
        assert_eq!(store::load_hits(root.path()).expect("hits"), [record]);
        assert_eq!(store::load_index(root.path()), Some(index.clone()));
        assert!(!store::is_stale(&index, Some(&revision)));
        assert!(store::is_stale(&index, Some("b")));
        assert!(!store::is_stale(&index, None));

        std::fs::write(store::store_paths(root.path()).0, "").expect("tamper");
        assert!(matches!(
            store::load_store(root.path()),
            store::StoreState::Corrupt(_)
        ));
    }

    #[test]
    fn selection_joins_dynamic_hits_and_static_reach() {
        let project = cargo_fixture();
        let root = project.path();
        write(root, ".gitignore", ".phronesis/\n");
        git(root, &["init", "-q"]);
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "base"]);
        write(root, "src/lib.rs", &LIB_RS.replace("b.max(1)", "b.max(2)"));
        sync::rebuild(root).expect("rebuild");

        let head = Command::new("git")
            .current_dir(root)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("rev-parse");
        let head = String::from_utf8(head.stdout)
            .expect("utf8")
            .trim()
            .to_string();
        let index = CoverageIndex {
            format: COVERAGE_FORMAT,
            revision: head.clone(),
            imported_at: 1,
            tool: "cargo-llvm-cov".to_string(),
        };
        store::write_store(root, &[hit(&head)], &index).expect("write");

        let selection = select::select(root, Some("c1")).expect("select");
        assert_eq!(selection.change, "c1");
        assert_eq!(selection.changed_functions, [REGION]);
        assert!(selection.static_reach_available);
        assert_eq!(selection.coverage_note, None);
        let mut evidence: Vec<&str> = selection
            .tests
            .iter()
            .map(|t| t.evidence.as_str())
            .collect();
        evidence.sort_unstable();
        assert_eq!(evidence, ["coverage_observation", "static_reach"]);
        for test in &selection.tests {
            assert!(test.test.ends_with("tests::divides"), "{test:?}");
            assert_eq!(test.regions, [REGION]);
        }

        let json = select::to_json(&selection);
        assert_eq!(json["changed_functions"][0], REGION);
        assert!(select::render_table(&selection).contains("divides"));
    }
}

/// Every public item `phronesis_mcp::coverage` exposed before the extraction.
#[allow(unused_imports)]
mod coverage_facade_parity {

    mod collect_surface {
        use phronesis_mcp::coverage::collect::{
            LlvmCovDocument, check_clean_tree, collect_from_documents, dirty_tracked_paths,
            leaf_ident, list_tests, read_document, repo_rel, run_isolated, write_export,
        };
    }

    mod collect_java_surface {
        use phronesis_mcp::coverage::collect_java::{
            JavaRunner, collection_script, default_output, detect_runner, read_runner_arg,
            require_project,
        };
    }

    mod collect_js_surface {
        use phronesis_mcp::coverage::collect_js::{JsRunner, collection_script, detect_runner};
    }

    mod collect_lua_surface {
        use phronesis_mcp::coverage::collect_lua::{TOOL_LUACOV_BUSTED, collection_script};
    }

    mod collect_swift_surface {
        use phronesis_mcp::coverage::collect_swift::{
            CollectEntry, collection_entries, collection_script,
        };
    }

    mod hydrate_surface {
        use phronesis_mcp::coverage::hydrate::{
            CoverageFact, EditedFile, Hydration, HydrationInput, RELATIONS, facts_for_event,
            hydrate,
        };
    }

    mod import_surface {
        use phronesis_mcp::coverage::import::{
            ImportSummary, import_export, import_records, validate_record,
        };
    }

    mod jacoco_surface {
        use phronesis_mcp::coverage::jacoco::{
            JacocoSummary, TestSources, jacoco_to_sources, read_jacoco_dir,
        };
    }

    mod language_surface {
        use phronesis_mcp::coverage::language::{
            CoverageLanguage, FunctionSitesForPath, LANGUAGES, RenderCommandWithTool, go, java,
            language_for_path, language_for_test_id, lua, python, rust, swift, typescript,
        };
    }

    mod lcov_surface {
        use phronesis_mcp::coverage::lcov::{
            LcovDirSummary, LcovFile, LcovOptions, LcovSource, Manifest, Relativized, hit_sites,
            manifest_source_path, parse_lcov, records_from_lcov_dir,
            records_from_lcov_dir_with_options, records_from_sources, relativize, report_paths,
        };
    }

    mod pytest_surface {
        use phronesis_mcp::coverage::pytest::{
            collection_script, file_stem_for, graph_test_id, parse_collect_only,
        };
    }

    mod region_map_surface {
        use phronesis_mcp::coverage::region_map::{
            BranchSite, ChangedRegions, FunctionSite, MAX_REGION_ID_BYTES, REGION_MAP_MAX_BYTES,
            branch_region_id, changed_regions, changed_regions_in, extract_branch_sites,
            extract_function_sites, extract_function_sites_for, extract_function_sites_in,
            file_region_id, file_segment, function_region_id, is_qualified_region_id,
            python_function_sites, reference_matches, repo_relative_path,
        };
    }

    mod select_surface {
        use phronesis_mcp::coverage::select::{
            FileDiff, SelectedTest, Selection, changed_regions_from_diffs, render_json,
            render_table, select, to_json, working_tree_diffs,
        };
    }

    mod store_surface {
        use phronesis_mcp::coverage::store::{
            COVERAGE_FORMAT, CoverageIndex, HitRecord, RECOLLECT_HINT, StoreCorruption, StoreState,
            is_stale, load_hits, load_index, load_store, store_paths, validate_record, write_store,
        };
    }

    mod language_surface_nested {
        use phronesis_mcp::coverage::language::go::{LANGUAGE, function_sites, region_item};
        use phronesis_mcp::coverage::language::java::{
            is_one_liner, is_wanted_source, java_function_sites, render_command,
            render_command_with_tool,
        };
        use phronesis_mcp::coverage::language::lua::{lua_function_sites, runner_name};
        use phronesis_mcp::coverage::language::swift::{
            runner_native_name, selector_from_test_id, swift_function_sites,
        };
        use phronesis_mcp::coverage::language::typescript::{
            function_sites_for_path, typescript_function_sites,
        };
    }

    mod root_surface {
        use phronesis_mcp::coverage::{COVERAGE_FORMAT, CoverageIndex, HitRecord};
    }

    #[test]
    fn default_wired_region_mapping_sees_the_built_in_go_pack() {
        let root = tempfile::tempdir().expect("root");
        std::fs::write(root.path().join("go.mod"), "module example.invalid/m\n").expect("go.mod");
        let res = phronesis_mcp::coverage::region_map::changed_regions_in(
            root.path(),
            "a.go",
            "",
            "package m\n\nfunc F() int {\n    return 1\n}\n",
        );
        #[cfg(all(feature = "go-grammar", feature = "rhai"))]
        {
            let changed = res.expect("the facade supplies the Go pack");
            assert!(
                changed.functions[0].ends_with("::F"),
                "{:?}",
                changed.functions
            );
        }
        #[cfg(not(all(feature = "go-grammar", feature = "rhai")))]
        {
            let Err(err) = res else {
                panic!(
                    "without both go-grammar and rhai, Go coverage must report unavailable or unsupported"
                );
            };
            let msg = err.to_string();
            assert!(
                msg.contains("go-grammar") || msg.contains("rhai") || msg.contains("unsupported"),
                "unexpected error without go-grammar + rhai: {msg}"
            );
        }
    }
}
