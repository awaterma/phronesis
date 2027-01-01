//! Reading failures out of runner output, and telling code from layout.

use super::*;

fn changed(rel: &str, old: &str, new: &str) -> ChangedTests {
    ChangedTests::between(rel, old, new).expect("a test changed")
}

const TAX: &str = "#[test]\nfn tax() {\n    assert_eq!(shop::tax(1), 1);\n}\n";

#[test]
fn paths_play_the_role_their_name_says() {
    for (path, expected) in [
        ("src/lib.rs", Role::Source),
        ("scripts/check.py", Role::Source),
        ("src/latest.rs", Role::Source),
        ("src/contest/mod.rs", Role::Source),
        ("tests/a.rs", Role::Test),
        ("src/engine/tests.rs", Role::Test),
        ("pkg/test_tax.py", Role::Test),
        ("web/tax.test.ts", Role::Test),
        ("app/TaxTest.java", Role::Test),
        ("README.md", Role::Other),
        ("Cargo.toml", Role::Other),
        ("build.rs", Role::Other),
        ("node_modules/x/index.ts", Role::Other),
        (".phronesis/hook.py", Role::Other),
    ] {
        assert_eq!(role(path), expected, "{path}");
    }
}

#[test]
fn layout_and_comments_are_not_source_changes() {
    let old = "fn a() -> u8 { 1 }\n";
    assert!(!source_differs(
        "src/a.rs",
        old,
        "// why\nfn a() -> u8 {\n    1\n}\n"
    ));
    assert!(source_differs("src/a.rs", old, "fn a() -> u8 { 2 }\n"));
    assert!(source_differs("src/a.rs", old, ""));
    // Indentation is meaning in Python.
    let nested = "def a(x):\n    if x:\n        b()\n        c()\n";
    let moved = "def a(x):\n    if x:\n        b()\n    c()\n";
    assert!(source_differs("a.py", nested, moved));
    assert!(!source_differs("a.py", nested, &format!("# why\n{nested}")));
}

#[test]
fn only_new_or_different_tests_are_named() {
    let two = format!("{TAX}\n#[test]\nfn tip() {{}}\n");
    assert_eq!(changed("tests/a.rs", TAX, &two).names, ["tip"]);
    assert_eq!(changed("tests/a.rs", "", &two).names, ["tax", "tip"]);
    assert!(ChangedTests::between("tests/a.rs", &two, &format!("// note\n{two}")).is_none());
    assert!(ChangedTests::between("src/a.rs", "", "fn a() {}\n").is_none());
    // A changed helper can change what any test in the file checks.
    let helper = format!("fn rate() -> u8 {{ 5 }}\n{two}");
    assert_eq!(changed("tests/a.rs", &two, &helper).names, ["tax", "tip"]);
}

#[test]
fn a_failure_is_matched_by_whole_name() {
    let tests = changed("tests/a.rs", "", TAX);
    assert!(fails_by_name("test tax ... FAILED", &tests));
    assert!(fails_by_name("test billing::tax ... FAILED", &tests));
    for line in [
        "test tax ... ok",
        "test tax ... ignored",
        "test tax_rate ... FAILED",
        "test surtax ... FAILED",
        "        PASS [   0.004s] shop::a tax",
    ] {
        assert!(!fails_by_name(line, &tests), "{line}");
    }
}

#[test]
fn a_build_failure_counts_only_inside_the_changed_test() {
    let tests = changed("tests/a.rs", "", TAX);
    let at = |header: &str, place: &str| format!("{header}\n --> {place}\n  |\n");
    let missing = "error[E0425]: cannot find function `tax` in crate `shop`";
    assert!(fails_to_build(&at(missing, "tests/a.rs:3:22"), &tests));
    assert!(!fails_to_build(&at(missing, "src/lib.rs:3:22"), &tests));
    let typo = "error: expected one of `)`, found `{`";
    assert!(!fails_to_build(&at(typo, "tests/a.rs:2:9"), &tests));
    let unused = "warning: unused import";
    assert!(!fails_to_build(&at(unused, "tests/a.rs:1:5"), &tests));
}

#[test]
fn a_build_failure_beside_an_inline_test_does_not_count() {
    let source = format!("fn a() {{}}\n#[cfg(test)]\nmod checks {{\n{TAX}}}\n");
    let tests = changed("src/a.rs", "fn a() {}\n", &source);
    let error = |line: u32| format!("error[E0425]: cannot find\n --> src/a.rs:{line}:5\n");
    assert!(fails_to_build(&error(6), &tests));
    assert!(!fails_to_build(&error(1), &tests));
}
