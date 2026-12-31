use super::*;
use crate::store::{COVERAGE_FORMAT, CoverageIndex, HitRecord, write_store};
use std::process::Command;

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=selector-test",
            "-c",
            "user.email=selector-test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git command");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write_hit(root: &Path, revision: &str, tool: &str) {
    let record = HitRecord {
        v: COVERAGE_FORMAT,
        kind: "hit".into(),
        test: "typescript:ts-store#test:store.test.ts::tests::store.test::Store loads".into(),
        region: "fn:src/store.ts::Store::load".into(),
        file: "src/store.ts".into(),
        start_line: 2,
        end_line: 4,
        hit_kind: "region".into(),
        revision: revision.to_string(),
        tool: tool.to_string(),
    };
    let index = CoverageIndex {
        format: COVERAGE_FORMAT,
        revision: revision.to_string(),
        imported_at: 1,
        tool: tool.to_string(),
    };
    write_store(root, &[record], &index).expect("write test coverage");
}

#[test]
fn unverified_runner_hints_render_without_filling_the_coverage_gap() {
    let root = tempfile::tempdir().expect("fixture root");
    std::fs::create_dir_all(root.path().join("src")).expect("source directory");
    std::fs::create_dir_all(root.path().join("tests")).expect("test directory");
    std::fs::write(
        root.path().join("package.json"),
        r#"{"name":"ts-store","private":true}"#,
    )
    .expect("package manifest");
    let initial = r#"export class Store {
  load(): string {
    return "value";
  }
}
"#;
    std::fs::write(root.path().join("src/store.ts"), initial).expect("source");
    std::fs::write(
        root.path().join("tests/store.test.ts"),
        r#"import { expect, it } from "vitest";
import { Store } from "../src/store";

it("Store loads", () => {
  expect(new Store().load()).toBe("value");
});
"#,
    )
    .expect("test source");
    git(root.path(), &["init", "-q"]);
    git(
        root.path(),
        &["add", "package.json", "src/store.ts", "tests/store.test.ts"],
    );
    git(root.path(), &["commit", "-qm", "initial fixture"]);
    phronesis_graph::sync::rebuild(root.path()).expect("initial graph");

    std::fs::write(
        root.path().join("src/store.ts"),
        initial.replace("value", "changed"),
    )
    .expect("change source");
    let revision = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(root.path())
            .output()
            .expect("git HEAD")
            .stdout,
    )
    .expect("git output utf8");
    let revision = revision.trim();
    let region = "fn:src/store.ts::Store::load";

    for (tool, command) in [
        (
            "c8+vitest+unverified",
            "npx vitest run 'tests/store.test.ts' -t '^Store loads$'",
        ),
        (
            "istanbul+jest+unverified",
            "npx jest --runTestsByPath 'tests/store.test.ts' -t '^Store loads$'",
        ),
        (
            "c8+node+unverified",
            "node --test --test-name-pattern='^Store loads$' 'tests/store.test.ts'",
        ),
    ] {
        write_hit(root.path(), revision, tool);
        let selection = select(root.path(), None).expect("select known runner");
        assert!(
            selection
                .functions_without_dynamic_evidence
                .iter()
                .any(|item| item == region),
            "unverified hit removed the coverage gap for {tool}: {selection:?}"
        );
        let selected = selection
            .tests
            .iter()
            .find(|item| {
                item.test
                    == "typescript:ts-store#test:store.test.ts::tests::store.test::Store loads"
            })
            .expect("test is available for rerun");
        assert_eq!(selected.command.as_deref(), Some(command), "tool {tool}");
    }

    write_hit(root.path(), revision, "coverage.py+unverified");
    let selection = select(root.path(), None).expect("select unknown runner");
    assert!(
        selection
            .functions_without_dynamic_evidence
            .iter()
            .any(|item| item == region),
        "unknown runner hit removed the coverage gap: {selection:?}"
    );
    let selected = selection
        .tests
        .iter()
        .find(|item| {
            item.test == "typescript:ts-store#test:store.test.ts::tests::store.test::Store loads"
        })
        .expect("test still has a selection row");
    assert_eq!(selected.command, None, "unsupported tools remain unknown");
}
