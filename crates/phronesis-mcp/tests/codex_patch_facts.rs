//! The facts a Codex `apply_patch` gives rules to match on, through the real
//! binary.
//!
//! The Codex adapter once derived only text patterns from a patch, so every
//! starter rule built on a syntax fact (`.unwrap()` in Rust, a bare `except:`
//! in Python, `any` in TypeScript) was installed and never fired. The first
//! test holds the two hosts to the same rules for the same new file.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

fn phr(root: &Path, args: &[&str], stdin: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
        .args(args)
        .current_dir(root)
        .env("PHRONESIS_PROJECT_ROOT", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn phr-mcp");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait for phr-mcp");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write file");
}

fn project(rules: Value) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    write(
        dir.path(),
        ".phronesis/rules.json",
        &json!({ "rules": rules }).to_string(),
    );
    dir
}

fn starter_project(pack: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    phr(dir.path(), &["init", "--packs", pack], "");
    assert!(dir.path().join(".phronesis/rules.json").exists());
    dir
}

fn rule(id: &str, phase: &str, when: Value) -> Value {
    json!({"id": id, "phase": phase, "when": when, "then": {"warn": id}})
}

fn codex(root: &Path, event: &str, tool: &str, command: &str) -> String {
    let payload = json!({
        "hook_event_name": event, "session_id": "s", "turn_id": "t",
        "tool_use_id": "u", "tool_name": tool, "tool_response": "ok",
        "tool_input": {"command": command},
    });
    phr(root, &["codex-hook"], &payload.to_string())
}

fn pre(root: &Path, body: &str) -> String {
    let patch = format!("*** Begin Patch\n{body}*** End Patch\n");
    codex(root, "PreToolUse", "apply_patch", &patch)
}

fn post(root: &Path, body: &str) -> String {
    let patch = format!("*** Begin Patch\n{body}*** End Patch\n");
    codex(root, "PostToolUse", "apply_patch", &patch)
}

fn add_file(path: &str, text: &str) -> String {
    let lines: String = text.lines().map(|line| format!("+{line}\n")).collect();
    format!("*** Add File: {path}\n{lines}")
}

/// `(phase, rule)` for every rule the action log says fired.
fn fired(root: &Path) -> BTreeSet<(String, String)> {
    fs::read_to_string(root.join(".phronesis/log.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .flat_map(|entry| {
            let phase = entry["phase"].as_str().unwrap_or_default().to_string();
            entry["consequences"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(move |c| {
                    let id = c["rule_id"].as_str().unwrap_or_default().to_string();
                    (phase.clone(), id)
                })
        })
        .collect()
}

const RUST: &str = r#"pub fn a(v: &String, w: &Vec<u8>, a: u8, b: u8, c: u8, d: u8, e: u8, f: u8) -> Result<u8, String> {
    let x = v.parse::<u8>().unwrap();
    dbg!(x);
    if x == 1 { panic!("no") }
    if x == 2 { todo!() }
    if x == 3 { unimplemented!() }
    v.parse::<u8>().expect("");
    Ok(x)
}
pub fn b(x: &Box<u8>) {}
#![deny(warnings)]
struct G;
impl Drop for G { fn drop(&mut self) { panic!("x") } }
impl std::ops::Deref for G { type Target = u8; fn deref(&self) -> &u8 { &0 } }
async fn z() { std::thread::sleep(std::time::Duration::from_secs(1)); }
#[test]
fn t() { let a = 1; }
// cargo build
"#;

const PYTHON: &str = "import requests
DATA = requests.get('http://x')
def f(a=[]):
    print(a)
    if a is 1:
        pass
    try:
        g()
    except Exception:
        pass
    try:
        g()
    except:
        raise
";

const PYTHON_PATTERNS: &str = "class A(B, C):
    items = []
    def __new__(cls):
        return None
def f(x):
    global Y
    Y = 1
    globals()['a'] = 1
    T = type('T', (), {})
    return x == None
";

const TYPESCRIPT: &str = "// @ts-ignore
export function f(a: any, b: number, c: number, d: number, e: number, g: number, h: number) {
  console.log(a);
}
";

const SWIFT: &str = "func f(x: Any) throws { let a = try! g(); let b = x as! Int; let c = d! }\n";

#[test]
fn starter_rules_fire_for_a_codex_patch_as_they_do_for_a_claude_write() {
    for (pack, path, source, at_least) in [
        ("rust", "src/a.rs", RUST, 17),
        ("python", "src/a.py", PYTHON, 6),
        ("python-patterns", "src/a.py", PYTHON_PATTERNS, 6),
        ("typescript", "src/a.ts", TYPESCRIPT, 3),
        ("swift", "src/a.swift", SWIFT, 4),
        (
            "rhai",
            "src/a.rs",
            "fn f(e: &Engine) { e.eval::<i64>(\"1+1\"); }\n",
            1,
        ),
        ("lua", "src/a.lua", "load('x')\n", 1),
        ("yaml", "a.yaml", "a: 1\na: 2\nb:\n  <<: {x: 1}\n", 1),
        ("go", "a.go", "package a\nimport . \"fmt\"\n", 1),
    ] {
        // A build without the Go grammar installs the pack but cannot parse.
        if pack == "go" && !cfg!(feature = "go-grammar") {
            continue;
        }
        let claude = starter_project(pack);
        let call = json!({"tool_name": "Write",
            "tool_input": {"file_path": path, "content": source}})
        .to_string();
        phr(claude.path(), &["pre-check"], &call);
        write(claude.path(), path, source);
        phr(claude.path(), &["post-check"], &call);

        let codex = starter_project(pack);
        pre(codex.path(), &add_file(path, source));
        write(codex.path(), path, source);
        post(codex.path(), &add_file(path, source));

        let expected = fired(claude.path());
        assert!(expected.len() >= at_least, "{pack}: {expected:?}");
        assert_eq!(fired(codex.path()), expected, "{pack}");
    }
}

/// `old` has an unwrap of its own, in `legacy`.
const LEGACY: &str = "fn legacy(v: Option<u8>) -> u8 {
    v.unwrap()
}

fn other(v: Option<u8>) -> u8 {
    let n = 1;
    n
}
";

#[test]
fn an_edit_is_judged_on_what_it_adds_not_on_what_was_there() {
    let dir = starter_project("rust");
    write(dir.path(), "src/a.rs", LEGACY);
    let edit = |to: &str| {
        pre(
            dir.path(),
            &format!("*** Update File: src/a.rs\n@@\n-    let n = 1;\n+    {to}\n     n\n"),
        )
    };
    let clean = edit("let n = 2;");
    assert!(!clean.contains("deny"), "{clean}");
    // The added line alone is no Rust item: it needs the file around it.
    let bad = edit("let n = v.unwrap();");
    assert!(bad.contains("deny"), "{bad}");
    // A second one in a function that already had one still counts.
    let again = pre(
        dir.path(),
        "*** Update File: src/a.rs\n@@\n     v.unwrap()\n+        + v.unwrap()\n",
    );
    assert!(again.contains("deny"), "{again}");
}

#[test]
fn an_edit_inside_a_test_module_may_unwrap() {
    let dir = starter_project("rust");
    let source = format!("{LEGACY}\n#[cfg(test)]\nmod tests {{\n    fn helper() {{\n    }}\n}}\n");
    write(dir.path(), "src/a.rs", &source);
    let out = pre(
        dir.path(),
        "*** Update File: src/a.rs\n@@\n     fn helper() {\n+        Some(1).unwrap();\n     }\n",
    );
    assert!(!out.contains("deny"), "{out}");
}

#[test]
fn moving_a_file_does_not_make_its_contents_new() {
    let dir = starter_project("rust");
    write(dir.path(), "src/a.rs", LEGACY);
    let moved = pre(
        dir.path(),
        "*** Update File: src/a.rs\n*** Move to: src/b.rs\n@@\n-    let n = 1;\n+    let n = 2;\n",
    );
    assert!(!moved.contains("deny"), "{moved}");
    let worse = pre(
        dir.path(),
        "*** Update File: src/a.rs\n*** Move to: src/b.rs\n@@\n-    let n = 1;\n+    let n = v.unwrap();\n",
    );
    assert!(worse.contains("deny"), "{worse}");
}

#[test]
fn a_patch_that_cannot_be_applied_is_judged_on_its_added_lines() {
    let dir = starter_project("rust");
    write(dir.path(), "src/a.rs", LEGACY);
    let out = pre(
        dir.path(),
        "*** Update File: src/a.rs\n@@\n-    absent\n+fn added(v: Option<u8>) { v.unwrap(); }\n",
    );
    assert!(out.contains("deny"), "{out}");
}

#[test]
fn stacked_hunk_headers_still_map_to_the_file() {
    let dir = starter_project("rust");
    write(
        dir.path(),
        "src/a.rs",
        "#[cfg(test)]\nmod tests {\n    fn one() {\n        go();\n    }\n}\n",
    );
    // Judged alone, the added line would be production code.
    let out = pre(
        dir.path(),
        "*** Update File: src/a.rs\n@@ mod tests {\n@@     fn one() {\n-        go();\n+        go().unwrap();\n",
    );
    assert!(!out.contains("deny"), "{out}");
}

#[test]
fn a_lower_count_is_not_a_new_problem() {
    let dir = starter_project("typescript");
    let line = "  console.log(a);\n";
    write(
        dir.path(),
        "src/a.ts",
        &format!("export function f(a: number) {{\n{line}{line}{line}}}\n"),
    );
    let fewer = pre(
        dir.path(),
        "*** Update File: src/a.ts\n@@\n-  console.log(a);\n   console.log(a);\n   console.log(a);\n",
    );
    assert!(!fewer.contains("console.log"), "{fewer}");
    let more = pre(
        dir.path(),
        "*** Update File: src/a.ts\n@@\n   console.log(a);\n+  console.log(a);\n",
    );
    assert!(more.contains("console.log"), "{more}");
}

#[test]
fn a_changed_parameter_keeps_the_rest_of_its_function_in_view() {
    let dir = project(json!([rule(
        "pub-string-ref",
        "pre",
        json!([
            {"function_is_public": ["?file", "?fn"]},
            {"function_param_type": ["?file", "?fn", "?p", "&String"]}
        ])
    )]));
    write(
        dir.path(),
        "src/a.rs",
        "pub fn a(s: &str) {}\npub fn b(s: &String) {}\n",
    );
    let out = pre(
        dir.path(),
        "*** Update File: src/a.rs\n@@\n-pub fn a(s: &str) {}\n+pub fn a(s: &String) {}\n",
    );
    assert!(out.contains("pub-string-ref"), "{out}");
    let untouched = pre(
        dir.path(),
        "*** Update File: src/a.rs\n@@\n-pub fn a(s: &str) {}\n+pub fn a(s: &str) { go() }\n",
    );
    assert!(!untouched.contains("pub-string-ref"), "{untouched}");
}

#[test]
fn a_patch_reports_added_and_removed_functions_imports_and_missing_tests() {
    let dir = project(json!([
        rule("added", "pre", json!([{"function_added": ["?f", "fresh"]}])),
        rule("kept", "pre", json!([{"function_added": ["?f", "kept"]}])),
        rule(
            "removed",
            "pre",
            json!([{"function_removed": ["?f", "gone"]}])
        ),
        rule(
            "import",
            "pre",
            json!([{"import_added": ["?f", "std::fs"]}])
        ),
        rule("untested", "pre", json!([{"no_test_for": "fresh"}])),
    ]));
    write(dir.path(), "src/a.rs", "fn kept() {}\nfn gone() {}\n");
    let out = pre(
        dir.path(),
        "*** Update File: src/a.rs\n@@\n+use std::fs;\n fn kept() {}\n-fn gone() {}\n+fn fresh() {}\n",
    );
    for id in ["added", "removed", "import", "untested"] {
        assert!(out.contains(id), "{id}: {out}");
    }
    assert!(!out.contains("kept"), "{out}");

    let deleted = pre(dir.path(), "*** Delete File: src/a.rs\n");
    assert!(deleted.contains("removed"), "{deleted}");
    assert!(!deleted.contains("added"), "{deleted}");
}

#[test]
fn a_patch_is_an_apply_patch_change_and_a_command_is_a_bash_change() {
    let dir = project(json!([
        rule("is-patch", "pre", json!([{"change_type": "apply_patch"}])),
        rule("is-bash", "pre", json!([{"change_type": "bash"}])),
    ]));
    let patch = pre(dir.path(), &add_file("a.txt", "x\n"));
    assert!(
        patch.contains("is-patch") && !patch.contains("is-bash"),
        "{patch}"
    );
    let bash = codex(dir.path(), "PreToolUse", "Bash", "ls");
    assert!(
        bash.contains("is-bash") && !bash.contains("is-patch"),
        "{bash}"
    );
}

#[test]
fn post_checks_every_patched_file_as_it_is_on_disk() {
    let dir = project(json!([
        rule(
            "no-licence",
            "post",
            json!([{"file_missing_pattern": "LICENCE"}])
        ),
        rule(
            "string-error",
            "post",
            json!([{"function_returns_result_string": ["?f", "?fn"]}])
        ),
        rule("always", "post", json!([{"hook_phase": "post"}])),
    ]));
    write(dir.path(), "src/a.rs", "// LICENCE\n");
    write(
        dir.path(),
        "src/b.rs",
        "fn b() -> Result<(), String> { Ok(()) }\n",
    );
    let out = post(
        dir.path(),
        "*** Add File: src/a.rs\n+// LICENCE\n*** Update File: src/b.rs\n@@\n-x\n+y\n*** Delete File: src/c.rs\n",
    );
    let said: Value = serde_json::from_str(&out).expect("hook JSON");
    let said = said["systemMessage"].as_str().expect("a warning");
    assert_eq!(said.matches("no-licence").count(), 1, "{out}");
    assert!(out.contains("string-error"), "{out}");
    assert_eq!(
        said.matches("always").count(),
        1,
        "said once per call: {out}"
    );
}

#[test]
fn changed_regions_cover_the_patched_function_only() {
    let changed = |phase| {
        json!({"id": format!("changed-{phase}"), "phase": phase,
            "when": [{"changed_region": ["?c", "?region"]}],
            "then": {"warn": "CHANGED ?region"}})
    };
    let dir = project(json!([changed("pre"), changed("post")]));
    write(dir.path(), "src/a.rs", LEGACY);
    let edit = "*** Update File: src/a.rs\n@@\n-    let n = 1;\n+    let n = 2;\n";
    let before = pre(dir.path(), edit);
    write(
        dir.path(),
        "src/a.rs",
        &LEGACY.replace("let n = 1;", "let n = 2;"),
    );
    let after = post(dir.path(), edit);
    for out in [before, after] {
        assert!(out.contains("fn:src/a.rs::other"), "{out}");
        assert!(!out.contains("legacy"), "{out}");
    }
}
