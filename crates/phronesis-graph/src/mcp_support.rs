//! Helpers the `phronesis-mcp` host and `phronesis-coverage` share with the
//! graph. Hidden from user-facing rustdoc (`#[doc(hidden)]`), but signatures
//! here are patch-stable (additive-only within a minor series) so caret
//! dependencies from sibling workspace crates never break unlocked installs.

use std::path::Path;

/// Index-key prefix of embedded-pack freshness inputs.
pub const BUILTIN_PACK_KEY_PREFIX: &str = crate::sync::BUILTIN_PACK_KEY_PREFIX;

/// Virtual index key for Rust inclusion-context freshness metadata.
pub const RUST_MODULE_CONTEXT_INDEX_KEY: &str = crate::sync::RUST_MODULE_CONTEXT_INDEX_KEY;

/// `path` relative to `root`, or `None` when it is outside the project.
pub fn repo_relative(root: &Path, path: &str) -> Option<String> {
    crate::hydrate::repo_relative(root, path)
}

/// `test` or `production` classification of a Python file.
pub fn classify_python_file(file_path: &str) -> &'static str {
    crate::python::classify_python_file(file_path)
}

/// File-type classification of a Lua file.
pub fn lua_file_type(file_path: &str) -> &'static str {
    crate::lua::file_type(file_path)
}

/// File-type classification of a TypeScript or JavaScript file.
pub fn typescript_file_type(file_path: &str) -> &'static str {
    crate::typescript::file_type(file_path)
}

/// Hex SHA-256 of `bytes`.
/// True for a Rust attribute that marks a test (`#[test]`, `#[tokio::test]`)
/// or gates code on the `test` cfg, outer or inner.
pub fn is_rust_test_attribute(text: &str) -> bool {
    crate::extract::is_test_runner_attribute(text) || crate::extract::is_test_cfg_attribute(text)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    crate::ownership::extract::hex(&crate::ownership::extract::sha256(bytes))
}

/// Stable test identity of a pytest function, as the graph names it.
pub fn qualified_test_id(namespace: &str, file_path: &str, name_segments: &[&str]) -> String {
    crate::python::qualified_test_id(namespace, file_path, name_segments)
}
