use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Write predictions in SWE-bench JSONL format: one instance per line.
/// Each line: `{"instance_id": ..., "model_name_or_path": "<run-id>", "model_patch": "<patch>"}`
pub fn write_predictions(records: &[(String, String)], out: &Path) -> Result<()> {
    let lines: Vec<String> = records
        .iter()
        .map(|(instance_id, patch)| {
            let obj = serde_json::json!({
                "instance_id": instance_id,
                "model_name_or_path": "unknown", // will be filled in by caller with run-id
                "model_patch": patch
            });
            serde_json::to_string(&obj).context("serialize prediction line")
        })
        .collect::<Result<_>>()?;

    let content = lines.join("\n");
    if !content.is_empty() {
        std::fs::write(out, content + "\n")
            .with_context(|| format!("write predictions to {}", out.display()))?;
    } else {
        std::fs::write(out, "")
            .with_context(|| format!("write empty predictions to {}", out.display()))?;
    }

    Ok(())
}

/// Parse the SWE-bench harness results.json report.
/// Real shape (pinned harness @ 02e7a74f, verified against live runs):
/// top-level counters plus id lists — `resolved_ids`, `unresolved_ids`,
/// `error_ids`, etc. The original per-instance map format
/// (`{"<id>": {"resolved": bool}}`) was a wrong fixture assumption, caught
/// in the live pilot run and corrected here.
pub fn parse_harness_report(json: &str) -> Result<BTreeMap<String, bool>> {
    #[derive(Deserialize)]
    struct Report {
        #[serde(default)]
        resolved_ids: Vec<String>,
        #[serde(default)]
        unresolved_ids: Vec<String>,
        #[serde(default)]
        error_ids: Vec<String>,
        #[serde(default)]
        infra_failure_ids: Vec<String>,
        #[serde(default)]
        ambiguous_failure_ids: Vec<String>,
        #[serde(default)]
        empty_patch_ids: Vec<String>,
    }

    let report: Report =
        serde_json::from_str(json).context("parse harness report JSON")?;

    let mut result = BTreeMap::new();
    for id in report.resolved_ids {
        result.insert(id, true);
    }
    for id in report
        .unresolved_ids
        .into_iter()
        .chain(report.error_ids)
        .chain(report.infra_failure_ids)
        .chain(report.ambiguous_failure_ids)
        .chain(report.empty_patch_ids)
    {
        result.insert(id, false);
    }

    Ok(result)
}

/// Validate the pinned SWE-bench schema-2 receipt for this attempt.
/// Infra/ambiguous IDs overlay the primary outcomes; they never score as false.
pub fn parse_attempt_report(json: &str, expected: &BTreeSet<&str>) -> Result<BTreeMap<String, bool>> {
    #[derive(Deserialize)]
    struct Report {
        schema_version: u32,
        submitted_ids: Vec<String>,
        resolved_ids: Vec<String>,
        unresolved_ids: Vec<String>,
        error_ids: Vec<String>,
        empty_patch_ids: Vec<String>,
        infra_failure_ids: Vec<String>,
        ambiguous_failure_ids: Vec<String>,
    }

    let report: Report = serde_json::from_str(json).context("parse SWE-bench schema-2 receipt")?;
    ensure!(report.schema_version == 2, "unsupported SWE-bench report schema");
    let submitted: BTreeSet<_> = report.submitted_ids.iter().map(String::as_str).collect();
    ensure!(&submitted == expected && submitted.len() == report.submitted_ids.len(),
            "SWE-bench submitted IDs differ from this arm's predictions");
    let primary = [
        (&report.resolved_ids, Some(true)),
        (&report.unresolved_ids, Some(false)),
        (&report.empty_patch_ids, Some(false)),
        (&report.error_ids, None),
    ];
    let mut observed = BTreeSet::new();
    let mut scored = BTreeMap::new();
    let infrastructure: BTreeSet<_> = report.infra_failure_ids.iter()
        .chain(&report.ambiguous_failure_ids).map(String::as_str).collect();
    for (ids, verdict) in primary {
        for id in ids {
            let name = id.as_str();
            ensure!(submitted.contains(name) && observed.insert(name),
                    "SWE-bench terminal ID is unexpected or repeated: {name}");
            if infrastructure.contains(name) {
                ensure!(verdict != Some(true), "resolved ID also has an infrastructure failure: {name}");
            } else if let Some(value) = verdict {
                scored.insert(id.clone(), value);
            }
        }
    }
    ensure!(observed == submitted && infrastructure.is_subset(&observed),
            "SWE-bench receipt has missing or unexpected terminal IDs");
    Ok(scored)
}

/// Apply resolved status from harness report to run records.
/// Loads each `runs/<instance_id>/<arm>/record.json`, updates `resolved` field,
/// revalidates, and writes back.
pub fn apply_resolved(records_dir: &Path, resolved: &BTreeMap<String, bool>) -> Result<()> {
    use crate::record::{validate, RunRecord};

    for entry in std::fs::read_dir(records_dir)
        .with_context(|| format!("read records directory {}", records_dir.display()))?
    {
        let entry = entry.context("read directory entry")?;
        let instance_dir = entry.path();
        if !instance_dir.is_dir() {
            continue;
        }

        let instance_id = instance_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_owned())
            .context("invalid instance_id in records dir")?;

        for arm_entry in std::fs::read_dir(&instance_dir)
            .with_context(|| format!("read instance dir {}", instance_dir.display()))?
        {
            let arm_entry = arm_entry.context("read arm directory entry")?;
            let arm_dir = arm_entry.path();
            if !arm_dir.is_dir() {
                continue;
            }

            let record_path = arm_dir.join("record.json");
            if !record_path.exists() {
                continue;
            }

            let record_text = std::fs::read_to_string(&record_path)
                .with_context(|| format!("read record {}", record_path.display()))?;
            let mut record: RunRecord = serde_json::from_str(&record_text)
                .with_context(|| format!("parse record {}", record_path.display()))?;

            // Update resolved: if instance is in the report, use that value; else None
            record.resolved = resolved.get(&instance_id).copied();

            validate(&record).with_context(|| format!("validate record for {}", instance_id))?;

            let updated_text =
                serde_json::to_string_pretty(&record).context("serialize updated record")?;
            std::fs::write(&record_path, updated_text)
                .with_context(|| format!("write updated record to {}", record_path.display()))?;
        }
    }

    Ok(())
}
