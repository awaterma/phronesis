//! Reads and writes `.phronesis/rules.json` for the graph's own needs:
//! rule-provenance edges, binding reconciliation and vocabulary migration.
//! Parsing and validation are delegated to `phronesis_governance::policy`;
//! error text and missing-file behaviour match the host's rules loader.

use std::path::{Path, PathBuf};

use phronesis_governance::policy::{
    PolicyDiagnostic, PolicyError, parse_source, unfold_or_with_diagnostics,
};
pub(crate) use phronesis_governance::policy::{RulesFile, SourceRule, WhenClause, base_rule_id};

#[derive(Debug, thiserror::Error)]
pub(crate) enum RulesError {
    #[error("io error on {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("rules file at {path} is malformed: {source}")]
    Malformed {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("serialization error: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("rules file at {path} is invalid: {message}")]
    Invalid { path: String, message: String },
    #[error("rules file at {path} could not be expanded: {message}")]
    Unfold { path: String, message: String },
}

pub(crate) fn default_path(project_root: &Path) -> PathBuf {
    project_root.join(".phronesis").join("rules.json")
}

fn render_warnings(diagnostics: &[PolicyDiagnostic], path: &Path) {
    for diagnostic in diagnostics {
        match diagnostic {
            PolicyDiagnostic::DuplicateIdenticalRule { .. } => eprintln!(
                "phronesis: warning: {} {}",
                path.display(),
                diagnostic.message()
            ),
            PolicyDiagnostic::LargeOrExpansion { .. } => {
                eprintln!("phronesis: {}", diagnostic.message());
            }
        }
    }
}

/// The OR-bearing rules in `path`; a missing file is no rules.
pub(crate) fn read_source(path: &Path) -> Result<Vec<SourceRule>, RulesError> {
    if !path.exists() {
        return Ok(vec![]);
    }
    let shown = || path.display().to_string();
    let content = std::fs::read_to_string(path).map_err(|source| RulesError::Io {
        path: shown(),
        source,
    })?;
    #[derive(serde::Deserialize)]
    struct Wrapper {
        rules: Vec<SourceRule>,
    }
    let parsed = parse_source(&content, &shown()).map_err(|error| match error {
        PolicyError::Malformed { message, .. } => match serde_json::from_str::<Wrapper>(&content) {
            Err(source) => RulesError::Malformed {
                path: shown(),
                source,
            },
            Ok(wrapper) => {
                drop(wrapper.rules);
                RulesError::Invalid {
                    path: shown(),
                    message,
                }
            }
        },
        PolicyError::Invalid { message, .. } | PolicyError::Unfold { message, .. } => {
            RulesError::Invalid {
                path: shown(),
                message,
            }
        }
    })?;
    render_warnings(&parsed.diagnostics, path);
    Ok(parsed.rules)
}

/// The rules in `path` with every OR expanded.
pub(crate) fn read(path: &Path) -> Result<RulesFile, RulesError> {
    let mut flat = Vec::new();
    for source in &read_source(path)? {
        let (expanded, diagnostics) =
            unfold_or_with_diagnostics(source).map_err(|error| RulesError::Unfold {
                path: path.display().to_string(),
                message: match &error {
                    PolicyError::Unfold { message, .. } => message.clone(),
                    other => other.to_string(),
                },
            })?;
        render_warnings(&diagnostics, path);
        flat.extend(expanded);
    }
    Ok(RulesFile { rules: flat })
}

/// Back up and atomically replace the project's rules file, then reconcile
/// bindings against the graph already on disk.
pub(crate) fn write_source(root: &Path, sources: &[SourceRule]) -> Result<(), RulesError> {
    let path = default_path(root);
    let io = |path: &Path| {
        let shown = path.display().to_string();
        move |source| RulesError::Io {
            path: shown,
            source,
        }
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io(parent))?;
    }
    if path.exists() {
        let bak = path.with_extension("json.bak");
        std::fs::copy(&path, &bak).map_err(io(&bak))?;
    }
    #[derive(serde::Serialize)]
    struct Wrapper<'a> {
        rules: &'a [SourceRule],
    }
    let json = serde_json::to_string_pretty(&Wrapper { rules: sources })?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(io(&tmp))?;
    std::fs::rename(&tmp, &path).map_err(io(&path))?;
    if let Err(error) = crate::sync::reconcile_rules(root) {
        tracing::debug!("rule write could not reconcile code bindings: {error}");
    }
    Ok(())
}
