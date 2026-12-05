#![cfg(unix)]

use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const CASE: &str = "sample__project-123";
const FAKE: &str = r#"#!/bin/sh
set -eu
while [ "$#" -gt 0 ]; do
  case "$1" in
    -p) predictions="$2"; shift 2 ;;
    -id) run="$2"; shift 2 ;;
    *) shift ;;
  esac
done
case "$predictions" in *control*) arm=control ;; *) arm=treatment ;; esac
if [ "$arm" = treatment ] && [ "${FAKE_MODE:-both}" = fail ]; then exit 4; fi
case "$run" in ""|*/*) exit 8 ;; esac
mkdir -p "logs/evaluation/$run"
case_id=sample__project-123
resolved='[]'; unresolved='[]'
case "${FAKE_MODE:-both}" in
  missing) printf '{}\n' > "logs/evaluation/$run/results.json"; exit 0 ;;
  mismatch) case_id=unsubmitted ;;
esac
if [ "$arm" = control ]; then
  resolved="[\"$case_id\"]"
else
  unresolved="[\"$case_id\"]"
fi
printf '{"schema_version":2,"submitted_ids":["%s"],"completed_ids":["%s"],"incomplete_ids":["elsewhere"],"resolved_ids":%s,"unresolved_ids":%s,"error_ids":[],"empty_patch_ids":[],"ambiguous_failure_ids":[],"infra_failure_ids":[]}\n' "$case_id" "$case_id" "$resolved" "$unresolved" > "logs/evaluation/$run/results.json"
"#;

struct Fixture {
    tmp: TempDir,
    runs: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let checkout = tmp.path().join("swe-bench");
        fs::create_dir(&checkout)?;
        let bin = tmp.path().join(".venv/bin");
        fs::create_dir_all(&bin)?;
        fs::write(bin.join("python"), FAKE)?;
        fs::set_permissions(bin.join("python"), fs::Permissions::from_mode(0o755))?;
        ensure!(Command::new("git").args(["init", "-q"]).current_dir(tmp.path()).status()?.success());
        let runs = tmp.path().join("bench/results/smoke/runs");
        for arm in ["control", "treatment"] {
            let dir = runs.join(CASE).join(arm);
            fs::create_dir_all(&dir)?;
            fs::write(dir.join("patch.diff"), "fictional benchmark patch")?;
            fs::write(dir.join("record.json"), serde_json::to_vec(&json!({
                "instance_id": CASE, "arm": arm, "exit": {"type": "completed"},
                "resolved": null, "turns": 1, "tokens_in": null, "tokens_out": null,
                "wall_clock_secs": 0, "diff_bytes": 27, "audit": null,
                "governance": if arm == "control" { Value::Null } else { json!({"blocks":{},"warns":{},"fail_closed":0}) }
            }))?)?;
        }
        Ok(Self { tmp, runs })
    }

    fn invoke(&self, arm: &str, mode: &str) -> Result<Output> {
        Ok(Command::new(env!("CARGO_BIN_EXE_phr-bench"))
            .args(["verify", "--run-id", "smoke", "--arm", arm, "--swebench-path"]).arg(self.tmp.path().join("swe-bench"))
            .env("FAKE_MODE", mode).current_dir(self.tmp.path()).output()?)
    }

    fn score(&self, arm: &str) -> Result<Value> {
        let report: Value = serde_json::from_slice(&fs::read(self.runs.join(CASE).join(arm).join("record.json"))?)?;
        Ok(report["resolved"].clone())
    }

    fn results(&self) -> &Path {
        self.runs.parent().expect("runs exists below results")
    }
}

#[test]
fn failing_arm_cannot_inherit_a_stale_pass() -> Result<()> {
    let f = Fixture::new()?;
    let got = f.invoke("both", "fail")?;
    assert!(!got.status.success(), "{}", String::from_utf8_lossy(&got.stdout));
    assert_eq!(f.score("control")?, json!(true));
    assert_eq!(f.score("treatment")?, Value::Null);
    assert!(!f.results().join("verify.json").exists());
    Ok(())
}

#[test]
fn retries_clear_old_status_and_do_not_share_results() -> Result<()> {
    let f = Fixture::new()?;
    let got = f.invoke("both", "both")?;
    assert!(got.status.success(), "{}", String::from_utf8_lossy(&got.stderr));
    assert_eq!(f.score("control")?, json!(true));
    assert_eq!(f.score("treatment")?, json!(false));
    let got = f.invoke("treatment", "fail")?;
    assert!(!got.status.success());
    assert_eq!(f.score("treatment")?, Value::Null);
    assert_eq!(f.score("control")?, json!(true));
    assert!(!f.results().join("verify.json").exists());
    Ok(())
}

#[test]
fn malformed_or_wrong_instance_report_is_not_scored() -> Result<()> {
    let f = Fixture::new()?;
    for mode in ["missing", "mismatch"] {
        let got = f.invoke("control", mode)?;
        assert!(!got.status.success(), "{mode} incorrectly treated as a completed verification");
        assert_eq!(f.score("control")?, Value::Null);
    }
    Ok(())
}
