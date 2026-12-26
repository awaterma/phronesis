//! Cross-check a local snapshot through the public embedded API without MCP.
use phronesis::Fact;
use phronesis_governance::evaluation::{FactSnapshot, evaluate};
use phronesis_governance::{CompiledPolicy, Phase, Selection, parse_source};
use phronesis_rhai::RhaiScriptEvaluator;
use std::io::{self, Read};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    rules: String,
    facts: Vec<Fact>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input: Snapshot = serde_json::from_reader(io::stdin().lock().take(4 * 1024 * 1024))?;
    let source = parse_source(&input.rules, "local-profile")?;
    let policy = CompiledPolicy::compile_source(&source.rules)?;
    let selection = Selection::Hook(Phase::Pre);
    if policy.select(selection).is_empty() || !source.diagnostics.is_empty() {
        return Err("empty or ambiguous policy".into());
    }
    if input.facts.iter().any(|f| !f.predicate.starts_with("dp_")) {
        return Err("unexpected fact namespace".into());
    }
    let snapshot = FactSnapshot {
        host: Vec::new(),
        extensions: input.facts,
    };
    let result = evaluate(
        &policy,
        selection,
        &snapshot,
        &Default::default(),
        &Default::default(),
        Box::new(RhaiScriptEvaluator::new()),
    )
    .await?;
    serde_json::to_writer(io::stdout().lock(), &result)?;
    Ok(())
}
