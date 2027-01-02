//! Actual shell/test executions through each host's pre/post entry point.
//! The fixture runner reports counts using a configured declarative adapter;
//! its local assertion is executed before any optional shell mutation.
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Clone, Copy, Debug)]
enum Host {
    Direct,
    Claude,
    Codex,
}
const HOSTS: [Host; 3] = [Host::Direct, Host::Claude, Host::Codex];

fn git(root: &Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .args(["-c", "user.name=test", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(root)
            .output()
            .unwrap()
            .status
            .success(),
        "git {args:?}"
    )
}

struct Project {
    dir: tempfile::TempDir,
    host: Host,
}
impl Project {
    fn new(host: Host) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::create_dir(root.join(".phronesis")).unwrap();
        std::fs::write(root.join("src/value"), "ORIGINAL\n").unwrap();
        std::fs::write(root.join(".gitignore"), ".phronesis/\n").unwrap();
        std::fs::write(
            root.join("test.sh"),
            r#"case "$1" in
--zero|--required-zero) echo '0 passed'; exit 0;;
esac
if grep -qx GOOD src/value; then
  echo '1 passed'
else
  echo '1 failed'
  exit 1
fi
"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".phronesis/rules.json"),
            r#"{"rules":[
                {"id":"u","phase":"pre","priority":50,
                "when":[{"change_untested":true}],
                "then":{"block":"UNTESTED"}},
                {"id":"p","phase":"pre","priority":50,
                "when":[{"last_test_partial":true}],
                "then":{"block":"PARTIAL"}}]}"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".phronesis/scope.json"),
            r#"{"version":1,"test_suite":"^sh ./test\\.sh(?: --required-zero| &&.*)?$"}"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".phronesis/toolchains.json"),
            r#"[{"id":"fixture","matches":"^sh ./test\\.sh","test_summary":"(?P<failed>\\d+) failed|(?P<passed>\\d+) passed"}]"#,
        )
        .unwrap();
        std::fs::write(root.join(".phronesis/confidence.json"), "{}").unwrap();
        git(root, &["init", "-q"]);
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "base"]);
        std::fs::write(root.join("src/value"), "GOOD\n").unwrap();
        git(root, &["add", "-A"]);
        Self { dir, host }
    }
    fn root(&self) -> &Path {
        self.dir.path()
    }
    fn hook(
        &self,
        pre: bool,
        id: Option<&str>,
        command: &str,
        response: Option<serde_json::Value>,
    ) -> bool {
        self.hook_in_session(pre, id, command, response, Some("receipt-fixture"))
    }
    fn hook_in_session(
        &self,
        pre: bool,
        id: Option<&str>,
        command: &str,
        response: Option<serde_json::Value>,
        session: Option<&str>,
    ) -> bool {
        let event = if pre { "PreToolUse" } else { "PostToolUse" };
        let args = match self.host {
            Host::Direct => vec![if pre { "pre-check" } else { "post-check" }],
            Host::Claude => vec!["claude-hook", event],
            Host::Codex => vec!["codex-hook", event],
        };
        let mut payload = serde_json::json!({
            "cwd":self.root(),
            "hook_event_name":event,
            "tool_name":"Bash",
            "tool_input":{"command":command}
        });
        if let Some(session) = session {
            payload["session_id"] = serde_json::json!(session);
        }
        if let Some(id) = id {
            payload["tool_use_id"] = serde_json::json!(id);
        }
        if let Some(response) = response {
            payload["tool_response"] = response;
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
            .args(args)
            .current_dir(self.root())
            .env("PHRONESIS_PROJECT_ROOT", self.root())
            .env_remove("PHRONESIS_NO_JOURNEY")
            .env("PHRONESIS_NO_ACTION_LOG", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        if matches!(self.host, Host::Codex) {
            assert_eq!(out.status.code(), Some(0), "{stderr}");
            let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            json["hookSpecificOutput"]["permissionDecision"] == "deny"
        } else {
            let code = out.status.code().unwrap();
            assert!(matches!(code, 0..=2), "{stderr}");
            pre && code == 2
        }
    }
    /// What a refused call is told, or nothing when it is allowed.
    fn refusal(&self, command: &str) -> String {
        let payload = serde_json::json!({
            "cwd":self.root(), "hook_event_name":"PreToolUse", "tool_name":"Bash",
            "tool_input":{"command":command}, "session_id":"receipt-fixture", "tool_use_id":"c"
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
            .args(["claude-hook", "PreToolUse"])
            .current_dir(self.root())
            .env("PHRONESIS_PROJECT_ROOT", self.root())
            .env("PHRONESIS_NO_ACTION_LOG", "1")
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(payload.to_string().as_bytes()).unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        let blocked = out.status.code() == Some(2);
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        if blocked { text } else { String::new() }
    }
    fn pre(&self, id: Option<&str>, command: &str) {
        assert!(!self.hook(true, id, command, None), "{:?}", self.host);
    }
    fn execute(&self, command: &str) -> serde_json::Value {
        let output = Command::new("sh")
            .args(["-c", command])
            .current_dir(self.root())
            .output()
            .unwrap();
        serde_json::json!({
            "stdout":String::from_utf8_lossy(&output.stdout),
            "stderr":String::from_utf8_lossy(&output.stderr),
            "exit_code":output.status.code(),
            "interrupted":false
        })
    }
    fn post(&self, id: Option<&str>, command: &str, response: serde_json::Value) {
        self.hook(false, id, command, Some(response));
    }
    fn run(&self, id: &str, command: &str) {
        self.pre(Some(id), command);
        self.post(Some(id), command, self.execute(command));
    }
    fn held(&self) -> bool {
        self.hook(true, Some("commit"), "git commit -m work", None)
    }
}

#[test]
fn actual_shell_test_followed_by_index_mutation_does_not_credit_bad_tree() {
    let command = "sh ./test.sh && printf 'BAD\\n' > src/value && git add -A";
    for host in HOSTS {
        let p = Project::new(host);
        p.pre(Some("test"), command);
        let result = p.execute(command);
        assert_eq!(result["stdout"], "1 passed\n");
        assert_eq!(p.execute("sh ./test.sh")["stdout"], "1 failed\n");
        p.post(Some("test"), command, result);
        assert!(p.held(), "{host:?} attributed old test to new tree");
    }
}

#[test]
fn actual_unchanged_candidate_pass_credits_exact_tree() {
    for host in HOSTS {
        let p = Project::new(host);
        p.run("test", "sh ./test.sh");
        assert!(!p.held(), "{host:?} held an ordinary exact pass");
    }
}

#[test]
fn missing_or_mismatched_pre_cannot_credit_test_output() {
    for host in HOSTS {
        for wrong_id in [None, Some("wrong")] {
            let p = Project::new(host);
            if wrong_id.is_some() {
                p.pre(Some("pre"), "sh ./test.sh");
            }
            p.post(wrong_id, "sh ./test.sh", p.execute("sh ./test.sh"));
            assert!(p.held(), "{host:?} accepted unmatched post");
        }
        let p = Project::new(host);
        p.pre(Some("test"), "sh ./test.sh --alternate");
        p.post(Some("test"), "sh ./test.sh", p.execute("sh ./test.sh"));
        assert!(p.held(), "{host:?} accepted same id, different command");
    }
}

#[test]
fn identical_concurrent_unidentified_calls_cannot_credit_ambiguous_output() {
    for host in HOSTS {
        let p = Project::new(host);
        for _ in 0..2 {
            p.pre(None, "sh ./test.sh");
        }
        for _ in 0..2 {
            p.post(None, "sh ./test.sh", p.execute("sh ./test.sh"));
            assert!(p.held(), "{host:?} accepted ambiguous same-input call");
        }
        p.run("fresh", "sh ./test.sh");
        assert!(!p.held(), "{host:?} cannot recover with fresh pass");
    }
}

#[test]
fn unrelated_zero_diagnostic_does_not_erase_exact_suite_but_required_zero_does() {
    for host in HOSTS {
        let p = Project::new(host);
        p.run("pass", "sh ./test.sh");
        p.run("diag", "sh ./test.sh --zero");
        assert!(
            !p.held(),
            "{host:?} erased qualified receipt after diagnostic"
        );
        p.run("required", "sh ./test.sh --required-zero");
        assert!(p.held(), "{host:?} accepted zero required attempt");
        p.run("fresh", "sh ./test.sh");
        assert!(!p.held(), "{host:?} fresh pass did not recover");
    }
}

#[test]
fn unambiguous_missing_id_can_pair_but_superseded_concurrent_suite_cannot() {
    for host in HOSTS {
        let p = Project::new(host);
        p.pre(None, "sh ./test.sh");
        p.post(None, "sh ./test.sh", p.execute("sh ./test.sh"));
        assert!(!p.held(), "{host:?} held valid legacy fallback");
        p.pre(Some("older"), "sh ./test.sh");
        let older = p.execute("sh ./test.sh");
        p.run("newer", "sh ./test.sh --required-zero");
        p.post(Some("older"), "sh ./test.sh", older);
        assert!(p.held(), "{host:?} older pass revived superseded suite");
        p.run("fresh", "sh ./test.sh");
        assert!(!p.held(), "{host:?} valid new required suite still held");
    }
}

#[test]
fn untracked_policy_input_change_invalidates_previously_exact_receipt() {
    for host in HOSTS {
        let p = Project::new(host);
        p.run("test", "sh ./test.sh");
        assert!(!p.held());
        let config = p.root().join(".phronesis/toolchains.json");
        let old = std::fs::read_to_string(&config).unwrap();
        std::fs::write(config, format!("{old}\n")).unwrap();
        assert!(p.held(), "{host:?} accepted receipt from old parser config");
        p.run("new-policy", "sh ./test.sh");
        assert!(!p.held());
    }
}

#[test]
fn interrupted_call_cannot_credit_its_earlier_passing_output() {
    for host in HOSTS {
        let p = Project::new(host);
        p.pre(Some("test"), "sh ./test.sh");
        let mut result = p.execute("sh ./test.sh");
        result["interrupted"] = serde_json::json!(true);
        p.post(Some("test"), "sh ./test.sh", result);
        assert!(p.held(), "{host:?} accepted interrupted test");
    }
}

#[test]
fn absent_session_and_tool_id_or_different_session_cannot_credit() {
    for host in HOSTS {
        let p = Project::new(host);
        assert!(!p.hook_in_session(true, None, "sh ./test.sh", None, None));
        p.hook_in_session(
            false,
            None,
            "sh ./test.sh",
            Some(p.execute("sh ./test.sh")),
            None,
        );
        assert!(p.held(), "{host:?} accepted fully unidentified invocation");

        let p = Project::new(host);
        p.pre(Some("test"), "sh ./test.sh");
        p.hook_in_session(
            false,
            Some("test"),
            "sh ./test.sh",
            Some(p.execute("sh ./test.sh")),
            Some("other-session"),
        );
        assert!(p.held(), "{host:?} accepted post from a different session");
    }
}

/// The refusal says what was missing, for each way an honest run fails to count.
#[test]
fn a_refused_commit_says_why_the_last_test_run_did_not_count() {
    const TEST: &str = "sh ./test.sh";
    let why = |prepare: &dyn Fn(&Project)| {
        let project = Project::new(Host::Claude);
        std::fs::write(
            project.root().join(".phronesis/rules.json"),
            r#"{"rules":[{"id":"u","phase":"pre","priority":50,
                "when":[{"change_untested_because":"?why"}],
                "then":{"block":"WHY ?why"}}]}"#,
        )
        .unwrap();
        prepare(&project);
        project.refusal("git commit -m work")
    };
    let write = |p: &Project, rel: &str, text: &str| {
        std::fs::write(p.root().join(rel), text).unwrap();
    };
    let cases: [(&str, String); 9] = [
        ("No test run has been seen", why(&|_| {})),
        (
            "did not show whether the tests passed",
            why(&|p| p.run("t", "sh ./test.sh | grep -c nothing")),
        ),
        (
            "by the same command that ran the tests",
            why(&|p| {
                write(p, "src/value", "GOOD\n\n");
                // The runner's own pattern needs the test first.
                p.run("t", "sh ./test.sh && git add -A");
            }),
        ),
        (
            "before these files were staged",
            why(&|p| {
                git(p.root(), &["reset", "-q"]);
                p.run("t", TEST);
                git(p.root(), &["add", "-A"]);
            }),
        ),
        (
            "not staged, so the tests ran with something this commit leaves out: notes.txt.",
            why(&|p| {
                write(p, "notes.txt", "x");
                p.run("t", TEST);
            }),
        ),
        (
            "Files have changed since",
            why(&|p| {
                p.run("t", TEST);
                write(p, "src/value", "GOOD\n\n");
                git(p.root(), &["add", "-A"]);
            }),
        ),
        (
            "The last test run failed",
            why(&|p| {
                write(p, "src/value", "BAD\n");
                git(p.root(), &["add", "-A"]);
                p.run("t", TEST);
            }),
        ),
        ("was not seen to finish", why(&|p| p.pre(Some("t"), TEST))),
        (
            "since the last commit",
            why(&|p| {
                p.run("t", TEST);
                git(p.root(), &["commit", "-qm", "one"]);
                write(p, "src/value", "GOOD\n\n");
                git(p.root(), &["add", "-A"]);
            }),
        ),
    ];
    for (expected, got) in cases {
        assert!(got.contains(expected), "expected {expected:?} in {got:?}");
    }
    assert_eq!(why(&|p| p.run("t", TEST)), "", "a tested commit is allowed");
}
