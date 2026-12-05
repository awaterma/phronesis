// Main entry point; subcommand bodies arrive with their tasks
use anyhow::{bail, Context, Result};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use phr_bench::corpus::{build_manifest, Slice};
use phr_bench::manifest::{DatasetRef, Manifest};
use phr_bench::record::{Arm, AuditSummary};
use phr_bench::report::ReportExtras;
use phr_bench::{arms, quality, runner, verify};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use sha2::{Digest, Sha256};

/// Dataset id/revision pinned in `bench/scripts/SPIKE-FINDINGS.md` (Task 2).
const DATASET_ID: &str = "SWE-bench/SWE-bench_Multilingual";
const DATASET_REVISION: &str = "846e647b9f33c0b51b739d005d13d85493c9af09";

/// SWE-bench harness checkout path pinned in `bench/scripts/SPIKE-FINDINGS.md` (Task 2).
/// Commit: 02e7a74ffd0b707aab73d203fe87bdc7c76afc8e
/// Must be set as an environment variable SWEBENCH_PATH or provide a CLI arg for a custom path.
/// If not set, defaults to checking ./swe-bench relative to project root.
const SWEBENCH_DEFAULT_SUBDIR: &str = "swe-bench";

#[derive(Parser)]
#[command(name = "phr-bench")]
#[command(about = "A/B benchmark framework for phronesis rules")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Load the pinned SWE-bench dataset, slice it, and write a manifest.
    Corpus {
        #[arg(long, value_enum)]
        slice: SliceArg,
        #[arg(long)]
        seed: u64,
        #[arg(long)]
        out: PathBuf,
    },
    /// Clone and prepare both arms' repositories for a run.
    Arms {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        run_id: String,
    },
    /// Prepare clones and drive claude headless for every manifest task, one arm at a time.
    ///
    /// Source bench/run-env.sh first: the ANTHROPIC_* vars it exports are
    /// injected into each claude child process. Artifacts land under
    /// bench/results/<run-id>/ (clones/ and runs/<instance>/<arm>/), relative
    /// to the current directory.
    Run {
        /// Path to the manifest JSON (dataset ref, seed, caps, tasks).
        #[arg(long)]
        manifest: PathBuf,
        /// Benchmark run id; artifacts land under bench/results/<run-id>/.
        #[arg(long)]
        run_id: String,
        /// Which arm to prepare and run.
        #[arg(long, value_enum)]
        arm: ArmArg,
    },
    /// Verify patches via the official SWE-bench harness and record resolved status.
    ///
    /// Collects all patch.diff artifacts from bench/results/<run-id>/runs/,
    /// builds predictions.jsonl, invokes the pinned SWE-bench harness,
    /// parses results, and updates each run record's resolved field.
    Verify {
        /// Benchmark run id; reads from bench/results/<run-id>/runs/.
        #[arg(long)]
        run_id: String,
        /// Which arms to verify (default: both).
        #[arg(long, value_enum, default_value = "both")]
        arm: ArmFilterArg,
        /// Optional path to the SWE-bench checkout (defaults to SWEBENCH_PATH env var or ./swe-bench).
        #[arg(long)]
        swebench_path: Option<PathBuf>,
    },
    /// Run symmetric audit on both arms' clones for every task.
    ///
    /// For each task: treatment clones use their own init rules;
    /// control clones receive the paired treatment clone's rules.json.
    /// Audit results are written to bench/results/<run-id>/quality.json.
    Quality {
        /// Benchmark run id; reads from bench/results/<run-id>/.
        #[arg(long)]
        run_id: String,
    },
    /// Render the deterministic, self-contained HTML report for a run.
    ///
    /// Loads the run's records and, when present, verify.json and quality.json,
    /// aggregates the paired records, and writes the seven-section report
    /// (plus bench/report/data/ JSON companions) so every number is checkable.
    Report {
        /// Benchmark run id; reads from bench/results/<run-id>/runs/.
        #[arg(long)]
        run_id: String,
        /// Output path for the HTML report (default: bench/report/index.html).
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum SliceArg {
    Pilot,
    Full,
}

impl From<SliceArg> for Slice {
    fn from(value: SliceArg) -> Self {
        match value {
            SliceArg::Pilot => Slice::Pilot,
            SliceArg::Full => Slice::Full,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ArmArg {
    Control,
    Treatment,
}

impl From<ArmArg> for Arm {
    fn from(value: ArmArg) -> Self {
        match value {
            ArmArg::Control => Arm::Control,
            ArmArg::Treatment => Arm::Treatment,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ArmFilterArg {
    Both,
    Control,
    Treatment,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Some(Commands::Corpus { slice, seed, out }) => run_corpus(slice.into(), seed, &out),
        Some(Commands::Arms { manifest, run_id }) => run_arms(&manifest, &run_id),
        Some(Commands::Run {
            manifest,
            run_id,
            arm,
        }) => run_cmd(&manifest, &run_id, arm.into()),
        Some(Commands::Verify {
            run_id,
            arm,
            swebench_path,
        }) => run_verify(&run_id, arm, swebench_path.as_deref()),
        Some(Commands::Quality { run_id }) => run_quality(&run_id),
        Some(Commands::Report { run_id, out }) => run_report(&run_id, out.as_deref()),
        None => {
            let _ = Cli::command().print_help();
            Ok(())
        }
    }
}

fn run_corpus(slice: Slice, seed: u64, out: &Path) -> Result<()> {
    let dataset_jsonl = load_dataset_jsonl()?;
    let dataset = DatasetRef {
        id: DATASET_ID.to_owned(),
        revision: DATASET_REVISION.to_owned(),
    };
    let manifest = build_manifest(&dataset_jsonl, slice, seed, dataset)?;
    let encoded = serde_json::to_vec_pretty(&manifest).context("serialize manifest")?;
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create manifest directory {}", parent.display()))?;
        }
    }
    std::fs::write(out, encoded).with_context(|| format!("write manifest to {}", out.display()))?;
    println!(
        "wrote manifest for {} tasks to {}",
        manifest.tasks.len(),
        out.display()
    );
    Ok(())
}

fn run_arms(manifest_path: &Path, run_id: &str) -> Result<()> {
    validate_run_id(run_id)?;
    let encoded = std::fs::read(manifest_path)
        .with_context(|| format!("read manifest {}", manifest_path.display()))?;
    let manifest: Manifest = serde_json::from_slice(&encoded)
        .with_context(|| format!("parse manifest {}", manifest_path.display()))?;
    let root = project_root()?;
    let clones_dir = root.join("bench/results").join(run_id).join("clones");
    for task in &manifest.tasks {
        for arm in [Arm::Control, Arm::Treatment] {
            let clone = arms::prep(task, arm, &clones_dir).with_context(|| {
                format!("prepare {} arm for {}", arm.as_str(), task.instance_id)
            })?;
            println!(
                "prepared {} arm for {} at {}",
                arm.as_str(),
                task.instance_id,
                clone.display()
            );
        }
    }
    Ok(())
}

fn validate_run_id(run_id: &str) -> Result<()> {
    if run_id.is_empty()
        || run_id == "."
        || run_id == ".."
        || run_id.contains(['/', '\\'])
        || run_id.contains('\0')
    {
        bail!("invalid run id {run_id:?}: must be a single path segment");
    }
    Ok(())
}

/// Invoke the project's pinned Python venv (`bench/.venv`, see
/// `SPIKE-FINDINGS.md`) with a small inline shim that loads the pinned
/// dataset revision and writes it to stdout as JSONL, one instance per line,
/// matching the real SWE-bench_Multilingual columns. Not exercised by
/// tests: tests feed fixture JSONL straight to `build_manifest`.
fn load_dataset_jsonl() -> Result<String> {
    let root = project_root()?;
    let python = root.join("bench/.venv/bin/python");
    let shim = format!(
        "import json\n\
         from datasets import load_dataset\n\
         ds = load_dataset(\"{DATASET_ID}\", split=\"test\", revision=\"{DATASET_REVISION}\")\n\
         for row in ds:\n    print(json.dumps(row))\n"
    );
    let output = Command::new(&python)
        .arg("-c")
        .arg(&shim)
        .output()
        .with_context(|| format!("spawn {}", python.display()))?;
    if !output.status.success() {
        bail!(
            "dataset load shim failed (exit {:?}): {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8(output.stdout).context("dataset shim stdout was not valid UTF-8")
}

fn project_root() -> Result<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .context("spawn git rev-parse --show-toplevel")?;
    if !output.status.success() {
        bail!("git rev-parse --show-toplevel failed");
    }
    let path = String::from_utf8(output.stdout).context("git rev-parse output was not UTF-8")?;
    Ok(PathBuf::from(path.trim()))
}

fn run_cmd(manifest_path: &Path, run_id: &str, arm: Arm) -> Result<()> {
    validate_run_id(run_id)?;
    let manifest_src = std::fs::read_to_string(manifest_path)
        .with_context(|| format!("reading manifest {}", manifest_path.display()))?;
    let manifest: Manifest =
        serde_json::from_str(&manifest_src).context("parsing manifest JSON")?;
    let results_root = Path::new("bench/results").join(run_id);
    let clones_root = results_root.join("clones");
    preflight(&manifest, arm, &clones_root)?;
    println!(
        "run {run_id}: arm={} tasks={} max_turns={} max_wall_clock_secs={}",
        arm.as_str(),
        manifest.tasks.len(),
        manifest.caps.max_turns,
        manifest.caps.max_wall_clock_secs
    );
    let runs_root = results_root.join("runs");
    let mut failures = 0u32;
    for task in &manifest.tasks {
        let clone_dir = match arms::prep(task, arm, &clones_root) {
            Ok(dir) => dir,
            Err(err) => {
                failures += 1;
                eprintln!("prep failed for {}: {err:#}", task.instance_id);
                continue;
            }
        };
        let run_dir = runs_root.join(&task.instance_id).join(arm.as_str());
        match runner::run(task, arm, &clone_dir, &run_dir, &manifest.caps) {
            Ok(rec) => println!(
                "{} [{}] exit={} turns={} wall_clock={}s diff_bytes={} governance={}",
                task.instance_id,
                arm.as_str(),
                rec.exit,
                rec.turns,
                rec.wall_clock_secs,
                rec.diff_bytes,
                rec.governance
                    .as_ref()
                    .map(|g| {
                        format!(
                            "blocks={} warns={} fail_closed={}",
                            g.blocks.len(),
                            g.warns.len(),
                            g.fail_closed
                        )
                    })
                    .unwrap_or_else(|| "none".into())
            ),
            Err(err) => {
                failures += 1;
                eprintln!("run failed for {}: {err:#}", task.instance_id);
            }
        }
    }
    if failures > 0 {
        bail!("{failures} task(s) failed to produce a record");
    }
    Ok(())
}

/// Refuse to mix a fresh run into leftover state: prep clones into fixed
/// paths, so an existing clone dir means the run-id is stale.
fn preflight(manifest: &Manifest, arm: Arm, clones_root: &Path) -> Result<()> {
    for task in &manifest.tasks {
        let dir = clones_root.join(&task.instance_id).join(arm.as_str());
        if dir.exists() {
            bail!(
                "clone dir {} already exists; use a fresh --run-id or remove bench/results first",
                dir.display()
            );
        }
    }
    Ok(())
}

fn run_verify(run_id: &str, arm_filter: ArmFilterArg, swebench_path: Option<&Path>) -> Result<()> {
    validate_run_id(run_id)?;

    let root = project_root()?;
    let results_root = root.join("bench/results").join(run_id);
    let runs_root = results_root.join("runs");

    if !runs_root.exists() {
        bail!("runs directory {} does not exist", runs_root.display());
    }

    // Determine which arms to verify
    let arms_to_verify = match arm_filter {
        ArmFilterArg::Both => vec![Arm::Control, Arm::Treatment],
        ArmFilterArg::Control => vec![Arm::Control],
        ArmFilterArg::Treatment => vec![Arm::Treatment],
    };

    // Invalidate any old summary and selected verdicts before asking the evaluator.
    // An interrupted or rejected retry must not keep a previous green result.
    match std::fs::remove_file(results_root.join("verify.json")) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err).context("invalidate previous verification summary"),
    }
    for arm in &arms_to_verify {
        apply_resolved_to_arm(&runs_root, *arm, &BTreeMap::new())
            .context("clear selected arm's previous verification status")?;
    }

    let swebench = resolve_swebench_path(swebench_path, &root)?
        .canonicalize().context("resolve absolute SWE-bench checkout")?;
    let mut attempts = Vec::new();
    for arm in &arms_to_verify {
        let predictions = collect_predictions(&runs_root, *arm)?;
        if predictions.is_empty() {
            bail!("no patch artifacts to verify for {}", arm.as_str());
        }
        let mut builder = tempfile::Builder::new();
        let prefix = format!("{}-", arm.as_str());
        let attempt = builder.prefix(&prefix).tempdir_in(&results_root)
            .context("create private verifier attempt directory")?.keep();
        let attempt_id = attempt.file_name().and_then(|s| s.to_str())
            .context("verifier attempt directory is not UTF-8")?;
        let preds_path = attempt.join(format!("predictions_{}.jsonl", arm.as_str()));
        verify::write_predictions(&predictions, &preds_path)
            .with_context(|| format!("write predictions for {}", arm.as_str()))?;

        invoke_harness(&swebench, attempt_id, *arm, &attempt)
            .with_context(|| format!("invoke harness for {}", arm.as_str()))?;

        let results_json_path = attempt.join("logs/evaluation").join(attempt_id).join("results.json");
        let results_text = std::fs::read_to_string(&results_json_path)
            .with_context(|| format!("read fresh harness report {}", results_json_path.display()))?;
        let expected = predictions.iter().map(|(id, _)| id.as_str()).collect();
        let resolved = verify::parse_attempt_report(&results_text, &expected)
            .context("validate fresh harness report")?;
        apply_resolved_to_arm(&runs_root, *arm, &resolved)
            .context("apply resolved status to records")?;
        attempts.push(serde_json::json!({
            "arm": arm.as_str(), "attempt_id": attempt_id,
            "predictions_sha256": format!("{:x}", Sha256::digest(std::fs::read(&preds_path)?)),
            "report_sha256": format!("{:x}", Sha256::digest(results_text.as_bytes())),
        }));
    }
    write_verify_summary(&results_root, &arms_to_verify, &attempts)?;

    println!("verify completed for run {}", run_id);
    Ok(())
}

/// Collect all patch.diff files from a specific arm into (instance_id, patch) pairs.
fn collect_predictions(runs_root: &Path, arm: Arm) -> Result<Vec<(String, String)>> {
    let mut predictions = Vec::new();

    for entry in std::fs::read_dir(runs_root).context("read runs directory")? {
        let entry = entry.context("read directory entry")?;
        let instance_dir = entry.path();
        if !instance_dir.is_dir() {
            continue;
        }

        let instance_id = instance_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_owned())
            .context("invalid instance_id")?;

        let arm_dir = instance_dir.join(arm.as_str());
        let patch_path = arm_dir.join("patch.diff");

        if !patch_path.exists() {
            continue;
        }

        let patch = std::fs::read_to_string(&patch_path)
            .with_context(|| format!("read patch for {}", instance_id))?;
        predictions.push((instance_id, patch));
    }

    predictions.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(predictions)
}

/// Resolve the swebench checkout path from env var, CLI arg, or default.
fn resolve_swebench_path(cli_path: Option<&Path>, project_root: &Path) -> Result<PathBuf> {
    if let Some(path) = cli_path {
        if !path.exists() {
            bail!("swebench path does not exist: {}", path.display());
        }
        return Ok(path.to_path_buf());
    }

    if let Ok(env_path) = std::env::var("SWEBENCH_PATH") {
        let path = PathBuf::from(&env_path);
        if !path.exists() {
            bail!("SWEBENCH_PATH does not exist: {}", env_path);
        }
        return Ok(path);
    }

    let default_path = project_root.join(SWEBENCH_DEFAULT_SUBDIR);
    if default_path.exists() {
        return Ok(default_path);
    }

    bail!(
        "swebench checkout not found; provide --swebench-path, set SWEBENCH_PATH env var, or place at {}",
        default_path.display()
    );
}

/// Invoke the pinned SWE-bench harness for a given arm.
fn invoke_harness(
    swebench_path: &Path,
    run_id: &str,
    arm: Arm,
    results_root: &Path,
) -> Result<()> {
    let preds_path = results_root.join(format!("predictions_{}.jsonl", arm.as_str()));
    let venv_python = swebench_path
        .parent()
        .map(|p| p.join(".venv/bin/python"))
        .or_else(|| Some(PathBuf::from("bench/.venv/bin/python")))
        .context("determine venv python path")?;

    if !venv_python.exists() {
        bail!(
            "venv python not found at {}; install dependencies first",
            venv_python.display()
        );
    }

    let status = Command::new(&venv_python)
        .args([
            "-m",
            "swebench.harness.run_evaluation",
            "-d",
            DATASET_ID,
            "-s",
            "test",
            "-p",
            preds_path.to_str().context("predictions path not UTF-8")?,
            "-id",
            run_id,
            "--max_workers",
            "1",
        ])
        .env(
            "PYTHONPATH",
            swebench_path.to_str().context("swebench path not UTF-8")?,
        )
        .current_dir(results_root)
        .status()
        .context("spawn harness process")?;

    if !status.success() {
        bail!("harness exited with code {:?} for arm {}; attempt {}", status.code(), arm.as_str(), results_root.display());
    }

    Ok(())
}

/// Apply resolved status from the harness report to all records for a given arm.
fn apply_resolved_to_arm(
    runs_root: &Path,
    arm: Arm,
    resolved_map: &std::collections::BTreeMap<String, bool>,
) -> Result<()> {
    for entry in std::fs::read_dir(runs_root).context("read runs directory")? {
        let entry = entry.context("read directory entry")?;
        let instance_dir = entry.path();
        if !instance_dir.is_dir() {
            continue;
        }

        let arm_dir = instance_dir.join(arm.as_str());
        let record_path = arm_dir.join("record.json");

        if !record_path.exists() {
            continue;
        }

        let record_text = std::fs::read_to_string(&record_path)
            .with_context(|| format!("read record from {}", record_path.display()))?;
        let mut record: phr_bench::record::RunRecord =
            serde_json::from_str(&record_text).context("parse record JSON")?;

        let instance_id = instance_dir
            .file_name()
            .and_then(|n| n.to_str())
            .context("get instance_id from path")?;

        record.resolved = resolved_map.get(instance_id).copied();

        phr_bench::record::validate(&record)
            .with_context(|| format!("validate record for {}", instance_id))?;

        let updated_text = serde_json::to_string_pretty(&record).context("serialize record")?;
        std::fs::write(&record_path, updated_text)
            .with_context(|| format!("write updated record to {}", record_path.display()))?;
    }

    Ok(())
}

/// Write a summary verify.json file.
fn write_verify_summary(results_root: &Path, arms: &[Arm], attempts: &[serde_json::Value]) -> Result<()> {
    let summary = serde_json::json!({
        "attempts": attempts,
        "verified_arms": arms.iter().map(|a| a.as_str()).collect::<Vec<_>>(),
        "timestamp": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .context("get current timestamp")?
            .as_secs(),
    });

    let summary_path = results_root.join("verify.json");
    let summary_text = serde_json::to_string_pretty(&summary).context("serialize summary")?;
    std::fs::write(&summary_path, summary_text)
        .with_context(|| format!("write verify summary to {}", summary_path.display()))?;

    Ok(())
}

fn run_quality(run_id: &str) -> Result<()> {
    validate_run_id(run_id)?;
    let results_root = Path::new("bench/results").join(run_id);
    let clones_root = results_root.join("clones");
    let runs_root = results_root.join("runs");

    // Iterate over all tasks and both arms, collecting audit summaries
    let mut quality_results = std::collections::BTreeMap::new();

    for entry in std::fs::read_dir(&clones_root)
        .with_context(|| format!("read clones directory {}", clones_root.display()))?
    {
        let entry = entry.context("read clone entry")?;
        let instance_id = entry.file_name();
        let instance_str = instance_id
            .to_str()
            .context("instance_id is not valid UTF-8")?
            .to_owned();

        for arm in [Arm::Control, Arm::Treatment] {
            let clone_dir = entry.path().join(arm.as_str());
            let runs_dir = runs_root.join(&instance_str).join(arm.as_str());
            let patch_path = runs_dir.join("patch.diff");

            // Skip if patch artifact is absent (shouldn't happen if runs succeeded, but be defensive)
            if !patch_path.exists() {
                eprintln!(
                    "warning: patch artifact {} absent for {} [{}], skipping quality audit",
                    patch_path.display(),
                    instance_str,
                    arm.as_str()
                );
                continue;
            }

            // For control clones: read the treatment clone's rules.json (symmetry requirement)
            let rules_json = match arm {
                Arm::Treatment => {
                    // Treatment clones have their own rules from init
                    let rules_path = clone_dir.join(".phronesis/rules.json");
                    std::fs::read_to_string(&rules_path).with_context(|| {
                        format!("read treatment rules from {}", rules_path.display())
                    })?
                }
                Arm::Control => {
                    // Control clones get the paired treatment clone's rules
                    let treatment_rules_path = clones_root
                        .join(&instance_str)
                        .join(Arm::Treatment.as_str())
                        .join(".phronesis/rules.json");
                    std::fs::read_to_string(&treatment_rules_path).with_context(|| {
                        format!(
                            "read paired treatment rules from {} for control arm symmetry",
                            treatment_rules_path.display()
                        )
                    })?
                }
            };

            match quality::audit_clone(&clone_dir, &rules_json, &patch_path) {
                Ok(summary) => {
                    let key = format!("{}/{}", instance_str, arm.as_str());
                    quality_results.insert(key.clone(), summary.clone());
                    println!(
                        "{} [{}] total_violations={} rules={}",
                        instance_str,
                        arm.as_str(),
                        summary.total_violations,
                        summary.per_rule.len()
                    );
                }
                Err(err) => {
                    eprintln!(
                        "quality audit failed for {} [{}]: {err:#}",
                        instance_str,
                        arm.as_str()
                    );
                }
            }
        }
    }

    // Write results to quality.json
    let quality_json = results_root.join("quality.json");
    let encoded =
        serde_json::to_vec_pretty(&quality_results).context("serialize quality results")?;
    std::fs::write(&quality_json, encoded)
        .with_context(|| format!("write quality results to {}", quality_json.display()))?;
    println!(
        "wrote quality audit results for {} instance(s) to {}",
        quality_results.len() / 2,
        quality_json.display()
    );
    Ok(())
}

/// Aggregate the run's records and render the deterministic HTML report.
///
/// Every input is optional except the records themselves: quality.json fills
/// missing audit summaries, verify.json contributes the verified arms, and
/// each treatment transcript's final assistant message becomes the discordant
/// pair note. The report itself is loud — missing governance telemetry, e.g.
/// a not-wired tombstone, aborts rendering with a named error.
fn run_report(run_id: &str, out: Option<&Path>) -> Result<()> {
    validate_run_id(run_id)?;
    let root = project_root()?;
    let results_root = root.join("bench/results").join(run_id);
    let runs_root = results_root.join("runs");
    if !runs_root.exists() {
        bail!(
            "runs directory {} does not exist; run the run subcommand first",
            runs_root.display()
        );
    }

    let mut records = phr_bench::report::load_records(&runs_root).context("load run records")?;
    if records.is_empty() {
        bail!("no record.json files found under {}", runs_root.display());
    }

    let quality_path = results_root.join("quality.json");
    if quality_path.exists() {
        let quality: BTreeMap<String, AuditSummary> = serde_json::from_slice(
            &std::fs::read(&quality_path)
                .with_context(|| format!("read {}", quality_path.display()))?,
        )
        .with_context(|| format!("parse {}", quality_path.display()))?;
        phr_bench::report::merge_quality(&mut records, &quality);
    }

    let mut extras = ReportExtras {
        run_id: run_id.to_owned(),
        ..ReportExtras::default()
    };
    let verify_path = results_root.join("verify.json");
    if verify_path.exists() {
        let text = String::from_utf8(
            std::fs::read(&verify_path)
                .with_context(|| format!("read {}", verify_path.display()))?,
        )
        .with_context(|| format!("{} is not UTF-8", verify_path.display()))?;
        extras.verified_arms = phr_bench::report::verified_arms(&text)?;
    }
    extras.notes = collect_notes(&runs_root);

    let agg = phr_bench::aggregate::aggregate(&records).context("aggregate run records")?;
    let html =
        phr_bench::report::render_with_extras(&agg, &records, &extras).context("render report")?;

    let out_path = out
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.join("bench/report/index.html"));
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create report directory {}", parent.display()))?;
        }
    }
    std::fs::write(&out_path, html)
        .with_context(|| format!("write report to {}", out_path.display()))?;

    let data_dir = out_path.parent().unwrap_or(Path::new(".")).join("data");
    std::fs::create_dir_all(&data_dir)
        .with_context(|| format!("create report data directory {}", data_dir.display()))?;
    let aggregate_path = data_dir.join("aggregate.json");
    std::fs::write(
        &aggregate_path,
        serde_json::to_vec_pretty(&agg).context("serialize aggregate")?,
    )
    .with_context(|| format!("write {}", aggregate_path.display()))?;
    let records_path = data_dir.join("records.json");
    std::fs::write(
        &records_path,
        serde_json::to_vec_pretty(&records).context("serialize records")?,
    )
    .with_context(|| format!("write {}", records_path.display()))?;

    println!(
        "wrote report for {} task(s) to {} (data in {})",
        agg.headline.n,
        out_path.display(),
        data_dir.display()
    );
    Ok(())
}

/// Final assistant message of each treatment transcript, keyed by instance;
/// these become the discordant pair notes. A missing or prose-free transcript
/// simply yields no note.
fn collect_notes(runs_root: &Path) -> BTreeMap<String, String> {
    let mut notes = BTreeMap::new();
    let instances: BTreeMap<String, PathBuf> = match std::fs::read_dir(runs_root) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                Some((name, entry.path()))
            })
            .collect(),
        Err(_) => BTreeMap::new(),
    };
    for (instance, dir) in instances {
        let transcript = dir.join("treatment").join("transcript.jsonl");
        if let Ok(jsonl) = std::fs::read_to_string(&transcript) {
            if let Some(note) = phr_bench::report::extract_note(&jsonl) {
                notes.insert(instance, note);
            }
        }
    }
    notes
}
