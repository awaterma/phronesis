use phronesis_coverage::HitRecord;

use super::*;
use super::{observation_record_eligible, path_batches};
fn hit(tool: &str) -> HitRecord {
    HitRecord {
        v: 1,
        kind: "hit".into(),
        test: "rust:example#test:unit::runs".into(),
        region: "fn:src/lib.rs::crate::run".into(),
        file: "src/lib.rs".into(),
        start_line: 1,
        end_line: 1,
        hit_kind: "region".into(),
        revision: "0123456789abcdef0123456789abcdef01234567".into(),
        tool: tool.into(),
    }
}

#[test]
fn rejects_records_collected_without_a_trusted_manifest() {
    assert!(!observation_record_eligible(&hit("cargo+unverified")));
}

#[test]
fn git_output_batches_stay_below_a_small_pipe_budget() {
    let paths = (0..128)
        .map(|index| format!("src/file-{index:03}.rs"))
        .collect::<Vec<_>>();
    for batch in path_batches(&paths) {
        let names_bytes = batch.iter().map(String::len).sum::<usize>();
        let estimated_ls_tree_bytes = names_bytes + batch.len() * 96;
        assert!(batch.len() <= 8, "metadata rows must remain bounded");
        assert!(names_bytes <= 1024, "path bytes must remain bounded");
        assert!(
            estimated_ls_tree_bytes < 4096,
            "ls-tree output must fit below a conservative pipe capacity"
        );
    }
}

#[cfg(test)]
mod graph_integrity_tests {
    use std::fs;

    use tempfile::TempDir;

    use super::{FunctionStatus, GraphStatus, query};

    fn fresh_fixture() -> TempDir {
        let root = TempDir::new().expect("fixture tempdir");
        fs::create_dir_all(root.path().join("src")).expect("src directory");
        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname = \"evidence_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("manifest");
        fs::write(root.path().join("src/lib.rs"), "pub fn target() {}\n").expect("source");
        crate::graph::sync::rebuild(root.path()).expect("build graph");
        root
    }

    #[test]
    fn missing_graph_is_unavailable() {
        let root = TempDir::new().expect("fixture tempdir");
        let report = query(root.path(), "rust:missing::function");
        assert_eq!(report.graph.status, GraphStatus::Unavailable);
        assert_eq!(report.function_status, FunctionStatus::Unknown);
        assert!(report.evidence.is_empty());
    }

    #[test]
    fn rejects_malformed_graph_even_when_its_index_hash_matches() {
        let root = fresh_fixture();
        let index_path = root.path().join(crate::graph::sync::INDEX_REL_PATH);
        let mut index = crate::graph::sync::load_index(&index_path).expect("load index");
        fs::write(
            root.path().join(crate::graph::store::GRAPH_REL_PATH),
            "{broken\n",
        )
        .expect("damage graph records");
        index.entries.insert(
            crate::graph::store::GRAPH_REL_PATH.into(),
            crate::graph::sync::hash_bytes(b"{broken\n"),
        );
        crate::graph::sync::save_index(&index_path, &index).expect("update graph file hash");

        let report = query(root.path(), "rust:evidence_fixture::target");
        assert_eq!(report.graph.status, GraphStatus::Unavailable);
        assert_eq!(report.function_status, FunctionStatus::Unknown);
        assert!(report.evidence.is_empty());
    }
}

#[cfg(test)]
#[path = "tests/nonproduction_absence_tests.rs"]
mod nonproduction_absence_tests;

#[cfg(test)]
mod graph_failure_store_status_tests {
    use std::fs;
    use std::fs::OpenOptions;
    use std::process::Command;

    use fs2::FileExt;
    use phronesis_coverage::{
        CoverageIndex, HitRecord, region_map::extract_rust_region_sites, store,
    };
    use tempfile::TempDir;

    use super::{CoverageStatus, FunctionStatus, GraphStatus, query};

    fn git(root: &TempDir, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(root.path())
            .output()
            .expect("git command");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn stale_or_missing_graph_reports_current_store_without_matching_rows() {
        let root = TempDir::new().expect("fixture tempdir");
        fs::create_dir_all(root.path().join("src")).expect("src");
        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname = \"evidence_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("manifest");
        let target_source = "pub fn target() {}\n";
        fs::write(root.path().join("src/lib.rs"), target_source).expect("target source");
        fs::write(root.path().join("src/other.rs"), "pub fn unrelated() {}\n")
            .expect("unrelated source");
        git(&root, &["init", "-q"]);
        git(&root, &["add", "Cargo.toml", "src/lib.rs", "src/other.rs"]);
        git(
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
        let revision = git(&root, &["rev-parse", "HEAD"]);
        crate::graph::sync::rebuild(root.path()).expect("graph");
        let edges = crate::graph::store::load(&crate::graph::store::graph_path(root.path()))
            .expect("edges");
        let function = edges
            .iter()
            .find(|edge| {
                edge.p == "defines_fn"
                    && edge
                        .a
                        .get(1)
                        .is_some_and(|identity| identity.ends_with("::target"))
            })
            .and_then(|edge| edge.a.get(1))
            .expect("target identity")
            .clone();
        let site = extract_rust_region_sites(target_source)
            .expect("source regions")
            .0
            .remove(0);
        store::write_store(
            root.path(),
            &[HitRecord {
                v: 1,
                kind: "hit".into(),
                test: "rust:evidence_fixture#test:unit::target".into(),
                region: site.region_id("src/lib.rs"),
                file: "src/lib.rs".into(),
                start_line: site.start_line,
                end_line: site.end_line,
                hit_kind: "region".into(),
                revision: revision.clone(),
                tool: "cargo".into(),
            }],
            &CoverageIndex {
                format: 1,
                revision: revision.clone(),
                imported_at: 1,
                tool: "cargo".into(),
            },
        )
        .expect("current coverage store");

        fs::write(
            root.path().join("src/other.rs"),
            "pub fn unrelated() { let _ = 1; }\n",
        )
        .expect("change unrelated source only");
        let stale = query(root.path(), &function);
        assert_eq!(stale.graph.status, GraphStatus::Stale);
        assert_eq!(stale.function_status, FunctionStatus::Unknown);
        assert_eq!(stale.coverage.status, CoverageStatus::Current);
        assert_eq!(stale.coverage.revision.as_deref(), Some(revision.as_str()));
        assert!(
            stale.evidence.is_empty(),
            "untrusted graph must not match the stored hit"
        );

        fs::remove_file(crate::graph::store::graph_path(root.path())).expect("remove graph");
        fs::remove_file(root.path().join(crate::graph::sync::INDEX_REL_PATH))
            .expect("remove index");
        let missing_graph = query(root.path(), &function);
        assert_eq!(missing_graph.graph.status, GraphStatus::Unavailable);
        assert_eq!(missing_graph.function_status, FunctionStatus::Unknown);
        assert_eq!(missing_graph.coverage.status, CoverageStatus::Current);
        assert_eq!(
            missing_graph.coverage.revision.as_deref(),
            Some(revision.as_str())
        );
        assert!(missing_graph.evidence.is_empty());
    }

    #[test]
    fn missing_graph_and_store_report_independent_missing_statuses() {
        let root = TempDir::new().expect("fixture tempdir");
        let report = query(root.path(), "rust:missing::function");
        assert_eq!(report.graph.status, GraphStatus::Unavailable);
        assert_eq!(report.function_status, FunctionStatus::Unknown);
        assert_eq!(report.coverage.status, CoverageStatus::Missing);
        assert!(report.coverage.revision.is_none());
        assert!(report.evidence.is_empty());
    }

    #[test]
    fn corrupt_and_busy_stores_remain_visible_without_a_trusted_graph() {
        let root = TempDir::new().expect("fixture tempdir");
        let index = CoverageIndex {
            format: 1,
            revision: "0".repeat(40),
            imported_at: 1,
            tool: "fixture".into(),
        };
        store::write_store(root.path(), &[], &index).expect("initial store");
        let (records, _) = store::store_paths(root.path());
        fs::write(&records, "not valid coverage json\\n").expect("corrupt records");
        let corrupt = query(root.path(), "rust:missing::function");
        assert_eq!(corrupt.graph.status, GraphStatus::Unavailable);
        assert_eq!(corrupt.function_status, FunctionStatus::Unknown);
        assert_eq!(corrupt.coverage.status, CoverageStatus::Corrupt);
        assert!(corrupt.coverage.revision.is_none());
        assert!(corrupt.evidence.is_empty());

        store::write_store(root.path(), &[], &index).expect("restore valid store");
        fs::write(&records, "{torn record\n").expect("leave a transient record mismatch");
        let lock_path = root.path().join(".phronesis/coverage.lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(lock_path)
            .expect("coverage lock");
        lock.lock_exclusive().expect("hold coverage lock");
        let busy = query(root.path(), "rust:missing::function");
        assert_eq!(busy.graph.status, GraphStatus::Unavailable);
        assert_eq!(busy.function_status, FunctionStatus::Unknown);
        assert_eq!(busy.coverage.status, CoverageStatus::Busy);
        assert!(busy.coverage.revision.is_none());
        assert!(busy.evidence.is_empty());
        FileExt::unlock(&lock).expect("release coverage lock");
    }
}

#[cfg(test)]
mod static_fixture_tests {
    use std::fs;
    use std::process::Command;

    use phronesis_coverage::{CoverageIndex, store};
    use tempfile::TempDir;

    use super::{CoverageStatus, EvidenceKind, FunctionStatus, production_without_test, query};

    fn git(root: &TempDir, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(root.path())
            .output()
            .expect("git command");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn observation_matching_only_receives_functions_without_static_evidence() {
        let root = TempDir::new().expect("fixture tempdir");
        fs::create_dir_all(root.path().join("src")).expect("src");
        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname = \"evidence_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("manifest");
        fs::write(
            root.path().join("src/lib.rs"),
            "pub fn covered() {}\npub fn uncovered() {}\n#[cfg(test)] mod tests { #[test] fn calls_covered() { super::covered(); } }\n",
        )
        .expect("source");
        git(&root, &["init", "-q"]);
        git(&root, &["add", "Cargo.toml", "src/lib.rs"]);
        git(
            &root,
            &[
                "-c",
                "user.name=hydration",
                "-c",
                "user.email=hydration@example.invalid",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        );
        let revision = git(&root, &["rev-parse", "HEAD"]);
        crate::graph::sync::rebuild(root.path()).expect("build graph");
        store::write_store(
            root.path(),
            &[],
            &CoverageIndex {
                format: 1,
                revision,
                imported_at: 1,
                tool: "cargo".into(),
            },
        )
        .expect("write current empty coverage store");

        let edges =
            crate::graph::store::load(&root.path().join(crate::graph::store::GRAPH_REL_PATH))
                .expect("edges");
        let covered = edges
            .iter()
            .find(|edge| {
                edge.p == "defines_fn" && edge.a.get(1).is_some_and(|id| id.ends_with("::covered"))
            })
            .and_then(|edge| edge.a.get(1))
            .expect("covered function")
            .clone();
        let uncovered = edges
            .iter()
            .find(|edge| {
                edge.p == "defines_fn"
                    && edge.a.get(1).is_some_and(|id| id.ends_with("::uncovered"))
            })
            .and_then(|edge| edge.a.get(1))
            .expect("uncovered function")
            .clone();

        assert_eq!(
            query(root.path(), &uncovered).coverage.status,
            CoverageStatus::Current,
            "precondition: use a verified current empty store"
        );
        super::reset_observation_targets();
        let absence = production_without_test(root.path());
        assert!(!absence.contains(&covered));
        assert!(absence.contains(&uncovered));
        assert_eq!(
            super::observation_targets(),
            vec![uncovered],
            "statically covered functions should not reach observation matching"
        );
    }

    #[test]
    fn query_and_absence_share_current_static_evidence() {
        let root = TempDir::new().expect("fixture tempdir");
        fs::create_dir_all(root.path().join("src")).expect("src directory");
        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname = \"evidence_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("manifest");
        fs::write(
            root.path().join("src/lib.rs"),
            "pub fn covered() {}\npub fn uncovered() {}\n#[cfg(test)] mod tests { #[test] fn calls_covered() { super::covered(); } }\n",
        )
        .expect("source");
        crate::graph::sync::rebuild(root.path()).expect("build graph");
        let edges =
            crate::graph::store::load(&root.path().join(crate::graph::store::GRAPH_REL_PATH))
                .expect("read fresh graph");
        let function = |leaf: &str| {
            edges
                .iter()
                .find(|edge| {
                    edge.p == "defines_fn"
                        && edge
                            .a
                            .get(1)
                            .is_some_and(|id| id.rsplit("::").next() == Some(leaf))
                })
                .and_then(|edge| edge.a.get(1))
                .expect("fixture function identity")
                .clone()
        };
        let covered = function("covered");
        let uncovered = function("uncovered");

        let report = query(root.path(), &covered);
        assert_eq!(report.function_status, FunctionStatus::Known);
        assert_eq!(report.coverage.status, super::CoverageStatus::Missing);
        assert!(
            report
                .evidence
                .iter()
                .any(|row| row.kind == EvidenceKind::Direct)
        );
        assert!(
            report
                .evidence
                .iter()
                .any(|row| row.kind == EvidenceKind::StaticReach)
        );
        let absence = production_without_test(root.path());
        assert!(!absence.contains(&covered));
        assert!(absence.contains(&uncovered));
    }
}

#[cfg(test)]
#[path = "tests/observation_identity_tests.rs"]
mod observation_identity_tests;

#[cfg(test)]
mod coverage_store_state_tests {
    use std::fs;
    use std::fs::OpenOptions;
    use std::process::Command;

    use fs2::FileExt;
    use phronesis_coverage::{
        CoverageIndex, HitRecord, region_map::extract_rust_region_sites, store,
    };
    use tempfile::TempDir;

    use super::{CoverageStatus, EvidenceKind, query};

    fn git(root: &TempDir, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(root.path())
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn stale_busy_and_corrupt_stores_never_emit_observations() {
        let root = TempDir::new().expect("fixture tempdir");
        fs::create_dir_all(root.path().join("src")).expect("src");
        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname = \"state_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("manifest");
        let source = "pub fn target() {}\n";
        fs::write(root.path().join("src/lib.rs"), source).expect("source");
        git(&root, &["init", "-q"]);
        git(&root, &["config", "--local", "user.name", "resolver"]);
        git(
            &root,
            &[
                "config",
                "--local",
                "user.email",
                "resolver@example.invalid",
            ],
        );
        git(&root, &["add", "Cargo.toml", "src/lib.rs"]);
        git(&root, &["commit", "-q", "-m", "fixture"]);
        let revision = git(&root, &["rev-parse", "HEAD"]);
        crate::graph::sync::rebuild(root.path()).expect("graph");
        let edges =
            crate::graph::store::load(&root.path().join(crate::graph::store::GRAPH_REL_PATH))
                .expect("edges");
        let function = edges
            .iter()
            .find(|edge| edge.p == "defines_fn")
            .and_then(|edge| edge.a.get(1))
            .expect("function")
            .clone();
        let site = extract_rust_region_sites(source)
            .expect("regions")
            .0
            .remove(0);
        let hit = HitRecord {
            v: 1,
            kind: "hit".into(),
            test: "rust:state_fixture#test:unit::target".into(),
            region: site.region_id("src/lib.rs"),
            file: "src/lib.rs".into(),
            start_line: site.start_line,
            end_line: site.end_line,
            hit_kind: "region".into(),
            revision: revision.clone(),
            tool: "cargo".into(),
        };
        store::write_store(
            root.path(),
            &[hit],
            &CoverageIndex {
                format: 1,
                revision,
                imported_at: 1,
                tool: "cargo".into(),
            },
        )
        .expect("coverage store");

        let current = query(root.path(), &function);
        assert!(
            current
                .evidence
                .iter()
                .any(|row| row.kind == EvidenceKind::Observed)
        );
        fs::write(root.path().join("README.md"), "new revision\n").expect("readme");
        git(&root, &["add", "README.md"]);
        git(&root, &["commit", "-q", "-m", "unrelated revision"]);
        let stale = query(root.path(), &function);
        assert_eq!(stale.graph.status, super::GraphStatus::Current);
        assert_eq!(stale.coverage.status, CoverageStatus::Stale);
        assert!(
            !stale
                .evidence
                .iter()
                .any(|row| row.kind == EvidenceKind::Observed)
        );

        let (records, _index_path) = store::store_paths(root.path());
        fs::write(records, "{torn record\n").expect("damage records");
        let lock_path = root.path().join(".phronesis/coverage.lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(lock_path)
            .expect("coverage lock");
        lock.lock_exclusive().expect("hold coverage lock");
        let busy = query(root.path(), &function);
        assert_eq!(busy.coverage.status, CoverageStatus::Busy);
        assert!(
            !busy
                .evidence
                .iter()
                .any(|row| row.kind == EvidenceKind::Observed)
        );
        FileExt::unlock(&lock).expect("release coverage lock");
        let corrupt = query(root.path(), &function);
        assert_eq!(corrupt.coverage.status, CoverageStatus::Corrupt);
        assert!(
            !corrupt
                .evidence
                .iter()
                .any(|row| row.kind == EvidenceKind::Observed)
        );
    }
}

#[cfg(test)]
mod binary_reach_tests {
    use std::fs;

    use tempfile::TempDir;

    use super::{EvidenceKind, production_without_test, query};

    #[test]
    fn binary_closure_is_shared_for_many_functions_and_keeps_direct_kind() {
        const FANOUT: usize = 64;
        let root = TempDir::new().expect("fixture tempdir");
        fs::create_dir_all(root.path().join("src")).expect("src");
        fs::create_dir_all(root.path().join("tests")).expect("tests");
        fs::write(root.path().join("Cargo.toml"), "[package]\nname = \"evidence_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[[bin]]\nname = \"runner\"\npath = \"src/main.rs\"\n").expect("manifest");
        let mut library = String::new();
        let mut main = String::from("fn main() {\n");
        for n in 0..FANOUT {
            library.push_str(&format!("pub fn target_{n}() {{}}\n"));
            main.push_str(&format!("    evidence_fixture::target_{n}();\n"));
        }
        main.push_str("}\n");
        fs::write(root.path().join("src/lib.rs"), library).expect("library");
        fs::write(root.path().join("src/main.rs"), main).expect("binary");
        fs::write(root.path().join("tests/cli.rs"), "use std::process::Command;\n#[test] fn launches() { let _ = Command::new(env!(\"CARGO_BIN_EXE_runner\")).status(); }\n#[test] fn direct_and_launches() { evidence_fixture::target_0(); let _ = Command::new(env!(\"CARGO_BIN_EXE_runner\")).status(); }\n").expect("tests");
        crate::graph::sync::rebuild(root.path()).expect("graph");

        for n in [0, 31, 63] {
            let identity = format!("rust:evidence_fixture::target_{n}");
            let report = query(root.path(), &identity);
            assert!(
                report
                    .evidence
                    .iter()
                    .any(|row| row.kind == EvidenceKind::BinaryReach),
                "target {n}"
            );
            if n == 0 {
                assert!(
                    report
                        .evidence
                        .iter()
                        .any(|row| row.kind == EvidenceKind::Direct)
                );
            }
        }
        let absence = production_without_test(root.path());
        for n in 0..FANOUT {
            assert!(
                !absence.contains(&format!("rust:evidence_fixture::target_{n}")),
                "binary-reached target {n}"
            );
        }
    }
}

#[cfg(test)]
mod language_site_identity_tests {
    use std::collections::BTreeSet;

    use phronesis_coverage::region_map::{FunctionSite, extract_function_sites_for};

    use super::super::map_site_targets;

    fn site(item_path: &str) -> (FunctionSite, Option<String>) {
        (
            FunctionSite {
                item_path: item_path.to_string(),
                start_line: 1,
                body_start_line: 1,
                end_line: 2,
            },
            None,
        )
    }

    #[test]
    fn go_escaped_sites_keep_receivers_and_free_functions_distinct() {
        let functions = [
            "go:go::example.invalid/cov%3A%3Acalc::A::Read",
            "go:go::example.invalid/cov%3A%3Acalc::B::Read",
            "go:go::example.invalid/cov%3A%3Acalc::Read",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<BTreeSet<_>>();
        let sites = functions
            .iter()
            .map(|function| site(&crate::coverage::language::go::region_item(function)))
            .collect::<Vec<_>>();
        let mapped = map_site_targets("calc.go", "ignored", &sites, &functions);
        assert_eq!(mapped.len(), 3);
        for function in functions {
            let region_item = crate::coverage::language::go::region_item(&function);
            assert_eq!(mapped.get(&region_item), Some(&function));
        }
    }

    #[test]
    fn lua_dot_qualified_graph_id_matches_region_scope() {
        let source = "local Item = {}\nfunction Item.credit() return 7 end\nfunction notify() return false end\n";
        let sites = extract_function_sites_for("lua/item.lua", source)
            .expect("parse Lua sites")
            .into_iter()
            .map(|site| (site, None))
            .collect::<Vec<_>>();
        let functions = [
            "lua:project::lua::item.Item.credit",
            "lua:project::lua::item.notify",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<BTreeSet<_>>();
        let mapped = map_site_targets("lua/item.lua", "lua:project::lua::item", &sites, &functions);
        assert_eq!(mapped.len(), 2, "both named Lua sites must resolve");
        assert!(
            mapped
                .values()
                .any(|function| function.ends_with(".Item.credit"))
        );
        assert!(
            mapped
                .values()
                .any(|function| function.ends_with(".notify"))
        );
    }

    #[test]
    fn overloaded_java_source_sites_are_ambiguous_before_hits() {
        let source = "package demo; class Invoice { int credit() { return 1; } int credit(int n) { return n; } }";
        let sites = extract_function_sites_for("Invoice.java", source)
            .expect("parse Java sites")
            .into_iter()
            .map(|site| (site, None))
            .collect::<Vec<_>>();
        let functions = BTreeSet::from(["java:project::demo::Invoice::credit".to_string()]);
        let mapped = map_site_targets("Invoice.java", "java:project::demo", &sites, &functions);
        assert!(
            mapped.is_empty(),
            "an observed overload cannot mask its sibling"
        );
    }

    #[test]
    fn one_java_site_maps_and_keeps_its_region_ordinal() {
        let sites = vec![site("Invoice::credit.2")];
        let functions = BTreeSet::from(["java:project::demo::Invoice::credit".to_string()]);
        let mapped = map_site_targets("Invoice.java", "java:project::demo", &sites, &functions);
        assert_eq!(
            mapped.get("Invoice::credit.2"),
            Some(&"java:project::demo::Invoice::credit".to_string())
        );
    }
}
