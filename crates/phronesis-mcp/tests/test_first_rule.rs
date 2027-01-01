//! The optional test-first rule (`init --test-first`): a source edit is held until a new or changed
//! test has been seen to fail. Every scenario runs under the Claude Code and
//! Codex hooks, with the real `cargo test` output of a real crate.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Host {
    Claude,
    Codex,
}

const HOSTS: [Host; 2] = [Host::Claude, Host::Codex];
const LIB: &str = "pub fn discount(_total: u32) -> u32 {\n    0\n}\n";
const TESTS: &str = "use shop::discount;\n\n#[test]\nfn small_orders_pay_full_price() {\n    assert_eq!(discount(20), 0);\n}\n";
const NEW_TEST: &str =
    "\n#[test]\nfn ten_percent_off_from_50() {\n    assert_eq!(discount(50), 5);\n}\n";
const FIXED: &str =
    "pub fn discount(total: u32) -> u32 {\n    if total >= 50 { total / 10 } else { 0 }\n}\n";

struct Project {
    host: Host,
    dir: tempfile::TempDir,
    home: tempfile::TempDir,
    calls: std::cell::Cell<u32>,
}

/// What the hook said about a call.
struct Verdict {
    blocked: bool,
    message: String,
}

impl Project {
    fn bare(host: Host) -> Self {
        let p = Project {
            host,
            dir: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
            calls: Default::default(),
        };
        p.sh("git init -q && git config user.email t@example.com && git config user.name t");
        let out = p.phr(&["init", "--test-first"], "");
        assert!(out.status.success(), "{out:?}");
        p.put(".gitignore", "/target\n/.*\n/docs\nCargo.lock\n");
        p
    }

    fn shop(host: Host) -> Self {
        let p = Self::bare(host);
        p.put(
            "Cargo.toml",
            "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
        );
        p.put("src/lib.rs", LIB);
        p.put("tests/discount.rs", TESTS);
        p.commit_outside();
        p
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn put(&self, rel: &str, text: &str) {
        let path = self.root().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.root().join(rel)).ok()
    }

    fn sh(&self, command: &str) -> Output {
        Command::new("sh")
            .args(["-c", command])
            .current_dir(self.root())
            .env("CARGO_TERM_COLOR", "never")
            .env_remove("CARGO_TARGET_DIR")
            .output()
            .unwrap()
    }

    /// A commit no hook saw.
    fn commit_outside(&self) {
        let out = self.sh("git add -A && git commit -qm c");
        assert!(out.status.success(), "{out:?}");
    }

    fn phr(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
            .args(args)
            .current_dir(self.root())
            .env("HOME", self.home.path())
            .env("PHRONESIS_PROJECT_ROOT", self.root())
            .env_remove("PHRONESIS_NO_JOURNEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn hook(&self, event: &str, tool: &str, input: &Value, result: Value) -> Verdict {
        let mut payload = json!({
            "session_id": "s", "hook_event_name": event, "tool_name": tool,
            "tool_input": input, "tool_use_id": format!("call-{}", self.calls.get()),
        });
        for (key, value) in result.as_object().unwrap() {
            payload[key] = value.clone();
        }
        let args: &[&str] = match (self.host, event) {
            (Host::Codex, _) => &["codex-hook"],
            (_, "PreToolUse") => &["pre-check"],
            _ => &["post-check"],
        };
        let out = self.phr(args, &payload.to_string());
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        Verdict {
            blocked: match self.host {
                Host::Claude => out.status.code() == Some(2),
                Host::Codex => stdout.contains("\"deny\""),
            },
            message: stdout + &String::from_utf8_lossy(&out.stderr),
        }
    }

    /// Replace the whole of `rel` through the host's edit tool, if allowed.
    fn edit(&self, rel: &str, new: &str) -> Verdict {
        self.calls.set(self.calls.get() + 1);
        let old = self.read(rel);
        let (tool, input) = match (self.host, &old) {
            (Host::Claude, Some(old)) if !old.is_empty() => (
                "Edit",
                json!({"file_path": self.root().join(rel), "old_string": old, "new_string": new}),
            ),
            (Host::Claude, _) => (
                "Write",
                json!({"file_path": self.root().join(rel), "content": new}),
            ),
            (Host::Codex, old) => {
                let lines = |sign: &str, text: &str| -> String {
                    text.lines().map(|l| format!("{sign}{l}\n")).collect()
                };
                let body = match old {
                    Some(old) => {
                        // Context lines matter: only part of the file is in the patch.
                        let same = old.lines().zip(new.lines()).take_while(|(a, b)| a == b);
                        let kept: String = same.map(|(a, _)| format!("{a}\n")).collect();
                        let last = kept.lines().last().unwrap_or_default();
                        let context = if kept.is_empty() {
                            String::new()
                        } else {
                            format!(" {last}\n")
                        };
                        format!(
                            "*** Update File: {rel}\n@@\n{context}{}{}",
                            lines("-", old.strip_prefix(&kept).unwrap()),
                            lines("+", new.strip_prefix(&kept).unwrap())
                        )
                    }
                    None => format!("*** Add File: {rel}\n{}", lines("+", new)),
                };
                (
                    "apply_patch",
                    json!({"command": format!("*** Begin Patch\n{body}*** End Patch\n")}),
                )
            }
        };
        let verdict = self.hook("PreToolUse", tool, &input, json!({}));
        if !verdict.blocked {
            self.put(rel, new);
            self.hook("PostToolUse", tool, &input, json!({"tool_response": {}}));
        }
        verdict
    }

    /// Run `command` as each host reports it: Claude Code sends a failed
    /// command as a different event, with the output in `error`.
    fn run(&self, command: &str) -> (Verdict, String) {
        self.calls.set(self.calls.get() + 1);
        let input = json!({"command": command});
        let verdict = self.hook("PreToolUse", "Bash", &input, json!({}));
        if verdict.blocked {
            return (verdict, String::new());
        }
        let out = self.sh(command);
        let (stdout, stderr) = (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        );
        let text = format!("{stdout}{stderr}");
        self.report(&input, out.status.code().unwrap(), &stdout, &stderr);
        (verdict, text)
    }

    fn report(&self, input: &Value, code: i32, stdout: &str, stderr: &str) {
        if self.host == Host::Claude && code != 0 {
            let error = format!("Exit code {code}\n{stdout}{stderr}");
            self.hook(
                "PostToolUseFailure",
                "Bash",
                input,
                json!({"error": error, "is_interrupt": false}),
            );
        } else {
            let mut response = json!({"stdout": stdout, "stderr": stderr});
            if self.host == Host::Codex {
                response["exit_code"] = json!(code);
            }
            self.hook(
                "PostToolUse",
                "Bash",
                input,
                json!({"tool_response": response}),
            );
        }
    }

    /// Report a run without performing it, for tools not installed here.
    fn pretend(&self, command: &str, code: i32, stdout: &str) {
        self.calls.set(self.calls.get() + 1);
        let input = json!({"command": command});
        assert!(!self.hook("PreToolUse", "Bash", &input, json!({})).blocked);
        self.report(&input, code, stdout, "");
    }

    #[track_caller]
    fn held(&self, rel: &str, new: &str) -> String {
        let v = self.edit(rel, new);
        assert!(
            v.blocked,
            "{:?}: {rel} should be held: {}",
            self.host, v.message
        );
        assert!(v.message.contains("Test first."), "{}", v.message);
        v.message
    }

    #[track_caller]
    fn allowed(&self, rel: &str, new: &str) {
        let v = self.edit(rel, new);
        assert!(!v.blocked, "{:?}: {rel}: {}", self.host, v.message);
    }
}

#[test]
fn source_is_held_until_the_new_test_fails_and_again_after_the_commit() {
    for host in HOSTS {
        let p = Project::shop(host);
        let why = p.held("src/lib.rs", FIXED);
        assert!(why.contains("No failing test run"), "{why}");
        p.allowed("tests/discount.rs", &format!("{TESTS}{NEW_TEST}"));
        // Writing the test is not enough, and neither is an old green test.
        p.held("src/lib.rs", FIXED);
        p.run("cargo test -q --offline small_orders");
        p.held("src/lib.rs", FIXED);
        // Red.
        let (_, out) = p.run("cargo test -q --offline");
        assert!(out.contains("ten_percent_off_from_50"), "{out}");
        p.allowed(
            "src/lib.rs",
            "pub fn discount(total: u32) -> u32 {\n    total / 5\n}\n",
        );
        // Still wrong: no new red run is needed to keep fixing.
        p.allowed("src/lib.rs", FIXED);
        // Green, then refactor.
        let (_, out) = p.run("cargo test -q --offline");
        assert!(out.contains("2 passed"), "{out}");
        p.allowed("src/lib.rs", &FIXED.replace("total", "amount"));
        let (v, _) = p.run("git add -A && git commit -qm discount");
        assert!(!v.message.contains("Test first."), "{}", v.message);
        // The next change starts a new cycle.
        p.held("src/lib.rs", FIXED);
    }
}

#[test]
fn a_failing_test_that_did_not_change_does_not_open_the_source() {
    for host in HOSTS {
        let p = Project::shop(host);
        p.put(
            "tests/old.rs",
            "#[test]\nfn already_broken() {\n    panic!(\"old\");\n}\n",
        );
        // Committed together with source, so the old test belongs to a closed cycle.
        p.put("src/lib.rs", &format!("{LIB}\npub fn shop() {{}}\n"));
        p.commit_outside();
        p.run("cargo test --offline --test old");
        let why = p.held("src/lib.rs", FIXED);
        assert!(why.contains("new or changed"), "{why}");
        // The new test passes at once; only the old one fails.
        p.allowed(
            "tests/discount.rs",
            &format!("{TESTS}{}", NEW_TEST.replace("50), 5", "50), 0")),
        );
        p.run("cargo test --offline --no-fail-fast");
        p.held("src/lib.rs", FIXED);
    }
}

#[test]
fn edits_that_change_no_source_code_are_never_held() {
    for host in HOSTS {
        let p = Project::shop(host);
        p.allowed("README.md", "# Shop\n");
        p.allowed("ci.yaml", "a: 1\n");
        p.allowed(
            "src/lib.rs",
            &format!("/// Discount in dollars.\n{LIB}\n// end\n"),
        );
        // An inline test is a test, wherever it lives; the code beside it is not.
        let inline = format!(
            "{LIB}\n#[cfg(test)]\nmod tests {{\n    use super::*;\n    #[test]\n    fn tenth() {{\n        assert_eq!(discount(50), 5, \"}}}}\");\n    }}\n}}\n"
        );
        p.allowed("src/lib.rs", &inline);
        p.held("src/lib.rs", &inline.replace("    0\n", "    1\n"));
        p.run("cargo test --offline --lib");
        p.allowed("src/lib.rs", &inline.replace("    0\n", "    5\n"));
    }
}

#[test]
fn a_test_that_needs_a_missing_function_counts_but_a_typo_does_not() {
    for host in HOSTS {
        let p = Project::shop(host);
        let both = format!("{LIB}\npub fn tax(total: u32) -> u32 {{\n    total / 20\n}}\n");
        p.allowed("tests/tax.rs", "#[test]\nfn five_percent( {\n");
        p.run("cargo test --offline");
        p.held("src/lib.rs", &both);
        p.allowed(
            "tests/tax.rs",
            "#[test]\nfn five_percent() {\n    assert_eq!(shop::tax(100), 5);\n}\n",
        );
        let (_, out) = p.run("cargo test --offline");
        assert!(out.contains("error[E"), "{out}");
        p.allowed("src/lib.rs", &both);
    }
}

#[test]
fn a_build_broken_in_the_source_is_not_a_failing_test() {
    for host in HOSTS {
        let p = Project::shop(host);
        p.put(
            "src/lib.rs",
            "pub fn discount(_t: u32) -> u32 {\n    missing()\n}\n",
        );
        p.allowed("tests/discount.rs", &format!("{TESTS}{NEW_TEST}"));
        p.run("cargo test --offline");
        p.held("src/lib.rs", FIXED);
    }
}

#[test]
fn committing_only_the_test_keeps_the_source_open() {
    for host in HOSTS {
        let p = Project::shop(host);
        p.allowed("tests/discount.rs", &format!("{TESTS}{NEW_TEST}"));
        p.run("cargo test --offline");
        p.run("git add -A && git commit -qm 'failing test'");
        p.allowed("src/lib.rs", FIXED);
    }
}

#[test]
fn a_test_committed_before_it_ran_still_counts_as_new() {
    for host in HOSTS {
        let p = Project::shop(host);
        p.allowed("tests/discount.rs", &format!("{TESTS}{NEW_TEST}"));
        p.run("git add -A && git commit -qm 'failing test'");
        p.held("src/lib.rs", FIXED);
        p.run("cargo test --offline");
        p.allowed("src/lib.rs", FIXED);
    }
}

#[test]
fn a_commit_of_source_changed_from_the_shell_is_warned_about() {
    for host in HOSTS {
        let p = Project::shop(host);
        let (v, _) = p.run("sed -i.bak 's/    0/    1/' src/lib.rs && rm src/lib.rs.bak");
        assert!(!v.blocked);
        let (v, _) = p.run("git commit -qam sneaky");
        assert!(!v.blocked, "a warning, not a block: {}", v.message);
        assert!(v.message.contains("Test first."), "{}", v.message);
        assert!(v.message.contains("src/lib.rs"), "{}", v.message);
    }
}

#[test]
fn a_new_project_can_start_with_its_first_test() {
    for host in HOSTS {
        let p = Project::bare(host);
        p.allowed(
            "Cargo.toml",
            "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
        );
        p.held("src/lib.rs", LIB);
        p.allowed("src/lib.rs", "//! The shop.\n");
        p.allowed("tests/discount.rs", TESTS);
        p.run("cargo test --offline");
        p.allowed("src/lib.rs", LIB);
    }
}

#[test]
fn python_and_typescript_failures_are_recognised_by_test_name() {
    for host in HOSTS {
        let p = Project::bare(host);
        p.put(
            ".phronesis/toolchains.json",
            r#"[{"id":"pytest","matches":"^pytest","test_summary":"(?:(?P<failed>\\d+) failed, )?(?P<passed>\\d+) passed"},
                {"id":"jest","matches":"^(npx )?jest(\\s|$)","test_summary":"Tests:\\s+(?:(?P<failed>\\d+) failed, )?(?P<passed>\\d+) passed"}]"#,
        );
        p.put("shop.py", "def tax(t):\n    return 0\n");
        p.put("shop.ts", "export const tax = (t: number) => 0;\n");
        p.commit_outside();
        p.held("shop.py", "def tax(t):\n    return t / 20\n");
        p.allowed("tests/test_shop.py", "from shop import tax\n\ndef test_tax():\n    assert tax(100) == 5\n\ndef test_zero():\n    assert tax(0) == 0\n");
        p.pretend(
            "pytest",
            1,
            "FAILED tests/test_shop.py::test_tax - assert 0 == 5\n1 failed, 1 passed in 0.01s\n",
        );
        p.allowed("shop.py", "def tax(t):\n    return t / 20\n");
        p.commit_outside();

        p.held("shop.ts", "export const tax = (t: number) => t / 20;\n");
        p.allowed(
            "shop.test.ts",
            "import { tax } from './shop';\nit('takes five percent', () => { expect(tax(100)).toBe(5); });\nit('is free at zero', () => { expect(tax(0)).toBe(0); });\n",
        );
        p.pretend("npx jest", 1, "  ✓ is free at zero (1 ms)\n  ✕ takes five percent (2 ms)\n\nTests:       1 failed, 1 passed, 2 total\n");
        p.allowed("shop.ts", "export const tax = (t: number) => t / 20;\n");
    }
}

#[test]
fn a_failed_command_reaches_the_confidence_record_under_claude() {
    let p = Project::shop(Host::Claude);
    p.allowed("tests/discount.rs", &format!("{TESTS}{NEW_TEST}"));
    p.run("cargo test --offline");
    let journal = p.read(".phronesis/journey/events.jsonl").unwrap();
    let last = journal.lines().last().unwrap();
    assert!(last.contains("outcome:test_fail"), "{last}");
    assert!(last.contains("\"command_exit\":101"), "{last}");
}

#[test]
fn a_rejected_commit_does_not_close_the_work_unit() {
    let p = Project::shop(Host::Claude);
    p.run("cargo test --offline");
    let unit = p.read(".phronesis/outcomes/current");
    assert!(unit.is_some());
    p.run("git commit -m 'nothing staged'");
    assert_eq!(p.read(".phronesis/outcomes/current"), unit);
}

/// Run `init` with `args` and return the project's rules by id.
fn init(p: &Project, args: &[&str]) -> std::collections::BTreeMap<String, Value> {
    let args = [&["init"], args].concat();
    let out = p.phr(&args, "");
    assert!(out.status.success(), "{args:?}: {out:?}");
    let rules: Value = serde_json::from_str(&p.read(".phronesis/rules.json").unwrap()).unwrap();
    rules["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rule| (rule["id"].as_str().unwrap().to_string(), rule.clone()))
        .collect()
}

fn empty() -> Project {
    Project {
        host: Host::Claude,
        dir: tempfile::tempdir().unwrap(),
        home: tempfile::tempdir().unwrap(),
        calls: Default::default(),
    }
}

const EDIT_RULE: &str = "test-first-edit-needs-red";
const COMMIT_RULE: &str = "test-first-commit-needs-red";

#[test]
fn the_rule_is_off_until_it_is_asked_for() {
    let p = empty();
    let rules = init(&p, &["--packs", "rust"]);
    assert!(rules.keys().all(|id| !id.starts_with("test-first")));
    let out = p.phr(&["init", "--packs", "test-first"], "");
    assert!(!out.status.success(), "it is not a pack");
}

#[test]
fn one_step_turns_it_on_in_an_existing_project_and_refreshes_the_hooks() {
    let p = empty();
    let mut before = init(&p, &["--packs", "rust"]);
    // A project set up by an older version, with a rule of its own.
    let mut settings: Value =
        serde_json::from_str(&p.read(".claude/settings.local.json").unwrap()).unwrap();
    settings["hooks"]
        .as_object_mut()
        .unwrap()
        .remove("PostToolUseFailure");
    p.put(".claude/settings.local.json", &settings.to_string());
    let own = json!({"id": "own", "phase": "pre", "priority": 1,
        "when": [{"new_content_contains": "x"}], "then": {"warn": "mine"}});
    before.insert("own".into(), own);
    before.remove("confidence-gate-low");
    let edited: Vec<&Value> = before.values().collect();
    p.put(
        ".phronesis/rules.json",
        &json!({"rules": edited}).to_string(),
    );

    let mut after = init(&p, &["--test-first"]);
    assert!(after.remove(EDIT_RULE).unwrap()["then"]["block"].is_string());
    assert!(after.remove(COMMIT_RULE).unwrap()["then"]["warn"].is_string());
    assert_eq!(after, before, "every other rule stays as it was");
    let settings: Value =
        serde_json::from_str(&p.read(".claude/settings.local.json").unwrap()).unwrap();
    let failure = &settings["hooks"]["PostToolUseFailure"][0];
    assert_eq!(failure["matcher"], "Bash");
    assert_eq!(failure["hooks"][0]["command"], "phr-mcp post-check");
}

#[test]
fn it_switches_between_blocking_warning_and_off() {
    let p = empty();
    let verb = |rules: &std::collections::BTreeMap<String, Value>| {
        let then = rules[EDIT_RULE]["then"].as_object().unwrap();
        then.keys().next().unwrap().clone()
    };
    assert_eq!(verb(&init(&p, &["--test-first=warn"])), "warn");
    assert_eq!(verb(&init(&p, &["--test-first"])), "block");
    assert_eq!(verb(&init(&p, &["--test-first=warn"])), "warn");
    // A starter sync neither turns it off nor changes the choice.
    for args in [
        &["--rules-only"][..],
        &[],
        &["--rules-only", "--packs", "rust"],
    ] {
        let rules = init(&p, args);
        assert_eq!(verb(&rules), "warn", "{args:?}");
        assert!(rules.contains_key(COMMIT_RULE));
    }
    let off = init(&p, &["--test-first=off"]);
    assert!(off.keys().all(|id| !id.starts_with("test-first")));
    assert!(!init(&p, &["--rules-only"]).contains_key(EDIT_RULE));
    assert_eq!(verb(&init(&p, &["--test-first"])), "block", "and on again");
}

#[test]
fn a_reworded_rule_keeps_its_words_when_the_level_changes() {
    let p = empty();
    let mut rules = init(&p, &["--test-first"]);
    rules.get_mut(EDIT_RULE).unwrap()["then"] = json!({"block": "House style. ?why"});
    let all: Vec<&Value> = rules.values().collect();
    p.put(".phronesis/rules.json", &json!({"rules": all}).to_string());
    let rules = init(&p, &["--test-first=warn"]);
    assert_eq!(
        rules[EDIT_RULE]["then"],
        json!({"warn": "House style. ?why"})
    );
}

#[test]
fn a_dry_run_changes_nothing_and_hooks_only_is_refused() {
    let p = empty();
    init(&p, &[]);
    let before = p.read(".phronesis/rules.json");
    init(&p, &["--test-first", "--dry-run"]);
    assert_eq!(p.read(".phronesis/rules.json"), before);
    let out = p.phr(&["init", "--test-first", "--hooks-only"], "");
    assert!(!out.status.success());
}
