//! Test-first evidence: has a new or changed test been seen to fail before
//! source code changes?
//!
//! A *cycle* starts after the newest commit that changed source code. When a
//! recognized test run fails, [`run_tag`] compares the work tree with that
//! commit and checks that the failure is in a test that is new or different.
//! The answer is a tag on the run's journal record, naming the cycle, so it
//! expires by itself when source code is next committed. At pre-check,
//! [`assert_facts`] turns a missing red into `source_edit_without_red` or
//! `source_commit_without_red`; rules decide what to do about it.
//!
//! What this cannot tell: whether the failing test is about the code being
//! edited, whether its assertion is a good one, and whether an edit made
//! after the red run is the smallest that passes. Output is read as text, so
//! it is evidence of a run, not proof against forgery.

mod shape;

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use phr::{Fact, ReteNetwork};
use regex::Regex;

use crate::change_set::git_output;
use crate::hook_facts::EditedImage;
use crate::journey::journal;
use crate::outcomes::adapter;
use shape::{ChangedTests, Role, Shape, role};

const EDIT: &str = "source_edit_without_red";
const COMMIT: &str = "source_commit_without_red";
/// The host-owned relations this module asserts.
pub const RELATIONS: [&str; 2] = [EDIT, COMMIT];

const RED_TAG: &str = "test_first:red:";
const UNRELATED_TAG: &str = "test_first:unrelated:";
/// Commits searched for the last one that changed source code.
const MAX_COMMITS: &str = "200";

const NO_RUN: &str = "No failing test run has been seen since the last commit that changed source. If your new test did fail, or did not compile because the code it needs is missing, run it again with nothing filtering its output (no pipe to tail or grep): the failure has to be visible to count.";
const UNRELATED: &str = "The last failing run did not show a failure in a test that is new or changed since the last commit that changed source. If your test did fail, or did not compile because the code it needs is missing, rerun it with its output unfiltered.";
const NO_GIT: &str = "This project is not in a git repository, so new tests cannot be told from old ones; run `git init`.";

/// The commit a cycle is measured from.
enum Cycle {
    NoGit,
    /// `None`: no commit has changed source code yet.
    Since(Option<String>),
}

fn git_text(root: &Path, args: &[&str]) -> Option<String> {
    git_output(root, args).map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `path` at `revision`, or nothing when it did not exist there.
fn at_revision(root: &Path, revision: &str, path: &str) -> String {
    git_text(root, &["show", &format!("{revision}:./{path}")]).unwrap_or_default()
}

fn on_disk(root: &Path, rel: &str) -> String {
    crate::security::read_file_capped(&root.join(rel)).unwrap_or_default()
}

fn source_differs(rel: &str, old: &str, new: &str) -> bool {
    role(rel) == Role::Source && Shape::of(rel, old).source != Shape::of(rel, new).source
}

fn current_cycle(root: &Path) -> Cycle {
    if git_output(root, &["rev-parse", "--is-inside-work-tree"]).is_none() {
        return Cycle::NoGit;
    }
    // Fails when there is no commit yet.
    let log = git_text(
        root,
        &[
            "-c",
            "core.quotePath=false",
            "log",
            "--first-parent",
            "-m",
            "--no-renames",
            "--relative",
            "--name-only",
            "--format=%x01%H",
            "-n",
            MAX_COMMITS,
            "HEAD",
        ],
    )
    .unwrap_or_default();
    let mut commit = None;
    let mut seen = 0;
    for line in log.lines().filter(|line| !line.is_empty()) {
        if let Some(sha) = line.strip_prefix('\u{1}') {
            commit = Some(sha.to_string());
            seen += 1;
        } else if let Some(sha) = &commit
            && role(line) == Role::Source
            && source_differs(
                line,
                &at_revision(root, &format!("{sha}^"), line),
                &at_revision(root, sha, line),
            )
        {
            return Cycle::Since(commit);
        }
    }
    // The search was cut short, so measure from where it stopped.
    Cycle::Since(commit.filter(|_| seen.to_string() == MAX_COMMITS))
}

fn cycle_id(base: &Option<String>) -> &str {
    base.as_deref().unwrap_or("start")
}

/// Project-relative paths that differ from `base`, untracked files included.
fn changed_paths(root: &Path, base: &Option<String>) -> Vec<String> {
    let list = |args: &[&str]| {
        git_text(root, args)
            .unwrap_or_default()
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let mut paths = match base {
        Some(base) => {
            let mut paths = list(&[
                "diff",
                "--name-only",
                "--no-renames",
                "--relative",
                "-z",
                base,
                "--",
            ]);
            paths.extend(list(&["ls-files", "-o", "--exclude-standard", "-z"]));
            paths
        }
        None => list(&["ls-files", "-co", "--exclude-standard", "-z"]),
    };
    paths.sort();
    paths.dedup();
    paths
}

/// Both sides of every path in `role`s that changed since `base`.
fn changed_files(root: &Path, base: &Option<String>) -> Vec<(String, String, String)> {
    changed_paths(root, base)
        .into_iter()
        .filter(|rel| role(rel) != Role::Other)
        .map(|rel| {
            let old = base
                .as_deref()
                .map(|base| at_revision(root, base, &rel))
                .unwrap_or_default();
            let new = on_disk(root, &rel);
            (rel, old, new)
        })
        .collect()
}

/// Why source code may not change yet, or `None` when a red run is on record.
fn missing_red(root: &Path) -> Option<&'static str> {
    let Cycle::Since(base) = current_cycle(root) else {
        return Some(NO_GIT);
    };
    let records = journal::read_recent(root, journal::SUFFIX_HARD_CAP).unwrap_or_default();
    let recorded = |prefix: &str| {
        let tag = format!("{prefix}{}", cycle_id(&base));
        records.iter().any(|record| record.tags.contains(&tag))
    };
    if recorded(RED_TAG) {
        None
    } else if recorded(UNRELATED_TAG) {
        Some(UNRELATED)
    } else {
        Some(NO_RUN)
    }
}

/// What the pre-check phase knows about the call.
pub(crate) struct Call<'a> {
    pub root: &'a Path,
    pub edited: &'a [EditedImage],
    /// The shell command, for a shell call.
    pub command: Option<&'a str>,
}

/// Assert the facts the loaded rules ask for. Costs nothing when no rule
/// names one of [`RELATIONS`].
pub(crate) async fn assert_facts(
    network: &ReteNetwork,
    rule_predicates: &HashSet<String>,
    call: &Call<'_>,
) -> Result<(), phr::ReteError> {
    // With the journal off no run can be recorded, as for `journey_*` facts.
    if std::env::var_os("PHRONESIS_NO_JOURNEY").is_some() {
        return Ok(());
    }
    if rule_predicates.contains(EDIT) {
        for image in call.edited {
            let rel = phronesis_graph::mcp_support::repo_relative(call.root, &image.path)
                .unwrap_or_else(|| image.path.clone());
            let changes = role(&rel) == Role::Source
                && (image.unmapped.is_some()
                    || source_differs(&rel, image.old.as_deref().unwrap_or(""), &image.new));
            if changes && let Some(why) = missing_red(call.root) {
                assert_one(network, EDIT, rel, why).await?;
            }
        }
    }
    if rule_predicates.contains(COMMIT)
        && call
            .command
            .is_some_and(|c| c.contains("git") && c.contains("commit"))
        // A merge commit carries work whose cycles closed elsewhere.
        && git_output(call.root, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_none()
        && let Cycle::Since(base) = current_cycle(call.root)
    {
        let mut changed = changed_files(call.root, &base)
            .into_iter()
            .filter(|(rel, old, new)| source_differs(rel, old, new))
            .map(|(rel, _, _)| rel);
        if let Some(first) = changed.next()
            && let Some(why) = missing_red(call.root)
        {
            let files = match changed.count() {
                0 => first,
                more => format!("{first} and {more} more"),
            };
            assert_one(network, COMMIT, files, why).await?;
        }
    }
    Ok(())
}

async fn assert_one(
    network: &ReteNetwork,
    predicate: &str,
    file: String,
    why: &str,
) -> Result<(), phr::ReteError> {
    network
        .assert_fact(Fact {
            id: crate::fact_id::fact_id(predicate, &[&file]),
            predicate: predicate.to_string(),
            args: vec![file, why.to_string()],
            timestamp: 0,
            source: Some("hook".to_string()),
        })
        .await
        .map(|_| ())
}

/// Does any loaded rule ask for this evidence? A rule set that does not load
/// counts as asking: losing a red run would hold the source for no reason.
fn demanded(root: &Path) -> bool {
    crate::rule_layers::resolve(root).map_or(true, |resolved| {
        let rules: Vec<phr::Rule> = resolved
            .rules
            .iter()
            .map(|rule| crate::rules_file::rule_from_disk(rule).0)
            .collect();
        let predicates = crate::hook_facts::collect_rule_predicates(&rules);
        RELATIONS.iter().any(|name| predicates.contains(*name))
    })
}

/// A finished shell command.
pub(crate) struct Run<'a> {
    pub root: &'a Path,
    pub command: &'a str,
    pub output: &'a str,
    pub exit: Option<i32>,
    /// Unix seconds the command started, when its pre-check was seen.
    pub started: Option<u64>,
}

/// The journal tag for a failed test run: whether a new or changed test is
/// among the failures. `None` for a passing run or any other command.
pub(crate) fn run_tag(run: &Run<'_>) -> Option<String> {
    let def = adapter::matching_def(run.root, run.command).filter(|def| !def.is_proof)?;
    let (output, _) = adapter::captured_text(run.root, run.command, run.output, run.started);
    let outcomes = adapter::outcome_tags(&def.parse("", run.command, &output, run.exit));
    if !outcomes
        .iter()
        .any(|tag| tag == "outcome:test_fail" || tag == "outcome:compile_error")
        || !demanded(run.root)
    {
        return None;
    }
    let Cycle::Since(base) = current_cycle(run.root) else {
        return None;
    };
    let output = crate::outcomes::toolchain::normalized_output(&output);
    let did_not_build = def.compile_fail_hit(&output);
    let red = changed_files(run.root, &base)
        .iter()
        .filter_map(|(rel, old, new)| ChangedTests::between(rel, old, new))
        .any(|tests| {
            (!did_not_build && fails_by_name(&output, &tests)) || fails_to_build(&output, &tests)
        });
    let prefix = if red { RED_TAG } else { UNRELATED_TAG };
    Some(format!("{prefix}{}", cycle_id(&base)))
}

/// A line that names a test without saying that it failed.
fn is_not_a_failure(line: &str) -> bool {
    let line = line.trim();
    line.ends_with(" ok")
        || line.ends_with(" ignored")
        || line.starts_with("warning")
        || line.starts_with("=== ")
        || [
            "PASS", "SKIP", " passed", " skipped", " started", "✓", "✔", "√", "○",
        ]
        .iter()
        .any(|marker| line.contains(marker))
}

fn names(line: &str, name: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    line.match_indices(name).any(|(at, _)| {
        !word(line[..at].chars().next_back()) && !word(line[at + name.len()..].chars().next())
    })
}

/// Did the run report one of `tests` as failed?
fn fails_by_name(output: &str, tests: &ChangedTests) -> bool {
    output
        .lines()
        .filter(|line| !is_not_a_failure(line))
        .any(|line| tests.names.iter().any(|name| names(line, name)))
        // A framework whose tests have no names we can read (a macro, say):
        // accept a failure located in the file.
        || (tests.names.is_empty() && locations(output).any(|(path, _)| tests.is_file(path)))
}

static LOCATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([\w./\\@+-]+\.\w+):(\d+)").expect("static location pattern"));

fn locations(text: &str) -> impl Iterator<Item = (&str, usize)> {
    LOCATION.captures_iter(text).filter_map(|caps| {
        let line = caps.get(2)?.as_str().parse().ok()?;
        Some((caps.get(1)?.as_str(), line))
    })
}

/// Did the build stop on an error inside one of `tests`, such as a call to a
/// function that does not exist yet? A syntax error is a typo, not a red test.
fn fails_to_build(output: &str, tests: &ChangedTests) -> bool {
    if output.contains("SyntaxError") {
        return false;
    }
    // rustc: a header line, then the first `-->` is where the error is.
    // Parse errors have no `E` code.
    let mut rust_error = false;
    output.lines().any(|line| {
        if line.starts_with("error") || line.starts_with("warning") {
            rust_error = line.starts_with("error[E");
        }
        let arrow = line.trim_start().starts_with("--> ");
        let here = locations(line).any(|(path, number)| {
            let counts = if path.ends_with(".rs") {
                arrow && rust_error
            } else {
                !line.contains("warning")
            };
            counts && tests.is_file(path) && tests.covers(number)
        });
        if arrow {
            rust_error = false;
        }
        here
    })
}

#[cfg(test)]
mod tests;
