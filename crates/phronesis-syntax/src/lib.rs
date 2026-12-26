//! Syntax-aware fact extraction. Unlike [`diff_extract`] (regex-based, surfaces
//! function names and imports), the per-language modules parse source files with
//! tree-sitter and produce facts about *structural properties* — return
//! types, parameter types, function bodies. The hook asserts these facts so
//! rules can reason about the AST shape, not just text patterns.

pub mod diff_extract;
pub mod fact_id;
pub mod facts;
pub mod java_grammar;
pub mod parsed;
pub mod python;
pub mod python_imports;
pub mod rust;
pub mod swift;
pub mod typescript;

pub use facts::SyntaxFacts;

/// Dispatch by file extension; returns `SyntaxFacts::default()` for unsupported
/// languages or when parsing fails.
pub fn extract(file_path: &str, content: &str) -> SyntaxFacts {
    let ext = std::path::Path::new(file_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    match ext {
        "rs" => rust::extract(content),
        "swift" => swift::extract(content),
        "py" => python::extract(content),
        "ts" => typescript::extract(content, false),
        "tsx" => typescript::extract(content, true),
        _ => SyntaxFacts::default(),
    }
}
