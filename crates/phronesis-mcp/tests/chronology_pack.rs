//! The opt-in `chronology` pack: `phr-mcp init --packs chronology` writes rules and
//! a work calendar that allow commits only during set hours or only outside them.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

struct Project {
    dir: tempfile::TempDir,
    home: tempfile::TempDir,
}

impl Project {
    fn new(packs: &str) -> Self {
        let p = Project {
            dir: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
        };
        let (code, out) = p.phr(&["init", "--packs", packs], "");
        assert_eq!(code, 0, "{out}");
        p
    }

    fn phr(&self, args: &[&str], stdin: &str) -> (i32, String) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
            .args(args)
            .current_dir(self.dir.path())
            .env("HOME", self.home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn phr-mcp");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let out = child.wait_with_output().expect("wait");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code().unwrap_or(-1), text)
    }

    fn calendar_path(&self) -> PathBuf {
        self.dir.path().join(".phronesis/work-calendar.json")
    }

    /// Work hours that cover every minute, so the result does not depend on
    /// when the test runs.
    fn all_day(&self, allow: &str, otherwise: &str, days_off: Value) {
        let calendar = json!({"version":1,"timezone":"UTC",
            "allow_commits":allow,"when_not_allowed":otherwise,
            "work_hours":{"days":["Mon","Tue","Wed","Thu","Fri","Sat","Sun"],
                "start":"00:00","end":"24:00"},
            "days_off":days_off});
        std::fs::write(self.calendar_path(), calendar.to_string()).unwrap();
    }

    fn bash(&self, command: &str) -> (i32, String) {
        let payload = json!({"session_id":"chronology-test","hook_event_name":"PreToolUse",
            "cwd":self.dir.path(),"tool_name":"Bash","tool_input":{"command":command}});
        self.phr(&["pre-check"], &payload.to_string())
    }

    fn codex(&self, command: &str) -> Value {
        let payload = json!({"session_id":"chronology-test","hook_event_name":"PreToolUse",
            "cwd":self.dir.path(),"tool_name":"Bash","tool_input":{"command":command}});
        let (_, out) = self.phr(&["codex-hook", "PreToolUse"], &payload.to_string());
        out.lines()
            .find_map(|line| serde_json::from_str(line).ok())
            .unwrap_or(Value::Null)
    }
}

const EVERY_DAY: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// Today and its neighbors in UTC, so a run across midnight stays covered.
fn days_off_now() -> Value {
    let today = chrono::Utc::now().date_naive();
    let days = (-1..=1)
        .map(|n| (today + chrono::Duration::days(n)).to_string())
        .map(|day| (day, json!("Example day")))
        .collect();
    Value::Object(days)
}

#[test]
fn the_pack_is_off_unless_it_is_named() {
    let p = Project::new("base,rust");
    assert!(!p.calendar_path().exists());
    let rules = std::fs::read_to_string(p.dir.path().join(".phronesis/rules.json")).unwrap();
    assert!(!rules.contains("chronology-"), "{rules}");
}

#[test]
fn init_writes_a_valid_calendar_and_keeps_an_edited_one() {
    let p = Project::new("chronology");
    let starter = std::fs::read_to_string(p.calendar_path()).unwrap();
    let (code, out) = p.bash("ls");
    assert_eq!(code, 0, "the starter calendar must load: {out}");
    assert!(starter.contains(r#""allow_commits": "outside_work_hours""#));

    p.all_day("outside_work_hours", "warn", json!({}));
    let edited = std::fs::read_to_string(p.calendar_path()).unwrap();
    let (code, out) = p.phr(&["init", "--rules-only", "--packs", "chronology"], "");
    assert_eq!(code, 0, "{out}");
    assert_eq!(std::fs::read_to_string(p.calendar_path()).unwrap(), edited);
}

#[test]
fn dates_stay_out_of_git() {
    let p = Project::new("chronology");
    let ignore = std::fs::read_to_string(p.dir.path().join(".gitignore")).unwrap();
    assert!(ignore.lines().any(|line| line == ".phronesis/*"));
    assert!(!ignore.contains("work-calendar"), "{ignore}");
}

#[test]
fn a_closed_time_blocks_commits_and_pushes_and_nothing_else() {
    let p = Project::new("chronology");
    p.all_day("outside_work_hours", "block", json!({}));
    for command in [
        "git commit -m x",
        "git push",
        "git -C sub commit -m x",
        "git --no-pager push origin topic",
        "cargo test && git commit -m x",
    ] {
        let (code, out) = p.bash(command);
        assert_eq!(code, 2, "{command}: {out}");
        assert!(out.contains("00:00-24:00 UTC"), "{command}: {out}");
    }
    for command in [
        "git status",
        "git stash push",
        "git log --grep commit",
        "ls",
    ] {
        let (code, out) = p.bash(command);
        assert_eq!(code, 0, "{command}: {out}");
    }
}

#[test]
fn a_project_can_choose_a_reminder_instead() {
    let p = Project::new("chronology");
    p.all_day("outside_work_hours", "warn", json!({}));
    let (code, out) = p.bash("git push");
    assert_ne!(code, 2, "{out}");
    assert!(
        out.contains("prefers not to have commits and pushes now"),
        "{out}"
    );
}

#[test]
fn each_mode_opens_and_closes_commits() {
    let p = Project::new("chronology");
    for (allow, days_off, blocked) in [
        ("outside_work_hours", json!({}), true),
        ("during_work_hours", json!({}), false),
        // A day off has no work hours.
        ("outside_work_hours", days_off_now(), false),
        ("during_work_hours", days_off_now(), true),
        ("anytime", json!({}), false),
        ("anytime", days_off_now(), false),
    ] {
        let case = format!("{allow}, days off {days_off}");
        p.all_day(allow, "block", days_off);
        // Other packs may still warn about a commit.
        let (code, out) = p.bash("git commit -m x");
        assert_eq!(code == 2, blocked, "{case}: {out}");
        assert_eq!(out.contains("work hours"), blocked, "{case}: {out}");
    }
}

#[test]
fn without_a_calendar_the_rules_stay_quiet() {
    let p = Project::new("chronology");
    std::fs::remove_file(p.calendar_path()).unwrap();
    // Other packs may still warn about a commit.
    let (code, out) = p.bash("git commit -m x");
    assert_ne!(code, 2, "{out}");
    assert!(!out.contains("work hours"), "{out}");
}

#[test]
fn codex_follows_the_same_calendar() {
    let p = Project::new("chronology");
    p.all_day("outside_work_hours", "block", json!({}));
    let body = p.codex("git commit -m x");
    assert_eq!(
        body["hookSpecificOutput"]["permissionDecision"], "deny",
        "{body}"
    );
    p.all_day("outside_work_hours", "block", days_off_now());
    let body = p.codex("git commit -m x");
    assert_ne!(
        body["hookSpecificOutput"]["permissionDecision"], "deny",
        "{body}"
    );
}

#[test]
fn a_release_freeze_holds_releases_but_not_ordinary_work() {
    let p = Project::new("chronology");
    let freeze = |during: &str| {
        let calendar = json!({"version":1,"timezone":"UTC",
            "allow_commits":"anytime",
            "release_freeze":[{"days":EVERY_DAY,"start":"00:00","end":"24:00"}],
            "during_release_freeze":during});
        std::fs::write(p.calendar_path(), calendar.to_string()).unwrap();
    };
    freeze("block");
    for command in [
        "cargo publish -p example",
        "cargo +stable publish",
        "npm publish",
        "twine upload dist/*",
        "gh release create v1.2.3",
        "git push --tags",
        "git push origin main --follow-tags",
        "git push origin v1.2.3",
        "git push origin example-v1.2.3",
        "git push origin refs/tags/nightly",
        "cargo test && git -C sub push origin v1.2.3",
    ] {
        let (code, out) = p.bash(command);
        assert_eq!(code, 2, "{command}: {out}");
        assert!(out.contains("release freeze"), "{command}: {out}");
    }
    for command in [
        "git push origin topic",
        "git push -u origin fix/issue-12",
        "cargo build --release",
        "gh release list",
        "git tag v1.2.3",
        "npm run publish-docs",
    ] {
        let (code, out) = p.bash(command);
        assert_ne!(code, 2, "{command}: {out}");
        assert!(!out.contains("release freeze"), "{command}: {out}");
    }
    freeze("warn");
    let (code, out) = p.bash("cargo publish");
    assert_ne!(code, 2, "{out}");
    assert!(out.contains("prefers not to release now"), "{out}");
}

#[cfg(unix)]
#[test]
fn the_demo_script_shows_each_outcome() {
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/chronology/demo.sh");
    let out = Command::new("bash")
        .arg(script)
        .arg(env!("CARGO_BIN_EXE_phr-mcp"))
        .output()
        .expect("run demo");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for line in [
        "git status -> allowed",
        "cargo publish -> blocked",
        "git push origin v1.2.3 -> blocked",
        "git push origin my-topic -> allowed",
    ] {
        assert!(text.contains(line), "missing {line:?} in:\n{text}");
    }
    let commits: Vec<&str> = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("git commit -m demo -> "))
        .collect();
    assert_eq!(
        commits,
        ["blocked", "allowed", "allowed", "allowed", "blocked"],
        "{text}"
    );
}

fn check_release(calendar: &std::path::Path, at: Option<&str>) -> (Option<i32>, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_phr-mcp"));
    command
        .args(["chronology", "check-release", "--calendar"])
        .arg(calendar);
    if let Some(at) = at {
        command.args(["--at", at]);
    }
    let out = command.output().expect("run check");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code(), text)
}

#[test]
fn check_release_answers_for_ci() {
    let example = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/chronology/no-friday-releases.json");
    for (at, code, text) in [
        ("2030-06-14T11:59:00+02:00", 0, "release allowed"),
        (
            "2030-06-14T15:00:00+02:00",
            3,
            "release held: Fri 2030-06-14 15:00 is in the release freeze 12:00-24:00, \
             until Mon 2030-06-17 00:00 (Europe/Berlin)",
        ),
        ("2030-06-17T00:00:00+02:00", 0, "release allowed"),
    ] {
        let (got, out) = check_release(&example, Some(at));
        assert_eq!(got, Some(code), "{at}: {out}");
        assert!(out.contains(text), "{at}: {out}");
    }
}

#[test]
fn check_release_uses_the_clock_and_honors_warn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("calendar.json");
    for (during, code, text) in [
        ("block", 3, "no end in the next week"),
        ("warn", 0, "with a warning"),
    ] {
        let calendar = json!({"version":1,"timezone":"UTC","during_release_freeze":during,
            "release_freeze":[{"days":EVERY_DAY,"start":"00:00","end":"24:00"}]});
        std::fs::write(&path, calendar.to_string()).unwrap();
        let (got, out) = check_release(&path, None);
        assert_eq!(got, Some(code), "{out}");
        assert!(out.contains(text), "{out}");
    }
}

#[test]
fn check_release_never_passes_without_a_valid_calendar() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("calendar.json");
    let (got, out) = check_release(&path, None);
    assert_eq!(got, Some(2), "{out}");
    std::fs::write(&path, r#"{"version":1,"timezone":"Nowhere/Land"}"#).unwrap();
    let (got, out) = check_release(&path, None);
    assert_eq!(got, Some(2), "{out}");
    assert!(out.contains("Nowhere/Land"), "{out}");
}

#[test]
fn check_release_json_follows_daylight_saving() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("calendar.json");
    // Berlin moves from UTC+1 to UTC+2 on March 31, 2030.
    let calendar = json!({"version":1,"timezone":"Europe/Berlin",
        "release_freeze":[{"days":["Fri"],"start":"12:00","end":"18:00"}]});
    std::fs::write(&path, calendar.to_string()).unwrap();
    for (at, code) in [
        ("2030-03-29T10:59:00Z", 0),
        ("2030-03-29T11:00:00Z", 3),
        ("2030-04-05T09:59:00Z", 0),
        ("2030-04-05T10:00:00Z", 3),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
            .args(["chronology", "check-release", "--json", "--at", at])
            .arg("--calendar")
            .arg(&path)
            .env("TZ", "Pacific/Auckland")
            .output()
            .expect("run check");
        assert_eq!(out.status.code(), Some(code), "{at}");
        let body: Value = serde_json::from_slice(&out.stdout).expect("JSON");
        assert_eq!(body["allowed"], code == 0, "{body}");
        assert_eq!(body["timezone"], "Europe/Berlin");
        if code == 3 {
            assert_eq!(body["freeze"], "12:00-18:00");
            assert_eq!(body["until"], format!("{}T18:00:00", &at[..10]));
        }
    }
}
