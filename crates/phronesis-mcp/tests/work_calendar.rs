use chrono::{DateTime, Utc};
use phronesis_mcp::work_calendar::facts_at;
use serde_json::{Value, json};
/// A made-up holiday calendar, in the field names older calendars use.
fn calendar() -> Value {
    json!({"version":1,"timezone":"America/New_York","holiday_years":[2026],
        "company_holidays":{"2026-01-14":"Winter Day","2026-04-08":"Founders' Day",
        "2026-08-14":"Summer Friday","2026-11-19":"Harvest Day"},"personal_vacation":{}})
}
fn root(config: &Value) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("fixture");
    std::fs::create_dir(dir.path().join(".phronesis")).expect("config dir");
    std::fs::write(
        dir.path().join(".phronesis/work-calendar.json"),
        config.to_string(),
    )
    .expect("calendar");
    dir
}
fn blocked(dir: &tempfile::TempDir, at: &str) -> bool {
    facts_at(dir.path(), at.parse().expect("instant"))
        .expect("valid calendar")
        .iter()
        .any(|f| f.predicate == "business_hours_local" && f.args == ["true"])
}
#[test]
fn all_configured_holidays_are_exempt_at_noon() {
    let config = calendar();
    let dir = root(&config);
    for date in config["company_holidays"]
        .as_object()
        .expect("dates")
        .keys()
    {
        assert!(
            !blocked(&dir, &format!("{date}T17:00:00Z")),
            "holiday {date}"
        );
    }
}
#[test]
fn ordinary_workdays_and_unlisted_dates_still_count_as_work() {
    let dir = root(&calendar());
    for at in [
        "2026-11-25T17:00:00Z",
        "2026-11-30T17:00:00Z",
        "2026-06-19T16:00:00Z",
        "2026-11-11T17:00:00Z",
        "2027-11-25T17:00:00Z",
    ] {
        assert!(blocked(&dir, at), "workday {at}");
    }
}
#[test]
fn work_hours_observe_dst_and_exclude_weekends() {
    let dir = root(&calendar());
    for (at, expected) in [
        ("2026-11-30T13:59:00Z", false),
        ("2026-11-30T14:00:00Z", true),
        ("2026-11-30T21:59:00Z", true),
        ("2026-11-30T22:00:00Z", false),
        ("2026-07-06T12:59:00Z", false),
        ("2026-07-06T13:00:00Z", true),
        ("2026-07-06T21:00:00Z", false),
        ("2026-11-28T17:00:00Z", false),
        ("2026-11-29T17:00:00Z", false),
    ] {
        assert_eq!(blocked(&dir, at), expected, "{at}");
    }
}
#[test]
fn personal_vacation_only_exempts_exact_configured_date() {
    let mut config = calendar();
    config["personal_vacation"] = json!({"2026-11-30":"Vacation"});
    let dir = root(&config);
    assert!(!blocked(&dir, "2026-11-30T17:00:00Z"));
    assert!(blocked(&dir, "2026-12-01T17:00:00Z"));
}
#[test]
fn missing_calendar_preserves_existing_local_clock_behavior() {
    let dir = tempfile::tempdir().expect("fixture");
    let now: DateTime<Utc> = "2026-11-25T17:00:00Z".parse().expect("instant");
    let local = now.with_timezone(&chrono::Local);
    use chrono::{Datelike, Timelike};
    let expected = local.weekday().number_from_monday() <= 5 && (9..17).contains(&local.hour());
    assert_eq!(blocked(&dir, "2026-11-25T17:00:00Z"), expected);
}
#[test]
fn invalid_calendar_fails_closed_instead_of_granting_exemptions() {
    for (key, value) in [
        ("version", json!(2)),
        ("allow_commits", json!("sometimes")),
        ("when_not_allowed", json!("maybe")),
        (
            "work_hours",
            json!({"days":["Mon"],"start":"9am","end":"17:00"}),
        ),
        (
            "work_hours",
            json!({"days":["Mon"],"start":"09:60","end":"17:00"}),
        ),
        (
            "work_hours",
            json!({"days":["Mon"],"start":"09:00","end":"24:01"}),
        ),
        (
            "work_hours",
            json!({"days":["Mon"],"start":"22:00","end":"06:00"}),
        ),
        (
            "work_hours",
            json!({"days":["Funday"],"start":"09:00","end":"17:00"}),
        ),
        ("timezone", json!("Not/AZone")),
        ("company_holidays", json!({"2026-02-30":"bad"})),
        ("company_holidays", json!({"2027-02-03":"undeclared year"})),
        ("personal_vacation", json!({"tomorrow":"bad"})),
        ("typo", json!(true)),
    ] {
        let mut config = calendar();
        config[key] = value;
        let dir = root(&config);
        assert!(
            facts_at(dir.path(), "2026-11-30T17:00:00Z".parse().expect("instant")).is_err(),
            "{key}"
        );
    }
}
#[test]
fn calendar_reports_date_off_reason_and_unconfigured_year() {
    let dir = root(&calendar());
    let facts =
        facts_at(dir.path(), "2026-11-19T22:00:00Z".parse().expect("instant")).expect("facts");
    assert!(facts.iter().any(|f| f.predicate == "work_calendar_day_off"
        && f.args == ["2026-11-19", "holiday", "Harvest Day"]));
    let facts =
        facts_at(dir.path(), "2027-11-25T17:00:00Z".parse().expect("instant")).expect("facts");
    assert!(
        facts
            .iter()
            .any(|f| f.predicate == "work_calendar_status" && f.args == ["unconfigured_year"])
    );
}

fn hook(dir: &tempfile::TempDir, args: &[&str]) -> std::process::Output {
    hook_input(
        dir,
        args,
        json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"echo calendar-probe"}}),
    )
}
fn hook_input(dir: &tempfile::TempDir, args: &[&str], payload: Value) -> std::process::Output {
    use std::io::Write;
    use std::process::{Command, Stdio};
    if !dir.path().join(".phronesis/rules.json").exists() {
        std::fs::write(dir.path().join(".phronesis/rules.json"), r#"{"version":2,"rules":[{"id":"calendar-gate","phase":"pre","when":[{"bash_command_matches":"git\\s+commit\\b"},{"business_hours_local":"true"}],"then":{"block":"work hours"}}]}"#).expect("rules");
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
        .args(args)
        .env("PHRONESIS_PROJECT_ROOT", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("hook");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(payload.to_string().as_bytes())
        .expect("payload");
    child.wait_with_output().expect("hook result")
}
#[test]
fn malformed_calendar_blocks_pre_check() {
    let dir = root(&json!({"version":999}));
    let output = hook(&dir, &["pre-check"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("work-calendar"), "{text}");
}
#[test]
fn malformed_calendar_denies_codex_hook() {
    let dir = root(&json!({"version":999}));
    let output = hook(&dir, &["codex-hook", "PreToolUse"]);
    let body: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert_eq!(
        body["hookSpecificOutput"]["permissionDecision"], "deny",
        "{body}"
    );
}

#[test]
fn malformed_calendar_can_be_repaired_but_not_bypassed_by_other_edit() {
    for args in [&["pre-check"][..], &["codex-hook", "PreToolUse"][..]] {
        for (path, allowed) in [
            (".phronesis/work-calendar.json", true),
            ("src/unrelated.rs", false),
        ] {
            let dir = root(&json!({"version":999}));
            let payload = if args[0] == "pre-check" {
                json!({"hook_event_name":"PreToolUse","tool_name":"Write",
                    "tool_input":{"file_path":dir.path().join(path),"content":"{}"}})
            } else {
                json!({"hook_event_name":"PreToolUse","tool_name":"apply_patch","tool_input":{
                    "command":format!("*** Begin Patch\n*** Update File: {path}\n@@\n-{{\"version\":999}}\n+{{}}\n*** End Patch\n")}})
            };
            let output = hook_input(&dir, args, payload);
            if args[0] == "pre-check" {
                assert_eq!(
                    output.status.code() == Some(0),
                    allowed,
                    "{path}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            } else {
                let body: Value = serde_json::from_slice(&output.stdout).expect("JSON");
                assert_eq!(
                    body["hookSpecificOutput"]["permissionDecision"] != "deny",
                    allowed,
                    "{path}: {body}"
                );
            }
        }
    }
}
#[cfg(feature = "rhai")]
#[test]
fn calendar_facts_cannot_be_forged_by_predicate_providers() {
    for name in [
        "work_calendar_day_off",
        "work_calendar_status",
        "commits_closed_now",
        "release_freeze_now",
    ] {
        assert!(phronesis_mcp::predicate_provider::reserved_predicates().is_reserved(name));
    }
}

#[test]
fn calendar_repair_cannot_delete_calendar_or_smuggle_another_edit() {
    for patch in [
        "*** Begin Patch\n*** Delete File: .phronesis/work-calendar.json\n*** End Patch\n",
        "*** Begin Patch\n*** Update File: .phronesis/work-calendar.json\n@@\n-{}\n+{}\n*** Add File: src/unrelated.rs\n+fn example() {}\n*** End Patch\n",
    ] {
        let dir = root(&json!({"version":999}));
        let output = hook_input(
            &dir,
            &["codex-hook", "PreToolUse"],
            json!({"hook_event_name":"PreToolUse",
            "tool_name":"apply_patch","tool_input":{"command":patch}}),
        );
        let body: Value = serde_json::from_slice(&output.stdout).expect("JSON");
        assert_eq!(
            body["hookSpecificOutput"]["permissionDecision"], "deny",
            "{body}"
        );
    }
}

#[test]
fn repair_still_obeys_other_rules() {
    for args in [&["pre-check"][..], &["codex-hook", "PreToolUse"][..]] {
        let dir = root(&json!({"version":999}));
        std::fs::write(dir.path().join(".phronesis/rules.json"), json!({"version":2,"rules":[{"id":"repair-policy","phase":"pre","when":[{"file_path_matches":"work-calendar.json"}],"then":{"block":"independent repair policy"}}]}).to_string()).expect("rules");
        let payload = if args[0] == "pre-check" {
            json!({"tool_name":"Write","tool_input":{"file_path":dir.path().join(".phronesis/work-calendar.json"),"content":"{}"}})
        } else {
            json!({"hook_event_name":"PreToolUse","tool_name":"apply_patch","tool_input":{"command":"*** Begin Patch\n*** Update File: .phronesis/work-calendar.json\n@@\n-{}\n+{}\n*** End Patch"}})
        };
        let out = hook_input(&dir, args, payload);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains("independent repair policy"), "{text}");
        if args[0] == "pre-check" {
            assert_eq!(out.status.code(), Some(2));
        } else {
            assert_eq!(
                serde_json::from_slice::<Value>(&out.stdout).expect("json")["hookSpecificOutput"]["permissionDecision"],
                "deny"
            );
        }
    }
}

#[test]
fn malformed_calendar_move_is_denied() {
    let dir = root(&json!({"version":999}));
    let out = hook_input(
        &dir,
        &["codex-hook", "PreToolUse"],
        json!({"hook_event_name":"PreToolUse","tool_name":"apply_patch","tool_input":{"command":"*** Begin Patch\n*** Update File: .phronesis/work-calendar.json\n*** Move to: .phronesis/other.json\n@@\n-{}\n+{}\n*** End Patch"}}),
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).expect("json")["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
}

#[test]
fn oversized_and_unreadable_calendars_fail_closed() {
    let dir = root(&calendar());
    let path = dir.path().join(".phronesis/work-calendar.json");
    std::fs::write(&path, vec![b' '; 65537]).expect("oversize");
    let at = "2026-11-30T17:00:00Z".parse().expect("instant");
    assert!(
        facts_at(dir.path(), at)
            .expect_err("oversize")
            .to_string()
            .contains("64 KiB")
    );
    std::fs::remove_file(&path).expect("fixture remove");
    std::fs::create_dir(&path).expect("unreadable file fixture");
    assert!(facts_at(dir.path(), at).is_err());
}

#[test]
fn future_vacation_leap_day_overlap_and_date_boundary() {
    let mut c = calendar();
    c["personal_vacation"] = json!({"2028-02-29":"Leap vacation","2026-11-19":"Overlap"});
    let dir = root(&c);
    assert!(!blocked(&dir, "2028-02-29T17:00:00Z"));
    let f = facts_at(dir.path(), "2026-11-20T04:59:59Z".parse().expect("instant")).expect("facts");
    assert!(f.iter().any(|f| f.predicate == "work_calendar_day_off"
        && f.args[0] == "2026-11-19"
        && f.args[1] == "holiday"));
    for at in [
        "2026-03-08T06:59:59Z",
        "2026-03-08T07:00:00Z",
        "2026-11-01T05:59:59Z",
        "2026-11-01T06:00:00Z",
    ] {
        assert!(!blocked(&dir, at));
    }
}

#[cfg(unix)]
#[test]
fn external_calendar_symlink_does_not_grant_repair_exception() {
    let dir = root(&json!({"version":999}));
    let outside = tempfile::NamedTempFile::new().expect("outside");
    std::fs::write(outside.path(), "broken").expect("invalid");
    let path = dir.path().join(".phronesis/work-calendar.json");
    std::fs::remove_file(&path).expect("fixture remove");
    std::os::unix::fs::symlink(outside.path(), &path).expect("link");
    let out = hook_input(
        &dir,
        &["pre-check"],
        json!({"tool_name":"Write","tool_input":{"file_path":path,"content":"{}"}}),
    );
    assert_eq!(out.status.code(), Some(2));
}

fn closed(config: &Value, at: &str) -> Option<Vec<String>> {
    let dir = root(config);
    facts_at(dir.path(), at.parse().expect("instant"))
        .expect("valid calendar")
        .into_iter()
        .find(|f| f.predicate == "commits_closed_now")
        .map(|f| f.args)
}

#[test]
fn each_mode_is_the_reverse_of_the_other() {
    // A made-up week, Tuesday to Thursday, 10:30 to 15:15, closed December 2.
    let mut config = json!({"version":1,"timezone":"Europe/Lisbon","when_not_allowed":"warn",
        "work_hours":{"days":["Tue","Wed","Thu"],"start":"10:30","end":"15:15"},
        "days_off":{"2026-12-02":"Office move"}});
    let hours = "work hours, Tue, Wed, Thu 10:30-15:15 Europe/Lisbon";
    // Lisbon is on UTC in winter.
    for (at, working, note) in [
        ("2026-12-01T10:29:59Z", false, ""),
        ("2026-12-01T10:30:00Z", true, ""),
        ("2026-12-01T15:14:59Z", true, ""),
        ("2026-12-01T15:15:00Z", false, ""),
        ("2026-11-30T12:00:00Z", false, ""),
        ("2026-12-02T12:00:00Z", false, "; today is a day off"),
        ("2026-12-04T12:00:00Z", false, ""),
    ] {
        let fact = |word: &str| {
            vec![
                "warn".to_string(),
                format!("allowed only {word} {hours}{note}"),
            ]
        };
        config["allow_commits"] = json!("outside_work_hours");
        assert_eq!(
            closed(&config, at),
            working.then(|| fact("outside")),
            "{at}"
        );
        config["allow_commits"] = json!("during_work_hours");
        assert_eq!(
            closed(&config, at),
            (!working).then(|| fact("during")),
            "{at}"
        );
        config["allow_commits"] = json!("anytime");
        assert_eq!(closed(&config, at), None, "{at}");
    }
}

/// `calendar()` has the older field names and no `allow_commits`.
#[test]
fn an_older_calendar_still_allows_commits_outside_work_hours() {
    let mut config = calendar();
    config["personal_vacation"] = json!({"2026-11-24":"Day off"});
    assert!(closed(&config, "2026-11-25T17:00:00Z").is_some());
    for at in [
        "2026-11-25T23:00:00Z",
        "2026-11-19T17:00:00Z",
        "2026-11-24T17:00:00Z",
    ] {
        assert_eq!(closed(&config, at), None, "{at}");
    }
}

#[test]
fn without_a_calendar_commits_are_never_closed() {
    let dir = tempfile::tempdir().expect("fixture");
    for hour in 0..24 {
        let at = format!("2026-12-02T{hour:02}:00:00Z");
        let facts = facts_at(dir.path(), at.parse().expect("instant")).expect("facts");
        assert!(facts.iter().all(|f| f.predicate != "commits_closed_now"));
    }
}

#[test]
fn no_holiday_years_means_no_stale_year_warning() {
    let dir = root(&json!({"version":1,"timezone":"local"}));
    let facts =
        facts_at(dir.path(), "2031-03-04T12:00:00Z".parse().expect("instant")).expect("facts");
    assert!(
        facts
            .iter()
            .any(|f| f.predicate == "work_calendar_status" && f.args == ["current"])
    );
}

fn example(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/chronology")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).expect("example")).expect("JSON")
}

fn has(config: &Value, predicate: &str, at: &str) -> bool {
    let dir = root(config);
    facts_at(dir.path(), at.parse().expect("instant"))
        .expect("valid calendar")
        .iter()
        .any(|f| f.predicate == predicate)
}

/// What `examples/chronology/README.md` says about each calendar.
#[test]
fn the_example_calendars_do_what_their_readme_says() {
    for (name, at, open) in [
        // Wednesday, one minute each side of 17:30 in Chicago (UTC-5).
        ("staffed-hours.json", "2030-06-12T22:29:00Z", true),
        ("staffed-hours.json", "2030-06-12T22:30:00Z", false),
        ("staffed-hours.json", "2030-06-15T18:00:00Z", false),
        // Lisbon is UTC+1 in June.
        ("evenings-only.json", "2030-06-12T16:59:00Z", false),
        ("evenings-only.json", "2030-06-12T17:00:00Z", true),
        ("outside-opening-hours.json", "2030-06-11T09:00:00Z", false),
        ("outside-opening-hours.json", "2030-06-10T09:00:00Z", true),
        // 17:00 UTC: 18:00 in Lisbon, 13:00 in Toronto.
        ("two-zones-lisbon.json", "2030-06-12T17:00:00Z", false),
        ("two-zones-toronto.json", "2030-06-12T17:00:00Z", true),
        // Noon in Sydney (UTC+10), Tuesday June 25 and a week later.
        ("holidays.json", "2030-06-25T02:00:00Z", false),
        ("holidays.json", "2030-07-02T02:00:00Z", true),
        ("no-friday-releases.json", "2030-06-12T10:00:00Z", true),
    ] {
        assert_eq!(closed(&example(name), at).is_none(), open, "{name} {at}");
    }
}

#[test]
fn friday_afternoon_freeze_lasts_until_monday() {
    let config = example("no-friday-releases.json");
    // Berlin is UTC+2 in June; June 14, 2030 is a Friday.
    for (at, frozen) in [
        ("2030-06-14T09:59:59Z", false),
        ("2030-06-14T10:00:00Z", true),
        ("2030-06-15T12:00:00Z", true),
        ("2030-06-16T21:59:59Z", true),
        ("2030-06-16T22:00:00Z", false),
    ] {
        assert_eq!(has(&config, "release_freeze_now", at), frozen, "{at}");
    }
}

#[test]
fn a_day_off_does_not_lift_a_release_freeze() {
    let mut config = example("no-friday-releases.json");
    config["days_off"] = json!({"2030-06-14":"Trip"});
    assert!(has(&config, "release_freeze_now", "2030-06-14T12:00:00Z"));
}
