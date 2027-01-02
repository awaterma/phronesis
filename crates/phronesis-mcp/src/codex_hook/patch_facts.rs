//! Facts derived from the files an `apply_patch` changes.
//!
//! Counterpart of `assert_pre_content_facts` and `assert_post_content_facts`
//! in `hook/`. A fact those assert and this module does not is a rule that is
//! installed and silent in Codex; `tests/codex_patch_facts.rs` compares the
//! two hosts pack by pack.

use std::path::Path;

use phr::{Consequence, Provenance, ReteNetwork, Rule};

use super::codex_patch::{self, Change};
use super::{LoadedRules, PatchFile, ToolCall, Verdict};
use crate::hook::{DiskImage, HookError, read_disk_image};
use crate::hook_facts::{self, EditedImage};

/// Syntax, diff, test-presence, coverage and property facts for one file of a
/// patch that has not been applied yet.
///
/// A patch carries loose lines, so the facts come from the whole file before
/// and after it. When the patch does not map onto the file, the added lines
/// are judged on their own.
pub(super) async fn assert_pre(
    network: &ReteNetwork,
    rules: &[Rule],
    root: &Path,
    file: &PatchFile,
    image: &EditedImage,
) -> Result<(), HookError> {
    crate::hook::assert_cargo_workspace_facts(network, &file.added).await;
    // The source of a move: its content is judged where it lands.
    if file.change == Change::Remove && !file.deleted {
        return Ok(());
    }
    let prior = codex_patch::prior(file, |path| read_disk_image(path, root));
    let (old, new) = if image.unmapped.is_some() {
        (None, file.added.as_str())
    } else {
        (prior.as_deref(), image.new.as_str())
    };
    hook_facts::assert_diff_facts(network, &file.path, old, new).await?;
    hook_facts::assert_introduced_values_facts(network, &file.path, old, new).await?;
    let added = crate::diff_extract::extract(&file.path, old, new).functions_added;
    hook_facts::assert_test_facts(network, root, &file.path, &added).await?;
    if file.deleted {
        return Ok(());
    }
    assert_evidence(network, rules, root, std::slice::from_ref(image)).await
}

/// Coverage and property evidence; no work unless a rule asks for it.
pub(super) async fn assert_evidence(
    network: &ReteNetwork,
    rules: &[Rule],
    root: &Path,
    edited: &[EditedImage],
) -> Result<(), HookError> {
    let predicates = hook_facts::collect_rule_predicates(rules);
    hook_facts::assert_coverage_facts(network, root, &predicates, edited).await?;
    hook_facts::assert_properties_facts(network, root, &predicates, edited).await
}

/// Judge each patched file as it now is on disk, and add the results to
/// `call_verdict`, the verdict on the call as a whole.
pub(super) async fn evaluate_post(
    call: &ToolCall<'_>,
    loaded: &LoadedRules,
    root: &Path,
    mut call_verdict: Verdict,
) -> Result<Verdict, String> {
    let registry = crate::language_packs::load(root)
        .map_err(|error| format!("language-pack load failed: {error}"))?;
    let mut file_verdicts = Vec::new();
    for file in super::recorded_patch(&super::extract_bash_command(call.payload), root) {
        let edited = match read_disk_image(&file.path, root) {
            _ if file.change == Change::Remove => continue,
            DiskImage::Missing => continue,
            DiskImage::Text(new) => EditedImage {
                path: file.path.clone(),
                old: codex_patch::reverse(&file, &new),
                new,
                unmapped: None,
            },
            DiskImage::Unmappable(reason) => EditedImage {
                path: file.path.clone(),
                old: None,
                new: String::new(),
                unmapped: Some(reason),
            },
        };
        let network = super::build_post_network(
            &loaded.rules,
            &loaded.override_facts,
            (call.tool_name, &file.path),
            root,
        )
        .await?;
        assert_post(&network, &loaded.rules, root, &registry, edited)
            .await
            .map_err(|error| format!("patch fact assertion failed: {error}"))?;
        let mut verdict = super::fire_verdict(&network, root).await?;
        verdict.drop_repeats_of(&call_verdict);
        file_verdicts.push(verdict);
    }
    for verdict in file_verdicts {
        call_verdict.extend(verdict);
    }
    Ok(call_verdict)
}

async fn assert_post(
    network: &ReteNetwork,
    rules: &[Rule],
    root: &Path,
    registry: &crate::language_packs::PackRegistry,
    edited: EditedImage,
) -> Result<(), HookError> {
    if edited.unmapped.is_none() {
        let input = crate::hook::PostContentInput {
            file_path: &edited.path,
            content: &edited.new,
            content_patterns: &hook_facts::collect_content_patterns(rules),
            missing_patterns: &hook_facts::collect_missing_patterns(rules),
            rule_predicates: &hook_facts::collect_rule_predicates(rules),
            registry,
        };
        crate::hook::assert_post_content_facts(network, input).await?;
    }
    assert_evidence(network, rules, root, &[edited]).await
}

impl Verdict {
    /// Forget what `earlier` already says. A rule about the call rather than
    /// a file (the time of day, the session's history) fires once per
    /// network, and the call has one network per file.
    fn drop_repeats_of(&mut self, earlier: &Verdict) {
        self.consequences
            .retain(|c| !earlier.consequences.iter().any(|e| same_firing(e, c)));
        let (logged, block_msgs, warn_msgs) =
            crate::hook_logged::classify_logged(&self.consequences, &Default::default());
        self.logged = logged;
        self.block_msgs = block_msgs;
        self.warn_msgs = warn_msgs;
    }
}

fn same_firing(a: &Consequence, b: &Consequence) -> bool {
    matches!(
        (&a.provenance, &b.provenance),
        (
            Provenance::RuleFiring { rule_id: a, .. },
            Provenance::RuleFiring { rule_id: b, .. },
        ) if a == b
    ) && a.payload == b.payload
}
