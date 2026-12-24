//! Read-only view of `.phronesis/rules.json` for the drift detectors.
//!
//! Parsing is `phronesis_governance::policy`; this module adds only the file
//! read, with the same error wording and warnings as the `phr-mcp` loader.

use std::path::{Path, PathBuf};

use phronesis_governance::policy::{self, PolicyDiagnostic, PolicyError};
pub(crate) use phronesis_governance::policy::{DiskRule, RulesFile, base_rule_id};

#[derive(Debug, thiserror::Error)]
pub(crate) enum RulesError {
    #[error("io error on {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("rules file at {path} is malformed: {message}")]
    Malformed { path: String, message: String },
    #[error("rules file at {path} is invalid: {message}")]
    Invalid { path: String, message: String },
    #[error("rules file at {path} could not be expanded: {message}")]
    Unfold { path: String, message: String },
}

pub(crate) fn default_path(project_root: &Path) -> PathBuf {
    project_root.join(".phronesis").join("rules.json")
}

/// A missing file means no rules are configured.
pub(crate) fn read(path: &Path) -> Result<RulesFile, RulesError> {
    if !path.exists() {
        return Ok(RulesFile { rules: Vec::new() });
    }
    let shown = path.display().to_string();
    let content = std::fs::read_to_string(path).map_err(|source| RulesError::Io {
        path: shown.clone(),
        source,
    })?;
    let parsed = policy::parse(&content, &shown).map_err(|error| {
        let path = shown.clone();
        match error {
            PolicyError::Malformed { message, .. } => RulesError::Malformed { path, message },
            PolicyError::Invalid { message, .. } => RulesError::Invalid { path, message },
            PolicyError::Unfold { message, .. } => RulesError::Unfold { path, message },
        }
    })?;
    for diagnostic in &parsed.diagnostics {
        match diagnostic {
            PolicyDiagnostic::DuplicateIdenticalRule { .. } => {
                eprintln!("phronesis: warning: {shown} {}", diagnostic.message());
            }
            PolicyDiagnostic::LargeOrExpansion { .. } => {
                eprintln!("phronesis: {}", diagnostic.message());
            }
        }
    }
    Ok(parsed.file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_content(content: &str) -> (std::path::PathBuf, Result<RulesFile, RulesError>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rules.json");
        std::fs::write(&path, content).expect("write");
        let result = read(&path);
        (path, result)
    }

    #[test]
    fn default_path_is_under_the_project_phronesis_dir() {
        assert_eq!(
            default_path(Path::new("/p")),
            Path::new("/p/.phronesis/rules.json")
        );
    }

    #[test]
    fn a_missing_file_has_no_rules() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = read(&dir.path().join("absent.json")).expect("read");
        assert!(file.rules.is_empty());
    }

    #[test]
    fn or_clauses_are_unfolded() {
        let (_, result) = read_content(
            r#"{"rules":[{"id":"r","when":[{"or":[{"a":"1"},{"b":"2"}]}],"then":{"log":"m"}}]}"#,
        );
        let ids: Vec<String> = result
            .expect("read")
            .rules
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, ["r#or0", "r#or1"]);
    }

    #[test]
    fn malformed_json_keeps_the_loader_wording() {
        let (path, result) = read_content("{");
        let serde_error = serde_json::from_str::<serde_json::Value>("{").expect_err("bad");
        assert_eq!(
            result.expect_err("reject").to_string(),
            format!(
                "rules file at {} is malformed: {serde_error}",
                path.display()
            )
        );
    }

    #[test]
    fn differing_duplicate_ids_keep_the_loader_wording() {
        let (path, result) = read_content(
            r#"{"rules":[{"id":"r","when":[{"a":"1"}],"then":{"log":"m"}},{"id":"r","when":[{"a":"2"}],"then":{"log":"m"}}]}"#,
        );
        let message = result.expect_err("reject").to_string();
        assert!(
            message.starts_with(&format!(
                "rules file at {} is invalid: duplicate rule id `r`",
                path.display()
            )),
            "{message}"
        );
    }

    #[test]
    fn an_unreadable_file_keeps_the_loader_wording() {
        let dir = tempfile::tempdir().expect("tempdir");
        let message = read(dir.path()).expect_err("directory").to_string();
        assert!(
            message.starts_with(&format!("io error on {}: ", dir.path().display())),
            "{message}"
        );
    }
}
