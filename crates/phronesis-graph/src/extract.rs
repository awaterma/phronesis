//! The sensor: derives structural edges from one Rust source file.
//!
//! The Rust extractor, via tree-sitter; `super::python` is its counterpart.
//! Regex extraction is deliberately
//! rejected — it cannot tell a call inside a string literal, a comment, or a
//! `cfg`-disabled block from a real one, and each of those is a false-block
//! generator in an enforcement layer (spec §4.1).
//!
//! This tier parses the edited file *only*. Whole-graph facts (`untested`,
//! `in_cycle`) are computed separately in `super::derive`.

use super::binary_runs::{FunctionRuns, binary_run_edges, cargo_bin_exe_names};
use super::model::Edge;
use super::ownership::config::OwnershipConfig;
use super::ownership::extract::FileOwnership;
use super::unit::UnitContext;
use phronesis_syntax::parsed::ParsedFile;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::LazyLock;
use tree_sitter::Node;

/// A call inside a macro token tree, with the receiver syntax in front of
/// the name: 1 = a `.` before the receiver (the receiver is a field, so its
/// type is unknown), 2 = a receiver identifier before `.`, 3 = a `.` after an
/// expression that is not a plain identifier, 4 = a `Path::` prefix, 5 = the
/// called name. Accept simple turbofish arguments, without scanning across
/// arbitrary expressions or nested delimiters.
static MACRO_CALL_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?:(\.\s*)?\b([_A-Za-z]\w*)\s*\.\s*|(\.)\s*|\b((?:[_A-Za-z]\w*\s*::\s*)+))?\b([_A-Za-z][_A-Za-z0-9]*)\s*(?:::\s*<\s*[_A-Za-z]\w*(?:\s*,\s*[_A-Za-z]\w*)*\s*,?\s*>\s*)?\(",
    )
    .expect("static Rust macro call regex")
});

/// Primitive types, whose associated functions are called through a
/// lowercase path (`str::from_utf8`, `u64::from`) like a module's.
const PRIMITIVE_TYPES: &[&str] = &[
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64",
    "i128", "isize", "f32", "f64",
];

/// Default watched-API list. Deliberately small and explicit: `calls_api` is
/// resolved syntactically by method name, so a broad list would over-match
/// user types that happen to share a name (spec §4.3).
pub const DEFAULT_WATCHLIST: &[&str] = &["unwrap", "expect", "panic", "todo", "unimplemented"];

/// Result of extracting one file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Extracted {
    pub edges: Vec<Edge>,
    /// Items skipped because their qualified name could not be determined
    /// (macro-generated items, `#[path]` indirection). Counted, never guessed.
    pub skipped: usize,
    /// The file could not be parsed at all, so this result carries no
    /// evidence about it — as distinct from a file that genuinely defines
    /// nothing.
    ///
    /// The two look identical as an edge set and must not be treated alike.
    /// Compacting an empty extraction erases every function, call and import
    /// the file had, and recording its hash reports the graph fresh — so the
    /// harness keeps enforcing against evidence it just destroyed. The caller
    /// must instead leave both the graph and the index untouched, which makes
    /// freshness report the file as drifted (spec §4.6).
    pub parse_failed: bool,
}

impl Extracted {
    /// Result for a file that could not be parsed: no evidence, and an
    /// explicit signal that the caller must preserve what it already had.
    pub fn unparseable() -> Self {
        Extracted {
            edges: Vec::new(),
            skipped: 1,
            parse_failed: true,
        }
    }
}

/// Classification of a source file, as the `file_type` relation.
fn file_type(file_path: &str) -> &'static str {
    let p = file_path;
    if p == "build.rs" || p.ends_with("/build.rs") {
        "build"
    } else if p.starts_with("tests/") || p.contains("/tests/") || p.ends_with("_test.rs") {
        "test"
    } else if p.starts_with("examples/") || p.contains("/examples/") {
        "example"
    } else if p.starts_with("benches/") || p.contains("/benches/") {
        "build"
    } else {
        "production"
    }
}

/// Module path for a source file, e.g. `src/network.rs` ->
/// `rust:phronesis::network`.
///
/// The unit prefix already names the package and the compilation target, so
/// the module part is anchored at that target's own module root and carries
/// only what the prefix does not already say.
pub fn module_path(file_path: &str, unit: &UnitContext) -> String {
    let rel = module_relative(file_path, unit);
    let trimmed = rel.strip_suffix(".rs").unwrap_or(rel);
    let mut segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    // `lib.rs`, `main.rs` and `mod.rs` name their parent, not themselves.
    if matches!(segments.last(), Some(&"lib" | &"main" | &"mod")) {
        segments.pop();
    }
    std::iter::once(unit.id.as_str())
        .chain(segments)
        .collect::<Vec<_>>()
        .join("::")
}

/// Strip everything the unit prefix already encodes, leaving the part of the
/// path that is genuinely a module path.
///
/// A target's module root is the directory of its crate-root file, and the
/// crate-root file itself is the target root. `module_base` names that root
/// without the `.rs` — so `benches/graph_sync.rs` yields nothing (the target
/// root) and `benches/graph_sync/fixtures.rs` yields `fixtures`. Without
/// this, a non-`src/` target restated its entire repo-relative path inside an
/// identity that already began with `rust:pkg#bench:graph_sync`.
fn module_relative<'a>(file_path: &'a str, unit: &UnitContext) -> &'a str {
    if !unit.module_base.is_empty() {
        if file_path.strip_prefix(unit.module_base.as_str()) == Some(".rs") {
            // The crate-root file itself is the target root, not a module
            // inside it.
            return "";
        }
        // Every other module resolves against the crate-root file's
        // *directory* — `benches/x.rs` declaring `mod helpers;` means
        // `benches/helpers.rs`, not `benches/x/helpers.rs`.
        let dir = unit.module_base.rsplit_once('/').map_or("", |(dir, _)| dir);
        if let Some(rest) = file_path
            .strip_prefix(dir)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            return rest;
        }
    }
    // No manifest claimed this file: fall back to anchoring on the last
    // `src/`, which resolves flat and workspace layouts alike.
    match file_path.rfind("src/") {
        Some(i) => &file_path[i + 4..],
        None => file_path
            .trim_start_matches("tests/")
            .trim_start_matches("examples/")
            .trim_start_matches("benches/"),
    }
}

/// Text of a node, or empty when it is not valid UTF-8.
fn text<'a>(node: Node, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or("")
}

/// The attribute path before its arguments, with outer `#[..]` removed.
fn attribute_inner(attr_text: &str) -> &str {
    let attribute = attr_text.trim();
    let attribute = attribute
        .strip_prefix("#!")
        .or_else(|| attribute.strip_prefix('#'))
        .unwrap_or(attribute);
    attribute
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim()
}

/// True when an attribute is a test runner, such as `#[test]` or
/// `#[tokio::test]`. `#[cfg(test)]` gates code but does not make it a test
/// entry point.
pub(super) fn is_test_runner_attribute(attr_text: &str) -> bool {
    let path = attribute_inner(attr_text)
        .split('(')
        .next()
        .unwrap_or("")
        .trim();
    path == "test" || path.ends_with("::test")
}

/// True when an attribute definitely gates code on Rust's `test` cfg.
pub(super) fn is_test_cfg_attribute(attr_text: &str) -> bool {
    let inner = attribute_inner(attr_text);
    let path = inner.split('(').next().unwrap_or("").trim();
    if path != "cfg" {
        return false;
    }
    let args = inner
        .split_once('(')
        .map(|(_, rest)| rest.strip_suffix(')').unwrap_or(rest))
        .unwrap_or("");
    cfg_asserts_test(args)
}

/// True when a `cfg` predicate list *positively* asserts the bare `test` flag.
///
/// Parsed rather than scanned for a token. A flat scan cannot see the two
/// things that matter: `not(test)` marks production-only code, and
/// `feature = "test-utils"` names a feature whose value merely contains the
/// word. Both were read as test markers, which dropped the function from
/// `defines_fn` and turned every call in its body into a `tested_by` edge —
/// inflating coverage across the whole graph and hiding the untested-risky
/// calls this pack exists to surface.
fn cfg_asserts_test(args: &str) -> bool {
    split_top_level(args)
        .into_iter()
        .any(cfg_predicate_definitely_test)
}

fn cfg_predicate_definitely_test(predicate: &str) -> bool {
    let predicate = predicate.trim();
    if predicate == "test" {
        return true;
    }
    if predicate
        .strip_prefix("not")
        .is_some_and(|rest| rest.trim_start().starts_with('('))
    {
        return false;
    }
    for combinator in ["all", "any"] {
        if let Some(rest) = predicate.strip_prefix(combinator)
            && let Some(rest) = rest.trim_start().strip_prefix('(')
        {
            let children = split_top_level(rest.strip_suffix(')').unwrap_or(rest));
            if children.is_empty() {
                return false;
            }
            return if combinator == "all" {
                children.into_iter().any(cfg_predicate_definitely_test)
            } else {
                children.into_iter().all(cfg_predicate_definitely_test)
            };
        }
    }
    false
}

/// Split a `cfg` predicate list on top-level commas, ignoring commas nested
/// in parentheses or inside string literals.
fn split_top_level(args: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut in_quotes, mut start) = (0i32, false, 0usize);
    for (i, c) in args.char_indices() {
        match c {
            '"' => in_quotes = !in_quotes,
            '(' if !in_quotes => depth += 1,
            ')' if !in_quotes => depth -= 1,
            ',' if !in_quotes && depth == 0 => {
                out.push(&args[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&args[start..]);
    out
}

/// True when `node` is lexically inside a test-gated module.
fn within_test_module(node: Node, source: &[u8]) -> bool {
    let mut current = node.parent();
    while let Some(ancestor) = current {
        if ancestor.kind() == "mod_item"
            && (has_test_cfg_attribute(ancestor, source)
                || has_inner_test_cfg_attribute(ancestor, source))
        {
            return true;
        }
        current = ancestor.parent();
    }
    false
}

/// True when the file or inline module has a definite inner `cfg(test)`.
/// For a `mod_item`, only its body is inspected; at the file root the node
/// itself is the attribute container.
pub(super) fn has_inner_test_cfg_attribute(node: Node, source: &[u8]) -> bool {
    let container = if node.kind() == "mod_item" {
        node.child_by_field_name("body").unwrap_or(node)
    } else {
        node
    };
    let mut cursor = container.walk();
    container.named_children(&mut cursor).any(|child| {
        let text = text(child, source);
        (child.kind() == "inner_attribute_item" || text.trim_start().starts_with("#!"))
            && is_test_cfg_attribute(text)
    })
}

/// True when an item carries a definite `#[cfg(test)]` gate.
fn has_test_cfg_attribute(node: Node, source: &[u8]) -> bool {
    let mut sibling = node.prev_sibling();
    while let Some(current) = sibling {
        match current.kind() {
            "attribute_item" => {
                if is_test_cfg_attribute(text(current, source)) {
                    return true;
                }
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        sibling = current.prev_sibling();
    }
    false
}

/// True when an item carries a real test runner attribute.
fn has_test_runner_attribute(node: Node, source: &[u8]) -> bool {
    let mut sibling = node.prev_sibling();
    while let Some(current) = sibling {
        match current.kind() {
            "attribute_item" => {
                if is_test_runner_attribute(text(current, source)) {
                    return true;
                }
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        sibling = current.prev_sibling();
    }
    false
}

/// Where in the module tree the walk currently is.
#[derive(Clone)]
struct Scope {
    /// Module prefix, already including the file's own module path.
    path: Vec<String>,
    /// Enclosing `impl` type, if any.
    impl_type: Option<String>,
}

impl Scope {
    fn qualify(&self, name: &str) -> String {
        let mut parts = self.path.clone();
        if let Some(t) = &self.impl_type {
            parts.push(t.clone());
        }
        parts.push(name.to_string());
        parts.join("::")
    }
}

/// Collector for one file's extraction.
struct Sensor<'a> {
    file_path: &'a str,
    source: &'a [u8],
    watchlist: &'a [&'a str],
    self_module: String,
    unit: &'a UnitContext,
    test_only_module: bool,
    /// A set, so a function calling `.expect()` twice yields one edge.
    out: BTreeSet<(String, Vec<String>)>,
    /// Present only when the project opted into ownership enrichment for this
    /// file. It rides along inside this walk rather than re-parsing or
    /// re-deriving function ids, per decision D13.
    ownership: Option<FileOwnership<'a>>,
    skipped: usize,
    /// `use` bindings per module scope in this file, so a written path is
    /// resolved from what its first segment is bound to, not by its spelling.
    uses: UseMap,
    /// Per-function evidence of running a Cargo binary, resolved once the
    /// whole file is walked (see `super::binary_runs`).
    binary_runs: Vec<FunctionRuns>,
}

impl Sensor<'_> {
    /// The absolute module paths a written path can name from `module`, or
    /// `None` when it names nothing in the project: its first segment is
    /// bound to `std`/`core`/`alloc` or to a crate that is not a sibling in
    /// this project, or `super` climbs past the crate root.
    ///
    /// This is Rust's own order: `crate`/`self`/`super` anchors; then a
    /// name the module binds with `use` (an explicit binding shadows a glob
    /// and never falls back to a same-named project module); then a sibling
    /// crate; then an item of the module itself or of a module it glob-
    /// imports. Only the last can yield several candidates.
    ///
    /// `at` is the byte offset of the path in this file, so a `use` written
    /// inside a function or block binds only there; `None` reads only the
    /// module's own `use` items (the path is in another module, or is itself
    /// a module-level item).
    fn resolve_path(
        &self,
        segments: &[String],
        module: &[String],
        at: Option<usize>,
        depth: usize,
    ) -> Option<Vec<Vec<String>>> {
        self.resolve_path_in(segments, module, at, depth, true)
    }

    /// [`Self::resolve_path`]; `globs` is false while resolving a glob's
    /// own path, which is never read through the module's other globs
    /// (that would nest `agenda::agenda::…` for `pub use agenda::*;`).
    fn resolve_path_in(
        &self,
        segments: &[String],
        module: &[String],
        at: Option<usize>,
        depth: usize,
        globs: bool,
    ) -> Option<Vec<Vec<String>>> {
        let (first, rest) = segments.split_first()?;
        let under =
            |base: &[String], tail: &[String]| base.iter().chain(tail).cloned().collect::<Vec<_>>();
        match first.as_str() {
            "crate" => return Some(vec![under(std::slice::from_ref(&self.unit.id), rest)]),
            "self" => return Some(vec![under(module, rest)]),
            "super" => {
                let supers = segments.iter().take_while(|s| *s == "super").count();
                // The crate root is `module[0]`; climbing past it names nothing.
                if module.len() <= supers {
                    return None;
                }
                return Some(vec![under(
                    &module[..module.len() - supers],
                    &segments[supers..],
                )]);
            }
            _ => {}
        }
        if depth > MAX_USE_DEPTH {
            return None;
        }
        let uses = self.uses.get(&module.join("::"));
        // A binding whose path starts with the name it binds (`use foo;`,
        // `pub use rebuild::{rebuild};`) leaves that name's module reading
        // in place: a path prefix is a module, and the imported item lives
        // in another namespace. Following it would also loop.
        if let Some(bound) = uses.and_then(|uses| uses.binding(first, at)) {
            if bound.conflicted {
                return None;
            }
            // Each link in a chain of aliases resolves where the corresponding
            // `use` was declared, even if an inner scope rebinds its prefix.
            if bound.path.first() != Some(first) {
                return self
                    .resolve_path(bound.path, module, Some(bound.scope_start), depth + 1)
                    .map(|found| found.into_iter().map(|base| under(&base, rest)).collect());
            }
        }
        // Cargo names a dependency `phronesis-metrics`; source writes
        // `phronesis_metrics`.
        if let Some(unit) = self.unit.siblings.get(first).or_else(|| {
            self.unit
                .siblings
                .iter()
                .find(|(name, _)| name.replace('-', "_") == *first)
                .map(|(_, unit)| unit)
        }) {
            return Some(vec![under(std::slice::from_ref(unit), rest)]);
        }
        if EXTERNAL_ROOTS.contains(&first.as_str()) {
            return None;
        }
        let mut found = vec![under(module, segments)];
        let glob_paths = uses
            .filter(|_| globs)
            .map(|uses| uses.globs(at))
            .unwrap_or_default();
        for glob in glob_paths {
            for base in self
                .resolve_path_in(&glob, module, at, depth + 1, false)
                .unwrap_or_default()
            {
                found.extend(
                    self.resolve_path(segments, &base, None, depth + 1)
                        .unwrap_or_default(),
                );
            }
        }
        found.sort();
        found.dedup();
        Some(found)
    }

    /// What a written type names as a receiver: the enclosing impl type for
    /// `Self`; the written name for an unbound single segment (a local,
    /// prelude or glob-imported type, which the resolver's visibility rules
    /// judge); otherwise the absolute path(s) its first segment resolves
    /// to, `|`-separated, or [`TypeRef::Outside`] for a type outside the
    /// project (`io::Error` under `use std::io;`).
    fn type_ref(&self, written: &str, scope: &Scope, at: usize) -> Option<TypeRef> {
        let impl_type = scope.impl_type.as_deref();
        let TypePath::Type(path) = classify_type_path(written, impl_type) else {
            return None;
        };
        if strip_generic_args(written.trim())
            .trim_end_matches("::")
            .rsplit("::")
            .next()
            == Some("Self")
        {
            return Some(TypeRef::Named(path));
        }
        let segments = path_segments(&path);
        let bound = self
            .uses
            .get(&scope.path.join("::"))
            .is_some_and(|uses| uses.binding(&segments[0], Some(at)).is_some());
        if segments.len() == 1 && !bound {
            return Some(TypeRef::Named(path));
        }
        Some(
            match self.resolve_path(&segments, &scope.path, Some(at), 0) {
                Some(found) => TypeRef::Named(
                    found
                        .iter()
                        .map(|segments| segments.join("::"))
                        .collect::<Vec<_>>()
                        .join("|"),
                ),
                None => TypeRef::Outside(path),
            },
        )
    }

    /// The callee hint for a call through `path::name`.
    ///
    /// A type path gives a typed method hint. A module path gives
    /// `@path:<module>[|<module>…]:name` with every module the path can
    /// name from the caller, so the resolver never matches a module by
    /// spelling alone: under `use std::fs;`, `fs::write()` is `@extern:`,
    /// never the project's own `fs::write`.
    fn scoped_call_hint(&self, path: &str, name: &str, scope: &Scope, at: usize) -> String {
        match classify_type_path(path, scope.impl_type.as_deref()) {
            TypePath::Type(_) => match self.type_ref(path, scope, at) {
                Some(receiver) => receiver.hint(name),
                None => format!("@method:{name}"),
            },
            TypePath::Module => {
                match self.resolve_path(&path_segments(path), &scope.path, Some(at), 0) {
                    Some(found) => format!(
                        "@path:{}:{name}",
                        found
                            .iter()
                            .map(|segments| segments.join("::"))
                            .collect::<Vec<_>>()
                            .join("|")
                    ),
                    None => format!("@extern:{path}:{name}"),
                }
            }
            TypePath::Unknown => format!("@method:{name}"),
        }
    }

    /// `impl_of(impl_type, type)`: the absolute type an `impl` block names,
    /// when that is not the module-local path its methods are identified
    /// under. `impl Config` in `b` under `use crate::a::Config;` implements
    /// `a::Config`; `impl Config` for `b`'s own `struct Config` implements
    /// `b::Config` and records nothing. A type from a glob import records
    /// each module the glob can supply it from.
    fn visit_impl_type(&mut self, written: &str, scope: &Scope, at: usize) {
        let path = strip_generic_args(written.trim());
        let segments = path_segments(path);
        let well_formed = !segments.is_empty()
            && segments
                .iter()
                .all(|segment| segment.chars().all(|c| c.is_alphanumeric() || c == '_'));
        if !well_formed {
            return;
        }
        let module = scope.path.join("::");
        let key = format!("{module}::{}", segments.join("::"));
        let uses = self.uses.get(&module);
        let bound = uses.is_some_and(|uses| uses.binding(&segments[0], Some(at)).is_some());
        let local = segments.len() == 1
            && !bound
            && uses.is_some_and(|uses| uses.types.contains(&segments[0]));
        if local {
            return;
        }
        let targets = self
            .resolve_path(&segments, &scope.path, Some(at), 0)
            .unwrap_or_default()
            .into_iter()
            .map(|target| target.join("::"))
            .filter(|target| *target != key)
            .collect::<Vec<_>>();
        for target in targets {
            self.emit("impl_of", &[&key, &target]);
        }
    }

    fn emit(&mut self, p: &str, args: &[&str]) {
        self.out
            .insert((p.to_string(), args.iter().map(|s| s.to_string()).collect()));
    }

    /// Walk any node, tracking module and impl scope.
    fn walk(&mut self, node: Node, scope: &Scope) {
        match node.kind() {
            "mod_item" => {
                let Some(name) = node.child_by_field_name("name") else {
                    self.skipped += 1;
                    return;
                };
                let mut inner = scope.clone();
                inner.path.push(text(name, self.source).to_string());
                self.walk_children(node, &inner);
            }
            "impl_item" => {
                let mut inner = scope.clone();
                inner.impl_type = node
                    .child_by_field_name("type")
                    .map(|t| text(t, self.source).to_string());
                if let Some(ty) = inner.impl_type.as_deref() {
                    self.visit_impl_type(ty, scope, node.start_byte());
                }
                self.walk_children(node, &inner);
            }
            "function_item" => {
                self.visit_function(node, scope);
                // A function body is not walked as items — that would invent
                // nested `defines_fn` entries for closures and inner helpers.
                // But function-local `use` is how a dependency needed by one
                // function is conventionally scoped, and skipping it makes a
                // file that visibly imports a module report no edge to it.
                self.visit_nested_uses(node, scope);
            }
            "use_declaration" => self.visit_use(node, scope),
            _ => self.walk_children(node, scope),
        }
    }

    fn walk_children(&mut self, node: Node, scope: &Scope) {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self.walk(child, scope);
        }
    }

    fn visit_function(&mut self, node: Node, scope: &Scope) {
        let Some(name_node) = node.child_by_field_name("name") else {
            self.skipped += 1;
            return;
        };
        let name = text(name_node, self.source);
        if name.is_empty() {
            self.skipped += 1;
            return;
        }
        let qualified = scope.qualify(name);
        let Some(body) = node.child_by_field_name("body") else {
            // A trait signature declares; it does not define.
            return;
        };

        // A `#[test]` function is a coverage source, not a coverage subject.
        // So is a plain helper inside `#[cfg(test)] mod tests`: it only ever
        // runs under test, so emitting `defines_fn` + `calls_api` for it would
        // let `warn-untested-risky-call` flag fixture code, while recording
        // its callees as `tested_by` keeps test reachability honest.
        let test_entry = has_test_runner_attribute(node, self.source);
        let test_helper = !test_entry
            && (self.test_only_module
                || has_test_cfg_attribute(node, self.source)
                || within_test_module(node, self.source));
        if test_entry || test_helper {
            if test_entry {
                let file_path = self.file_path.to_string();
                self.emit("defines_test", &[&file_path, &qualified]);
            }
            let callees = self.called_names(body, scope);
            for callee in &callees {
                // Preserve direct attribution rows, while the parallel call
                // edge lets a real test reach production through this helper.
                self.emit("tested_by", &[callee, &qualified]);
                self.emit("calls", &[&qualified, callee]);
            }
            if test_helper {
                self.emit("rust_test_helper", &[&qualified]);
            }
            self.record_binary_runs(&qualified, scope, true, test_helper, body, callees);
            return;
        }

        let file_path = self.file_path.to_string();
        self.emit("defines_fn", &[&file_path, &qualified]);
        if scope.impl_type.is_some() {
            self.emit("defines_method", &[&file_path, &qualified]);
        }
        let callees = self.called_names(body, scope);
        for callee in &callees {
            self.emit("calls", &[&qualified, callee]);
        }
        self.record_binary_runs(&qualified, scope, false, true, body, callees);
        for api in self.watched_calls(body) {
            self.emit("calls_api", &[&qualified, &api]);
        }

        // The ownership hook (D13). It runs here, after `defines_fn`, so it
        // receives the identical `Scope::qualify` output — reconstructing that
        // id independently diverges on generic impls and `#[path]` modules —
        // and it never runs for a function the graph has no `defines_fn` for.
        // `is_some` first: `within_test_module` walks the ancestor chain, and
        // with ownership disabled that walk buys nothing, on every function in
        // the repository.
        if self.ownership.is_some()
            && !within_test_module(node, self.source)
            && let Some(collector) = self.ownership.as_mut()
        {
            collector.visit_function(&qualified, body);
        }
    }

    /// Keep what `super::binary_runs` needs about one function: the Cargo
    /// binaries its body names, and its raw callees. `helper` is false for a
    /// `#[test]` function; methods are never helpers, since a call to one is
    /// not resolved within the file.
    fn record_binary_runs(
        &mut self,
        qualified: &str,
        scope: &Scope,
        is_test: bool,
        helper: bool,
        body: Node,
        callees: BTreeSet<String>,
    ) {
        self.binary_runs.push(FunctionRuns {
            qualified: qualified.to_string(),
            module: scope.path.join("::"),
            is_test,
            helper: helper && scope.impl_type.is_none(),
            direct: cargo_bin_exe_names(body, self.source),
            callees,
        });
    }

    /// Call hints for a body. Persistence resolves them to canonical definitions.
    fn called_names(&self, body: Node, scope: &Scope) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let locals = self.local_bindings(body, scope);
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            if n.kind() == "call_expression"
                && let Some(f) = n.child_by_field_name("function")
            {
                let name = self.call_name(f, &locals, scope);
                if !name.is_empty() {
                    found.insert(name);
                }
            } else if n.kind() == "macro_invocation" {
                found.extend(self.called_names_in_macro(n, &locals, scope));
            }
            push_children(n, &mut stack);
        }
        found
    }

    /// A value can shadow a function even when its type is unknown. Keep
    /// the scope of each binding and any receiver type visible in syntax.
    fn local_bindings(&self, body: Node, scope: &Scope) -> LocalBindings {
        let mut locals = LocalBindings::new();
        let mut bind = |name: &str, visible: Range<usize>, ty: Option<TypeRef>| {
            locals
                .entry(name.to_string())
                .or_default()
                .push(LocalBinding { visible, ty });
        };
        if let Some(parameters) = body
            .parent()
            .and_then(|function| function.child_by_field_name("parameters"))
        {
            for parameter in parameters.named_children(&mut parameters.walk()) {
                if parameter.kind() == "parameter"
                    && let Some(pattern) = parameter.child_by_field_name("pattern")
                {
                    if pattern.kind() != "identifier" {
                        for name in pattern_identifiers(pattern, self.source) {
                            bind(name, 0..body.end_byte(), None);
                        }
                        continue;
                    }
                    let ty = parameter.child_by_field_name("type").and_then(|ty| {
                        self.type_ref(
                            written_type_path(text(ty, self.source)),
                            scope,
                            parameter.start_byte(),
                        )
                    });
                    bind(text(pattern, self.source), 0..body.end_byte(), ty);
                }
            }
        }
        let mut declarations = vec![body];
        while let Some(node) = declarations.pop() {
            match node.kind() {
                "function_item" | "const_item" | "static_item" => {
                    // Local items bind throughout their block, even before
                    // the declaration. Associated items belong to their type.
                    if let Some(block) = node.parent().filter(|p| p.kind() == "block")
                        && let Some(name) = node.child_by_field_name("name")
                    {
                        bind(text(name, self.source), block.byte_range(), None);
                    }
                }
                "let_declaration" => {
                    if let Some(pattern) = node.child_by_field_name("pattern") {
                        let until =
                            enclosing(node, &["block"]).map_or(body.end_byte(), |b| b.end_byte());
                        let visible = node.end_byte()..until;
                        if pattern.kind() == "identifier" {
                            bind(
                                text(pattern, self.source),
                                visible,
                                self.let_type(node, scope),
                            );
                        } else {
                            for name in pattern_identifiers(pattern, self.source) {
                                bind(name, visible.clone(), None);
                            }
                        }
                    }
                }
                "let_condition" | "for_expression" | "match_arm" => {
                    if let Some(pattern) = node.child_by_field_name("pattern")
                        && let Some(visible) = pattern_scope(node)
                    {
                        for name in pattern_identifiers(pattern, self.source) {
                            bind(name, visible.clone(), None);
                        }
                    }
                }
                "closure_expression" => {
                    if let Some(parameters) = node.child_by_field_name("parameters") {
                        for name in pattern_identifiers(parameters, self.source) {
                            bind(name, node.byte_range(), None);
                        }
                    }
                }
                _ => {}
            }
            push_children(node, &mut declarations);
        }
        locals
    }

    /// The receiver type a `let` states: its declared type, or the type
    /// path of a `Type::f()` initializer.
    fn let_type(&self, node: Node, scope: &Scope) -> Option<TypeRef> {
        let written = match node.child_by_field_name("type") {
            Some(ty) => text(ty, self.source).to_string(),
            None => {
                let value = node.child_by_field_name("value")?;
                let function = (value.kind() == "call_expression")
                    .then(|| value.child_by_field_name("function"))
                    .flatten()
                    .filter(|function| function.kind() == "scoped_identifier")?;
                text(function.child_by_field_name("path")?, self.source).to_string()
            }
        };
        self.type_ref(written_type_path(&written), scope, node.start_byte())
    }

    /// A call through a local value (including an untyped closure) cannot
    /// establish a direct call to a function with the same name. A `use` in
    /// a more deeply nested block can introduce the name again.
    fn bare_call_hint(
        &self,
        name: &str,
        scope: &Scope,
        at: usize,
        locals: &LocalBindings,
    ) -> Option<String> {
        let imported = self
            .uses
            .get(&scope.path.join("::"))
            .and_then(|uses| uses.binding(name, Some(at)));
        if let Some(local) = local_at(locals, name, at)
            && imported.as_ref().is_none_or(|binding| {
                binding.scope_start == 0 || local.visible.start > binding.scope_start
            })
        {
            return None;
        }
        Some(
            imported
                .and_then(|binding| self.imported_call_hint(binding, scope))
                .unwrap_or_else(|| name.to_owned()),
        )
    }

    /// Keep the original path and leaf of a named import, including private
    /// imports reached through `super`. Each step shortens the module path.
    fn imported_call_hint(&self, binding: UseBinding<'_>, scope: &Scope) -> Option<String> {
        if binding.conflicted {
            // Falling back to the alias itself could credit an unrelated
            // function with that name when different cfg branches bind it.
            return Some(format!("@ambiguous:{}", binding.name));
        }
        let (leaf, path) = binding.path.split_last()?;
        if path.is_empty() {
            return None;
        }
        if path == ["super"] && scope.path.len() > 1 {
            let mut parent = scope.clone();
            parent.path.pop();
            parent.impl_type = None;
            if let Some(original) = self
                .uses
                .get(&parent.path.join("::"))
                .and_then(|uses| uses.binding(leaf, None))
            {
                return self.imported_call_hint(original, &parent);
            }
        }
        Some(self.scoped_call_hint(&path.join("::"), leaf, scope, binding.scope_start))
    }

    /// The name a call's `function` node contributes, or empty for shapes
    /// that name nothing resolvable.
    fn call_name(&self, f: Node, locals: &LocalBindings, scope: &Scope) -> String {
        match f.kind() {
            "generic_function" => f
                .child_by_field_name("function")
                .map(|inner| self.call_name(inner, locals, scope))
                .unwrap_or_default(),
            "identifier" => self
                .bare_call_hint(text(f, self.source), scope, f.start_byte(), locals)
                .unwrap_or_default(),
            "scoped_identifier" => {
                let name = f
                    .child_by_field_name("name")
                    .map(|x| text(x, self.source).to_string())
                    .unwrap_or_default();
                // `Type::assoc_fn()` names a type, so it becomes a typed
                // method hint (`Self` reads as the enclosing impl type). A
                // bare name here would let the resolver attach it to any
                // visible function of that leaf name — including the
                // enclosing impl's own `new` for `serde_json::Map::new()`.
                // Only a module path (`helpers::build()`) keeps the bare
                // name; a type that cannot be named stays an untyped hint.
                let path = f
                    .child_by_field_name("path")
                    .map(|p| text(p, self.source).to_string());
                match path {
                    Some(path) => self.scoped_call_hint(&path, &name, scope, f.start_byte()),
                    None => name,
                }
            }
            "field_expression" => f
                .child_by_field_name("field")
                .map(|x| {
                    let method = text(x, self.source);
                    let receiver = f.child_by_field_name("value");
                    let receiver_type = receiver.and_then(|r| {
                        if r.kind() == "self" {
                            scope
                                .impl_type
                                .as_deref()
                                .map(|ty| TypeRef::Named(ty.to_string()))
                        } else if r.kind() == "identifier" {
                            receiver_at(locals, text(r, self.source), r.start_byte())
                        } else {
                            None
                        }
                    });
                    receiver_type.map_or_else(|| format!("@method:{method}"), |ty| ty.hint(method))
                })
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// Calls nested in a Rust macro token tree are opaque to tree-sitter's
    /// ordinary `call_expression` nodes. Scan only that syntax node after
    /// masking its parsed string/comment descendants; whole-file regexes are
    /// deliberately avoided.
    ///
    /// The syntax in front of each name is kept as the same hint an ordinary
    /// call would produce: `x.len()` is a method call, never a free `len`.
    fn called_names_in_macro(
        &self,
        macro_node: Node,
        locals: &LocalBindings,
        scope: &Scope,
    ) -> BTreeSet<String> {
        let shaped = String::from_utf8_lossy(&self.masked_macro_source(macro_node)).into_owned();
        let impl_type = scope.impl_type.as_deref();
        MACRO_CALL_RE
            .captures_iter(&shaped)
            .filter_map(|captures| {
                let name = captures.get(5)?.as_str();
                let field_receiver = captures.get(1).is_some();
                if let Some(receiver) = captures.get(2) {
                    let receiver = receiver.as_str();
                    let at = macro_node.start_byte() + captures.get(0).map_or(0, |m| m.start());
                    let ty = if field_receiver {
                        None
                    } else if receiver == "self" {
                        impl_type.map(|ty| TypeRef::Named(ty.to_string()))
                    } else {
                        receiver_at(locals, receiver, at)
                    };
                    return Some(ty.map_or_else(|| format!("@method:{name}"), |ty| ty.hint(name)));
                }
                if captures.get(3).is_some() {
                    return Some(format!("@method:{name}"));
                }
                if let Some(path) = captures.get(4) {
                    let path = path
                        .as_str()
                        .split("::")
                        .map(str::trim)
                        .filter(|segment| !segment.is_empty())
                        .collect::<Vec<_>>()
                        .join("::");
                    let at = macro_node.start_byte() + captures.get(0).map_or(0, |m| m.start());
                    return Some(self.scoped_call_hint(&path, name, scope, at));
                }
                let at = macro_node.start_byte() + captures.get(5)?.start();
                self.bare_call_hint(name, scope, at, locals)
            })
            .collect()
    }

    /// The macro's source bytes with parsed string/comment descendants
    /// blanked out.
    fn masked_macro_source(&self, macro_node: Node) -> Vec<u8> {
        let start = macro_node.start_byte();
        let mut shaped = self.source[start..macro_node.end_byte()].to_vec();
        let mut pending = vec![macro_node];
        while let Some(node) = pending.pop() {
            if node != macro_node
                && (node.kind().contains("string") || node.kind().contains("comment"))
            {
                let from = node.start_byte().saturating_sub(start);
                let to = node.end_byte().saturating_sub(start).min(shaped.len());
                shaped[from..to].fill(b' ');
                continue;
            }
            push_children(node, &mut pending);
        }
        shaped
    }

    /// Watched method calls and macro invocations within a body.
    fn watched_calls(&self, body: Node) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            let name = match n.kind() {
                "call_expression" => n
                    .child_by_field_name("function")
                    .filter(|f| f.kind() == "field_expression")
                    .and_then(|f| f.child_by_field_name("field"))
                    .map(|x| text(x, self.source).to_string()),
                "macro_invocation" => n
                    .child_by_field_name("macro")
                    .map(|x| text(x, self.source).to_string()),
                _ => None,
            };
            if let Some(name) = name
                && self.watchlist.contains(&name.as_str())
            {
                found.insert(name);
            }
            push_children(n, &mut stack);
        }
        found
    }

    /// Record every `use` nested inside `node`, without treating anything else
    /// in it as an item.
    ///
    /// The scope stays the enclosing one: a `use` in a function body resolves
    /// against the module the function is written in, exactly as the compiler
    /// resolves it.
    fn visit_nested_uses(&mut self, node: Node, scope: &Scope) {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.kind() == "use_declaration" {
                self.visit_use(child, scope);
            } else {
                self.visit_nested_uses(child, scope);
            }
        }
    }

    /// Intra-crate `use` declarations become `imports` edges. External crates
    /// are ignored: only intra-crate edges can form the cycles we detect.
    ///
    /// Relative anchors (`super::`, `self::`) resolve against `scope`, the
    /// module the statement is written in — not the file. `#[cfg(test)] mod
    /// tests { use super::*; }` is the most common use statement in Rust, and
    /// resolving it against the file would invent an edge to the file's
    /// parent instead of correctly recognizing a self-import.
    fn visit_use(&mut self, node: Node, scope: &Scope) {
        let Some(arg) = node.child_by_field_name("argument") else {
            return;
        };
        let raw = text(arg, self.source);
        if node
            .named_child(0)
            .is_some_and(|child| child.kind() == "visibility_modifier")
        {
            self.visit_reexport(arg, scope);
        }
        // Take the path prefix before any brace group or glob.
        let head = raw.split(['{', '*']).next().unwrap_or("").trim();
        let Some(target) = self.resolve_use_path(head, scope) else {
            return;
        };
        if target.is_empty() || target == self.self_module {
            return;
        }
        let from = self.self_module.clone();
        // A `use` gated by `#[cfg(test)]` — on the statement or an enclosing
        // module — is compiled only under test, so it cannot form a production
        // import cycle. It is kept as `test_imports` because `tested_by`
        // resolution still needs to know what a test brings into scope.
        let relation =
            if has_test_cfg_attribute(node, self.source) || within_test_module(node, self.source) {
                "test_imports"
            } else {
                "imports"
            };
        self.emit(relation, &[&from, &target]);
    }

    /// Resolve a `use` path head to the absolute module it imports, or
    /// `None` when the statement contributes no intra-crate edge.
    ///
    /// Relative anchors (`super::`, `self::`) resolve against `scope`.
    fn resolve_use_path(&self, head: &str, scope: &Scope) -> Option<String> {
        let segments: Vec<&str> = head
            .split("::")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();

        // Resolve the leading anchor to an absolute module path.
        //
        // `floor` is the shortest path the item-dropping step below may leave.
        // Inside our own crate it is 2 — one segment past the crate root —
        // because `use crate::rules_file;` names a *module*, and popping it
        // would both lose the dependency and leave a crate-to-crate self-edge
        // that `in_cycle` reports as a cycle. For a sibling crate the root is
        // a legitimate target: `use phr::Rule;` depends on `phr`, not on a
        // module named `Rule`.
        let (base, floor, rest): (Vec<String>, usize, &[&str]) = match segments.first() {
            Some(&"crate") => (vec![self.unit.id.clone()], 2, &segments[1..]),
            Some(&"self") => (scope.path.clone(), 2, &segments[1..]),
            Some(&"super") => {
                let supers = segments
                    .iter()
                    .take_while(|segment| **segment == "super")
                    .count();
                // `crate` is the root; climbing past it is not a path we
                // can name, so the statement contributes no edge.
                if scope.path.len() <= supers {
                    return None;
                }
                (
                    scope.path[..scope.path.len() - supers].to_vec(),
                    2,
                    &segments[supers..],
                )
            }
            Some(alias) => {
                // An external crate, or a bare item already in scope.
                let target = self.unit.siblings.get(*alias)?;
                (vec![target.clone()], 1, &segments[1..])
            }
            None => return None,
        };
        let mut resolved = base;
        resolved.extend(rest.iter().map(|s| (*s).to_string()));

        // Drop the imported item, leaving its module. A trailing `::` means a
        // brace group or glob followed, so we are already at the module.
        if !head.ends_with("::") && resolved.len() > floor {
            resolved.pop();
        }
        Some(resolved.join("::"))
    }

    /// Record public re-exports so a test's `use super::*`, or a call
    /// written through the re-exporting module (`hook::run_post_check()`),
    /// can resolve names a module deliberately places in its public scope.
    /// Every `pub use` form counts — `a::b`, `a::{b, c}`, nested groups, and
    /// a glob, recorded with item `*` — except a renaming `as` (the exported
    /// name is not the defined one) and a path outside the project
    /// (`pub use std::process::exit;`).
    fn visit_reexport(&mut self, arg: Node, scope: &Scope) {
        let mut exported = ModuleUses::default();
        parse_use_tree(arg, &[], self.source, &mut exported, false);
        let from = scope.path.join("::");
        for (item, path) in exported.names {
            let Some((last, module)) = path.split_last() else {
                continue;
            };
            if *last != item || module.is_empty() {
                continue;
            }
            // Not read through the module's globs: a `pub use` prefix names
            // a child module or an anchored path.
            for target in self
                .resolve_path_in(module, &scope.path, None, 0, false)
                .unwrap_or_default()
            {
                self.emit("reexports", &[&from, &target.join("::"), &item]);
            }
        }
        for glob in exported.globs {
            for target in self
                .resolve_path_in(&glob, &scope.path, None, 0, false)
                .unwrap_or_default()
            {
                self.emit("reexports", &[&from, &target.join("::"), "*"]);
            }
        }
    }
}

/// Push every child of `node` onto a depth-first work stack.
fn push_children<'t>(node: Node<'t>, pending: &mut Vec<Node<'t>>) {
    let mut cursor = node.walk();
    pending.extend(node.children(&mut cursor));
}

/// Strip generic type parameters from a type name so `Vec<T>` becomes `Vec`.
/// This normalizes receiver-type hints so that `let v: Vec<u32> = …; v.push()`
/// matches a method defined on `Vec`, not `Vec<u32>`.
/// The path part of a written type: leading `&`, `mut` and lifetimes
/// removed, so `&'a mut crate::a::Foo` reads as `crate::a::Foo`.
fn written_type_path(ty: &str) -> &str {
    let mut ty = ty.trim();
    loop {
        let before = ty;
        ty = ty.trim_start_matches('&').trim_start();
        if let Some(rest) = ty.strip_prefix("mut ") {
            ty = rest.trim_start();
        }
        if ty.starts_with('\'') {
            ty = ty.split_once(' ').map_or("", |(_, rest)| rest).trim_start();
        }
        if ty == before {
            return ty;
        }
    }
}

fn strip_generic_args(ty: &str) -> &str {
    match ty.find('<') {
        Some(idx) => &ty[..idx],
        None => ty,
    }
}

/// How many `use` bindings deep path resolution follows before giving up.
const MAX_USE_DEPTH: usize = 4;

/// Crates always outside the project. Other external crates are recognized
/// by not being a project sibling and naming no module that exists.
const EXTERNAL_ROOTS: &[&str] = &["std", "core", "alloc"];

/// `use` bindings of one module scope, as written.
#[derive(Debug, Default)]
struct ModuleUses {
    /// Bound name → the path it was bound to (`fs` → `std::fs`).
    names: BTreeMap<String, Vec<String>>,
    /// Conflicting imports cannot establish a unique bare call target.
    conflicts: BTreeSet<String>,
    /// Glob-imported module paths (`super` for `use super::*`).
    globs: Vec<Vec<String>>,
}

impl ModuleUses {
    fn bind(&mut self, name: String, path: Vec<String>) {
        if self.names.get(&name).is_some_and(|old| old != &path) {
            self.conflicts.insert(name.clone());
        }
        self.names.insert(name, path);
    }
}

/// The `use` items of one module scope: those written at module level, and
/// those written inside a function body or block, which bind only within
/// that block's byte range. Also the type names the module defines in this
/// file, to tell an `impl` of a local type from one of an imported type.
#[derive(Debug, Default)]
struct ScopeUses {
    module: ModuleUses,
    blocks: Vec<(Range<usize>, ModuleUses)>,
    types: BTreeSet<String>,
}

struct UseBinding<'a> {
    name: &'a str,
    path: &'a [String],
    /// A block import is visible from the opening brace. Zero denotes
    /// module scope, outside all function bodies.
    scope_start: usize,
    conflicted: bool,
}

impl ScopeUses {
    /// The path `name` is bound to at byte `at`: the innermost enclosing
    /// block's own `use` first, then the module's.
    fn binding(&self, name: &str, at: Option<usize>) -> Option<UseBinding<'_>> {
        self.blocks_at(at)
            .chain(std::iter::once((0, &self.module)))
            .find_map(|(scope_start, uses)| {
                let (name, path) = uses.names.get_key_value(name)?;
                Some(UseBinding {
                    name,
                    path,
                    scope_start,
                    conflicted: uses.conflicts.contains(name),
                })
            })
    }

    /// Glob imports in effect at byte `at`.
    fn globs(&self, at: Option<usize>) -> Vec<Vec<String>> {
        self.blocks_at(at)
            .flat_map(|(_, uses)| uses.globs.iter().cloned())
            .chain(self.module.globs.iter().cloned())
            .collect()
    }

    /// Block-local `use` sets containing `at`, innermost first.
    fn blocks_at(&self, at: Option<usize>) -> impl Iterator<Item = (usize, &ModuleUses)> {
        let mut containing = at
            .map(|at| {
                self.blocks
                    .iter()
                    .filter(|(range, _)| range.contains(&at))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        containing.sort_by_key(|(range, _)| range.end - range.start);
        containing
            .into_iter()
            .map(|(range, uses)| (range.start, uses))
    }
}

/// Module path (`::`-joined) → that module's `use` bindings.
type UseMap = BTreeMap<String, ScopeUses>;

type LocalBindings = BTreeMap<String, Vec<LocalBinding>>;

struct LocalBinding {
    visible: Range<usize>,
    ty: Option<TypeRef>,
}

/// A receiver's type for a method hint.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TypeRef {
    /// A project-resolvable type: written unqualified, or absolute
    /// path(s) separated by `|`.
    Named(String),
    /// A type outside the project; the call can name no project method.
    Outside(String),
}

impl TypeRef {
    fn hint(&self, method: &str) -> String {
        match self {
            TypeRef::Named(ty) => format!("@method:{}:{method}", strip_generic_args(ty)),
            TypeRef::Outside(ty) => format!("@extern:{}:{method}", strip_generic_args(ty)),
        }
    }
}

/// The active local binding, even when its type is unknown.
fn local_at<'a>(locals: &'a LocalBindings, name: &str, at: usize) -> Option<&'a LocalBinding> {
    locals
        .get(name)?
        .iter()
        .filter(|binding| binding.visible.contains(&at))
        .max_by_key(|binding| binding.visible.start)
}

/// The type of the binding of `name` in effect at byte `at`.
fn receiver_at(locals: &LocalBindings, name: &str, at: usize) -> Option<TypeRef> {
    local_at(locals, name, at)?.ty.clone()
}

/// The initializer, iterator expression and `else` arm see the outer binding.
fn pattern_scope(node: Node) -> Option<Range<usize>> {
    match node.kind() {
        "let_condition" => {
            let owner = enclosing(node, &["if_expression", "while_expression"])?;
            let branch = owner
                .child_by_field_name("consequence")
                .or_else(|| owner.child_by_field_name("body"))?;
            Some(node.end_byte()..branch.end_byte())
        }
        "for_expression" => Some(node.child_by_field_name("body")?.byte_range()),
        "match_arm" => Some(node.byte_range()),
        _ => None,
    }
}

/// The nearest ancestor of `node` whose kind is one of `kinds`.
fn enclosing<'t>(node: Node<'t>, kinds: &[&str]) -> Option<Node<'t>> {
    let mut current = node.parent();
    while let Some(candidate) = current {
        if kinds.contains(&candidate.kind()) {
            return Some(candidate);
        }
        current = candidate.parent();
    }
    None
}

/// Names introduced by a pattern. A guard expression, constructor path
/// or type annotation can *use* a name without binding it.
fn pattern_identifiers<'s>(pattern: Node, source: &'s [u8]) -> Vec<&'s str> {
    let mut names = Vec::new();
    let mut pending = vec![pattern];
    while let Some(node) = pending.pop() {
        match node.kind() {
            "identifier" | "shorthand_field_identifier" => names.push(text(node, source)),
            "scoped_identifier" | "scoped_type_identifier" => {}
            "match_pattern" | "parameter" | "struct_pattern" | "tuple_struct_pattern" => {
                let excluded = node
                    .child_by_field_name("condition")
                    .or_else(|| node.child_by_field_name("type"));
                pending.extend(
                    node.named_children(&mut node.walk())
                        .filter(|child| Some(*child) != excluded),
                );
            }
            _ => push_children(node, &mut pending),
        }
    }
    names
}

fn path_segments(path: &str) -> Vec<String> {
    path.split("::")
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect()
}

/// Every `use` in the file, grouped by the module scope it is written in
/// (inline `mod` blocks nest). A `use` inside a function body or other
/// block is kept with that block's byte range, since it binds only there.
/// The type names each module scope defines are collected alongside.
fn collect_uses(root: Node, source: &[u8], root_path: Vec<String>) -> UseMap {
    let mut uses = UseMap::new();
    let mut pending = vec![(root, root_path, None::<Range<usize>>)];
    while let Some((node, path, block)) = pending.pop() {
        match node.kind() {
            "mod_item" => {
                if let (Some(name), Some(body)) = (
                    node.child_by_field_name("name"),
                    node.child_by_field_name("body"),
                ) {
                    let mut inner = path.clone();
                    inner.push(text(name, source).to_string());
                    pending.push((body, inner, None));
                }
            }
            "use_declaration" => {
                if let Some(arg) = node.child_by_field_name("argument") {
                    let scope = uses.entry(path.join("::")).or_default();
                    let target = match &block {
                        Some(range) => {
                            let index = scope
                                .blocks
                                .iter()
                                .position(|(existing, _)| existing == range)
                                .unwrap_or_else(|| {
                                    scope.blocks.push((range.clone(), ModuleUses::default()));
                                    scope.blocks.len() - 1
                                });
                            &mut scope.blocks[index].1
                        }
                        None => &mut scope.module,
                    };
                    parse_use_tree(arg, &[], source, target, true);
                }
            }
            kind => {
                if block.is_none()
                    && matches!(
                        kind,
                        "struct_item" | "enum_item" | "union_item" | "type_item" | "trait_item"
                    )
                    && let Some(name) = node.child_by_field_name("name")
                {
                    uses.entry(path.join("::"))
                        .or_default()
                        .types
                        .insert(text(name, source).to_string());
                }
                let block = if kind == "block" {
                    Some(node.start_byte()..node.end_byte())
                } else {
                    block
                };
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    pending.push((child, path.clone(), block.clone()));
                }
            }
        }
    }
    uses
}

/// Add the bindings of one `use` tree under `prefix`. `aliases` keeps
/// `a as b` (bound as `b`); without it a renaming import is skipped.
fn parse_use_tree(
    node: Node,
    prefix: &[String],
    source: &[u8],
    uses: &mut ModuleUses,
    aliases: bool,
) {
    let under = |path: &str| {
        prefix
            .iter()
            .cloned()
            .chain(path_segments(path))
            .collect::<Vec<_>>()
    };
    match node.kind() {
        "use_as_clause" => {
            if let (true, Some(path), Some(alias)) = (
                aliases,
                node.child_by_field_name("path"),
                node.child_by_field_name("alias"),
            ) && text(alias, source) != "_"
            {
                uses.bind(text(alias, source).to_string(), under(text(path, source)));
            }
        }
        "scoped_use_list" => {
            let inner = node
                .child_by_field_name("path")
                .map_or_else(|| prefix.to_vec(), |path| under(text(path, source)));
            if let Some(list) = node.child_by_field_name("list") {
                parse_use_tree(list, &inner, source, uses, aliases);
            }
        }
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                parse_use_tree(child, prefix, source, uses, aliases);
            }
        }
        "use_wildcard" => {
            let written = text(node, source).trim_end_matches('*');
            uses.globs.push(under(written));
        }
        _ => {
            let path = under(text(node, source));
            // `a::{self}` binds `a`.
            let path = if path.last().map(String::as_str) == Some("self") && path.len() > 1 {
                path[..path.len() - 1].to_vec()
            } else {
                path
            };
            if let Some(name) = path
                .last()
                .filter(|name| !matches!(name.as_str(), "self" | "super" | "crate"))
            {
                uses.bind(name.clone(), path.clone());
            }
        }
    }
}

/// What a written path names, as far as syntax can tell.
#[derive(Debug, PartialEq, Eq)]
enum TypePath {
    /// A type, generics stripped (`Vec`, `serde_json::Map`, the impl type
    /// for `Self`).
    Type(String),
    /// A module (`helpers`, `crate::graph`): its functions are free functions.
    Module,
    /// Something that is a type but cannot be named here: `<T as Trait>`,
    /// `Self` outside an impl, `impl Trait`, a tuple or slice.
    Unknown,
}

/// Classify a path by Rust's naming convention: a last segment that starts
/// with an uppercase letter, or is a primitive, is a type; any other plain
/// path is a module.
fn classify_type_path(path: &str, impl_type: Option<&str>) -> TypePath {
    let path = strip_generic_args(path.trim()).trim_end_matches("::");
    let well_formed = !path.is_empty()
        && path.split("::").all(|segment| {
            segment
                .chars()
                .next()
                .is_some_and(|c| c.is_alphabetic() || c == '_')
                && segment.chars().all(|c| c.is_alphanumeric() || c == '_')
        });
    if !well_formed {
        return TypePath::Unknown;
    }
    let last = path.rsplit("::").next().unwrap_or(path);
    if last == "Self" {
        return impl_type.map_or(TypePath::Unknown, |ty| {
            TypePath::Type(strip_generic_args(ty).to_string())
        });
    }
    if last.starts_with(|c: char| c.is_uppercase()) || PRIMITIVE_TYPES.contains(&last) {
        TypePath::Type(path.to_string())
    } else {
        TypePath::Module
    }
}

/// Extract every base relation from one Rust file.
pub fn extract_rust(
    file_path: &str,
    content: &str,
    watchlist: &[&str],
    unit: &UnitContext,
) -> Extracted {
    extract_rust_file(
        file_path,
        content,
        &RustExtractOptions {
            watchlist,
            unit,
            module_override: None,
            ownership: &OwnershipConfig::disabled(),
        },
    )
}

/// Knobs for one Rust extraction.
#[derive(Clone, Copy)]
pub struct RustExtractOptions<'a> {
    pub watchlist: &'a [&'a str],
    pub unit: &'a UnitContext,
    /// Module id the walk already computed for a `#[path]`-included file.
    pub module_override: Option<&'a str>,
    pub ownership: &'a OwnershipConfig,
}

/// Extract with the opt-in ownership enrichment applied.
///
/// Ownership is off unless a project's `[ownership.rust]` section turns it on,
/// so the callers that do not pass a config keep exactly their current output
/// (spec §4.2: the enrichment is an opt-in, never an unconditional expansion of
/// the Rust language pack).
///
/// Thin shim over [`extract_rust_file`] kept for existing callers.
pub fn extract_rust_at_module_with_ownership(
    file_path: &str,
    content: &str,
    watchlist: &[&str],
    unit: &UnitContext,
    module_override: Option<&str>,
    ownership: &OwnershipConfig,
) -> Extracted {
    extract_rust_file(
        file_path,
        content,
        &RustExtractOptions {
            watchlist,
            unit,
            module_override,
            ownership,
        },
    )
}

/// Extract every base relation from one Rust file.
pub fn extract_rust_file(
    file_path: &str,
    content: &str,
    opts: &RustExtractOptions<'_>,
) -> Extracted {
    extract_rust_file_with_test_context(file_path, content, opts, false)
}

pub(super) fn extract_rust_file_in_test_module(
    file_path: &str,
    content: &str,
    opts: &RustExtractOptions<'_>,
) -> Extracted {
    extract_rust_file_with_test_context(file_path, content, opts, true)
}

fn extract_rust_file_with_test_context(
    file_path: &str,
    content: &str,
    opts: &RustExtractOptions<'_>,
    test_only_module: bool,
) -> Extracted {
    if !file_path.ends_with(".rs") {
        return Extracted::default();
    }
    // A file we cannot parse contributes no edges at all: a partial edge set
    // is indistinguishable from a shrinking one, and would read downstream as
    // "this function lost its test" (spec §4.6).
    let Some(parsed) = ParsedFile::parse_rust(content) else {
        return Extracted::unparseable();
    };
    let ParsedFile::Rust { tree, source } = &parsed else {
        return Extracted::unparseable();
    };
    // A tree with error nodes is a half-edited file. Publishing its partial
    // edges would silently drop whatever the parser could not reach, which
    // reads downstream as "these functions lost their tests".
    if tree.root_node().has_error() {
        return Extracted::unparseable();
    }

    let RustExtractOptions {
        watchlist,
        unit,
        module_override,
        ownership,
    } = *opts;
    let test_only_module =
        test_only_module || has_inner_test_cfg_attribute(tree.root_node(), source.as_bytes());
    let self_module = module_override
        .map(str::to_string)
        .unwrap_or_else(|| module_path(file_path, unit));
    // Include/exclude filter `sync::tracked_files`, never a directory walk of
    // their own (D16); applying them here as well keeps a caller that forgot
    // the filter from indexing an out-of-scope file.
    let collector = (ownership.enabled && ownership.matches(file_path))
        .then(|| FileOwnership::new(file_path, source.as_bytes(), ownership));
    let mut sensor = Sensor {
        file_path,
        source: source.as_bytes(),
        watchlist,
        self_module: self_module.clone(),
        unit,
        test_only_module,
        out: BTreeSet::new(),
        ownership: collector,
        skipped: 0,
        uses: collect_uses(
            tree.root_node(),
            source.as_bytes(),
            self_module.split("::").map(str::to_string).collect(),
        ),
        binary_runs: Vec::new(),
    };
    sensor.emit("file_type", &[file_path, file_type(file_path)]);
    // Links a file to its module, so a rule matching on module-keyed
    // relations (`in_cycle`) can be scoped to the file being edited.
    sensor.emit("declares_module", &[file_path, &self_module]);
    if unit.id != "rust:crate" || !unit.module_base.is_empty() {
        sensor.emit("build_member", &[file_path, &unit.id]);
    }

    let root_scope = Scope {
        path: self_module.split("::").map(str::to_string).collect(),
        impl_type: None,
    };
    sensor.walk(tree.root_node(), &root_scope);
    for (p, args) in binary_run_edges(&sensor.binary_runs) {
        sensor.out.insert((p.to_string(), args));
    }

    emit_rhai_boundary(&mut sensor, tree.root_node(), source);

    let mut edges: Vec<Edge> = sensor
        .out
        .iter()
        .map(|(p, a)| Edge {
            p: p.clone(),
            a: a.clone(),
            src: file_path.to_string(),
            d: false,
        })
        .collect();
    // `finish` appends the file's `ownership_analysis_status`, so it must run
    // even for a file that produced no sites: "we looked and found nothing" is
    // not the same claim as "we never looked" (spec §3, §10).
    if let Some(collector) = sensor.ownership.take() {
        edges.extend(collector.finish());
    }
    Extracted {
        edges,
        skipped: sensor.skipped,
        parse_failed: false,
    }
}

/// Rhai's host API is string-dispatched. Record only bounded literal
/// registrations and literal script paths; dynamic names remain unknown.
/// Restrict regexes to syntax nodes so examples in comments and string
/// fixtures cannot masquerade as executable registrations.
fn emit_rhai_boundary(sensor: &mut Sensor<'_>, root: Node, source: &str) {
    let self_module = sensor.self_module.clone();
    let boundary_source = rhai_boundary_nodes(root, source).join("\n");
    emit_rhai_registrations(sensor, &self_module, root, source);
    emit_rhai_proxies_and_loaders(sensor, &self_module, &boundary_source);
}

/// Source text of every call/macro node that can register or load Rhai.
fn rhai_boundary_nodes(root: Node, source: &str) -> Vec<String> {
    let mut boundary_nodes = Vec::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.kind() == "call_expression"
            && let Some(function) = node.child_by_field_name("function")
            && let Ok(function_name) = function.utf8_text(source.as_bytes())
            && matches!(
                function_name
                    .rsplit(['.', ':'])
                    .find(|part| !part.is_empty()),
                Some("register_fn" | "compile_file" | "compile" | "eval_file")
            )
            && let Ok(text) = node.utf8_text(source.as_bytes())
        {
            boundary_nodes.push(text.to_string());
        } else if node.kind() == "macro_invocation"
            && let Ok(text) = node.utf8_text(source.as_bytes())
            && text.trim_start().starts_with("register_state_proxy!")
        {
            boundary_nodes.push(text.to_string());
        }
        push_children(node, &mut pending);
    }
    boundary_nodes
}

/// `register_fn("name", backing)` exposures and their backing functions.
fn emit_rhai_registrations(sensor: &mut Sensor<'_>, self_module: &str, root: Node, source: &str) {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        push_children(node, &mut pending);
        if node.kind() != "call_expression" {
            continue;
        }
        let Some(function) = node.child_by_field_name("function") else {
            continue;
        };
        let function_name = function.child_by_field_name("field").unwrap_or(function);
        if function_name
            .utf8_text(source.as_bytes())
            .ok()
            .and_then(|name| name.rsplit("::").next())
            != Some("register_fn")
        {
            continue;
        }
        let Some(arguments) = node.child_by_field_name("arguments") else {
            continue;
        };
        let mut cursor = arguments.walk();
        let args: Vec<_> = arguments
            .named_children(&mut cursor)
            .filter(|node| !matches!(node.kind(), "line_comment" | "block_comment"))
            .collect();
        let [name, backing] = args.as_slice() else {
            continue;
        };
        if name.kind() != "string_literal" {
            continue;
        }
        let Ok(text) = name.utf8_text(source.as_bytes()) else {
            continue;
        };
        let Some(name) = text
            .strip_prefix('"')
            .and_then(|text| text.strip_suffix('"'))
        else {
            continue;
        };
        if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        let callable = format!("rhai:callable::{name}");
        sensor.emit("exposes", &[self_module, &callable]);
        if let Some(backing) = rhai_backing(*backing, source) {
            sensor.emit("rhai_callable_backing", &[&callable, backing]);
        }
    }
}

/// Only direct function references or a single forwarding expression are evidence.
/// Multi-statement, branching, method, and nested-call closures remain unknown.
fn rhai_backing<'a>(node: Node, source: &'a str) -> Option<&'a str> {
    let mut target = node;
    if node.kind() == "closure_expression" {
        target = node.child_by_field_name("body")?;
        if target.kind() == "block" {
            let mut cursor = target.walk();
            let body: Vec<_> = target
                .named_children(&mut cursor)
                .filter(|node| !matches!(node.kind(), "line_comment" | "block_comment"))
                .collect();
            let [expression] = body.as_slice() else {
                return None;
            };
            target = *expression;
        }
        if target.kind() != "call_expression" {
            return None;
        }
        let arguments = target.child_by_field_name("arguments")?;
        let mut pending = vec![arguments];
        while let Some(arg) = pending.pop() {
            if matches!(
                arg.kind(),
                "call_expression" | "closure_expression" | "macro_invocation" | "block"
            ) {
                return None;
            }
            push_children(arg, &mut pending);
        }
        target = target.child_by_field_name("function")?;
        // Calling a closure parameter does not identify a Rust backing function.
        let name = target.utf8_text(source.as_bytes()).ok()?;
        let mut pending = vec![node.child_by_field_name("parameters")?];
        while let Some(parameter) = pending.pop() {
            if parameter.kind() == "identifier"
                && parameter.utf8_text(source.as_bytes()).ok() == Some(name)
            {
                return None;
            }
            push_children(parameter, &mut pending);
        }
    }
    if !matches!(target.kind(), "identifier" | "scoped_identifier") {
        return None;
    }
    target
        .utf8_text(source.as_bytes())
        .ok()?
        .rsplit("::")
        .next()
}

/// `register_state_proxy!` exposures/backings and literal `.rhai` loads.
fn emit_rhai_proxies_and_loaders(
    sensor: &mut Sensor<'_>,
    self_module: &str,
    boundary_source: &str,
) {
    let proxy_registration =
        regex::Regex::new(r#"register_state_proxy!\s*\([^,]+,[^,]+,\s*"([_A-Za-z][_A-Za-z0-9]*)""#)
            .expect("static Rhai proxy registration regex");
    for captures in proxy_registration.captures_iter(boundary_source) {
        if let Some(name) = captures.get(1).map(|value| value.as_str()) {
            sensor.emit("exposes", &[self_module, &format!("rhai:callable::{name}")]);
        }
    }
    let proxy_backing = regex::Regex::new(
        r#"register_state_proxy!\s*\([^,]+,[^,]+,\s*"([_A-Za-z][_A-Za-z0-9]*)"\s*,\s*([_A-Za-z][_A-Za-z0-9]*)"#,
    )
    .expect("static Rhai proxy backing regex");
    for captures in proxy_backing.captures_iter(boundary_source) {
        let (Some(name), Some(backing)) = (
            captures.get(1).map(|value| value.as_str()),
            captures.get(2).map(|value| value.as_str()),
        ) else {
            continue;
        };
        sensor.emit(
            "rhai_callable_backing",
            &[&format!("rhai:callable::{name}"), backing],
        );
    }
    let loader = regex::Regex::new(
        r#"(?:compile_file|compile|eval_file)\s*\(\s*(?:PathBuf::from\s*\(\s*)?"([^"\r\n]+\.rhai)""#,
    )
    .expect("static Rhai loader regex");
    for captures in loader.captures_iter(boundary_source) {
        if let Some(path) = captures.get(1).map(|value| value.as_str()) {
            sensor.emit("loads_rhai_script", &[self_module, path]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unit::TsConfig;
    use std::collections::BTreeMap;

    fn edges_of(x: &Extracted, p: &str) -> Vec<Vec<String>> {
        x.edges
            .iter()
            .filter(|e| e.p == p)
            .map(|e| e.a.clone())
            .collect()
    }

    fn run(path: &str, src: &str) -> Extracted {
        extract_rust(path, src, DEFAULT_WATCHLIST, &UnitContext::default())
    }

    #[test]
    fn literal_rhai_registration_and_loader_are_graph_evidence() {
        let out = run(
            "src/bridge.rs",
            r#"
            fn state_attempt_stunning_strike() {}
            fn install(engine: &mut Engine) {
                engine.register_fn("state_attempt_stunning_strike", state_attempt_stunning_strike);
                engine.compile_file("scripts/combat.rhai");
            }
            "#,
        );
        assert_eq!(
            edges_of(&out, "exposes"),
            vec![vec![
                "rust:crate::bridge".to_string(),
                "rhai:callable::state_attempt_stunning_strike".to_string()
            ]]
        );
        assert_eq!(
            edges_of(&out, "loads_rhai_script")[0][1],
            "scripts/combat.rhai"
        );
        assert_eq!(
            edges_of(&out, "rhai_callable_backing"),
            vec![vec![
                "rhai:callable::state_attempt_stunning_strike".to_string(),
                "state_attempt_stunning_strike".to_string()
            ]]
        );
    }

    #[test]
    fn forwarding_rhai_closures_have_only_unambiguous_backings() {
        let out = run(
            "src/bridge.rs",
            r#"
            fn install(engine: &mut Engine) {
                engine.register_fn("direct", |mut state: State| backend(state));
                engine.register_fn("block", move |s| { /* forwarding */ host::forward(s) });
                engine.register_fn("named", host::named);
                engine.register_fn("multi", |s| { log(s); backend(s) });
                engine.register_fn("nested", |s| backend(convert(s)));
                engine.register_fn("branch", |s| if s { first() } else { second() });
                engine.register_fn("method", |s| s.backend());
                engine.register_fn("parameter", |backend| backend());
                engine.register_fn("arithmetic", |s| s + 1);
                engine.register_fn("comment", |s| {
                    // register_fn("fake", mut)
                    s
                });
            }
        "#,
        );
        let mut backings = edges_of(&out, "rhai_callable_backing");
        backings.sort();
        assert_eq!(
            backings,
            vec![
                vec!["rhai:callable::block".to_string(), "forward".to_string()],
                vec!["rhai:callable::direct".to_string(), "backend".to_string()],
                vec!["rhai:callable::named".to_string(), "named".to_string()],
            ]
        );
        assert_eq!(edges_of(&out, "exposes").len(), 10);
    }

    #[test]
    fn closure_and_proxy_macro_registrations_are_exposed_rhai_names() {
        let out = run(
            "src/bridge.rs",
            r#"
            fn install(engine: &mut Engine) {
                engine.register_fn("ability_modifier", |score: i64| score - 10);
                register_state_proxy!(engine, state, "state_get_hp", get_hp);
            }
            "#,
        );
        let exposed = edges_of(&out, "exposes");
        assert!(
            exposed
                .iter()
                .any(|args| args[1] == "rhai:callable::ability_modifier")
        );
        assert!(
            exposed
                .iter()
                .any(|args| args[1] == "rhai:callable::state_get_hp")
        );
        assert_eq!(
            edges_of(&out, "rhai_callable_backing"),
            vec![vec![
                "rhai:callable::state_get_hp".to_string(),
                "get_hp".to_string()
            ]]
        );
    }

    #[test]
    fn rhai_boundary_examples_in_rust_comments_and_strings_are_not_evidence() {
        let out = run(
            "src/docs.rs",
            r##"
            fn example() {
                // engine.register_fn("comment_only", comment_only);
                let fixture = r#"engine.register_fn("fixture_only", fixture_only);"#;
            }
            "##,
        );
        assert!(edges_of(&out, "exposes").is_empty());
        assert!(edges_of(&out, "rhai_callable_backing").is_empty());
    }

    // ─── module naming ──────────────────────────────────────────────

    #[test]
    fn a_module_file_maps_to_its_module_path() {
        assert_eq!(
            module_path("src/network.rs", &UnitContext::default()),
            "rust:crate::network"
        );
    }

    #[test]
    fn lib_rs_maps_to_the_crate_root() {
        assert_eq!(
            module_path("src/lib.rs", &UnitContext::default()),
            "rust:crate"
        );
    }

    #[test]
    fn a_nested_directory_becomes_a_nested_module_path() {
        assert_eq!(
            module_path("src/graph/store.rs", &UnitContext::default()),
            "rust:crate::graph::store"
        );
    }

    #[test]
    fn a_mod_rs_file_names_its_directory() {
        assert_eq!(
            module_path("src/graph/mod.rs", &UnitContext::default()),
            "rust:crate::graph"
        );
    }

    #[test]
    fn a_targets_module_path_does_not_restate_its_own_path() {
        // The unit prefix already says `#bench:graph_sync`; repeating
        // `crates::phronesis_mcp::benches::graph_sync` after it is noise that
        // also makes the identity depend on where the package sits in the
        // repo.
        let unit = UnitContext {
            id: "rust:app#bench:sync".to_string(),
            module_base: "crates/app/benches/sync".to_string(),
            siblings: BTreeMap::new(),
            ts: TsConfig::default(),
            files: Vec::new(),
            lua_files: Vec::new(),
            cue_files: Vec::new(),
            test_target: false,
        };
        assert_eq!(
            module_path("crates/app/benches/sync.rs", &unit),
            "rust:app#bench:sync"
        );
    }

    #[test]
    fn a_module_beside_a_crate_root_file_is_named_relative_to_it() {
        // Rust resolves `mod helper;` in a target root against the root
        // file's directory, so the graph must too.
        let unit = UnitContext {
            id: "rust:app#test:hooks".to_string(),
            module_base: "crates/app/tests/hooks".to_string(),
            siblings: BTreeMap::new(),
            ts: TsConfig::default(),
            files: Vec::new(),
            lua_files: Vec::new(),
            cue_files: Vec::new(),
            test_target: false,
        };
        assert_eq!(
            module_path("crates/app/tests/helper.rs", &unit),
            "rust:app#test:hooks::helper"
        );
    }

    #[test]
    fn a_library_module_is_named_relative_to_the_source_root() {
        let unit = UnitContext {
            id: "rust:app".to_string(),
            module_base: "crates/app/src/lib".to_string(),
            siblings: BTreeMap::new(),
            ts: TsConfig::default(),
            files: Vec::new(),
            lua_files: Vec::new(),
            cue_files: Vec::new(),
            test_target: false,
        };
        assert_eq!(module_path("crates/app/src/lib.rs", &unit), "rust:app");
        assert_eq!(
            module_path("crates/app/src/graph/store.rs", &unit),
            "rust:app::graph::store"
        );
        assert_eq!(
            module_path("crates/app/src/graph/mod.rs", &unit),
            "rust:app::graph"
        );
    }

    // ─── file_type ──────────────────────────────────────────────────

    #[test]
    fn a_src_file_is_production() {
        assert_eq!(
            edges_of(&run("src/a.rs", "fn f() {}"), "file_type"),
            vec![vec!["src/a.rs".to_string(), "production".to_string()]]
        );
    }

    #[test]
    fn a_file_under_tests_is_a_test_file() {
        assert_eq!(
            edges_of(&run("tests/a.rs", "fn f() {}"), "file_type"),
            vec![vec!["tests/a.rs".to_string(), "test".to_string()]]
        );
    }

    #[test]
    fn a_file_under_examples_is_an_example() {
        assert_eq!(
            edges_of(&run("examples/a.rs", "fn f() {}"), "file_type"),
            vec![vec!["examples/a.rs".to_string(), "example".to_string()]]
        );
    }

    #[test]
    fn build_rs_is_a_build_file() {
        assert_eq!(
            edges_of(&run("build.rs", "fn main() {}"), "file_type"),
            vec![vec!["build.rs".to_string(), "build".to_string()]]
        );
    }

    // ─── defines_fn ─────────────────────────────────────────────────

    #[test]
    fn a_file_declares_its_own_module() {
        assert_eq!(
            edges_of(&run("src/network.rs", "fn f() {}"), "declares_module"),
            vec![vec![
                "src/network.rs".to_string(),
                "rust:crate::network".to_string()
            ]]
        );
    }

    #[test]
    fn a_free_function_is_defined_with_its_qualified_name() {
        let out = run("src/network.rs", "fn fire() {}");
        assert_eq!(
            edges_of(&out, "defines_fn"),
            vec![vec![
                "src/network.rs".to_string(),
                "rust:crate::network::fire".to_string()
            ]]
        );
    }

    #[test]
    fn an_inline_mod_block_extends_the_qualified_name() {
        let out = run("src/network.rs", "mod inner { fn fire() {} }");
        assert_eq!(
            edges_of(&out, "defines_fn")[0][1],
            "rust:crate::network::inner::fire"
        );
    }

    #[test]
    fn an_impl_method_is_qualified_by_its_type() {
        let out = run("src/network.rs", "impl Network { fn fire(&self) {} }");
        assert_eq!(
            edges_of(&out, "defines_fn")[0][1],
            "rust:crate::network::Network::fire"
        );
    }

    #[test]
    fn a_trait_signature_without_a_body_is_not_a_definition() {
        let out = run("src/a.rs", "trait T { fn f(&self); }");
        assert!(edges_of(&out, "defines_fn").is_empty());
    }

    // ─── calls_api ──────────────────────────────────────────────────

    // Fixtures use `expect` rather than `unwrap` as the watched method: the
    // repo's own `enforce-no-unwrap-in-src` rule scans whole-file content and
    // cannot tell a fixture string from real code.
    #[test]
    fn a_watched_method_call_is_recorded_against_its_caller() {
        let out = run("src/a.rs", "fn f() { let x = g().expect(\"m\"); }");
        assert_eq!(
            edges_of(&out, "calls_api"),
            vec![vec!["rust:crate::a::f".to_string(), "expect".to_string()]]
        );
    }

    #[test]
    fn a_watched_macro_is_recorded_against_its_caller() {
        let out = run("src/a.rs", "fn f() { panic!(\"boom\"); }");
        assert_eq!(
            edges_of(&out, "calls_api"),
            vec![vec!["rust:crate::a::f".to_string(), "panic".to_string()]]
        );
    }

    #[test]
    fn an_unwatched_method_call_is_ignored() {
        let out = run("src/a.rs", "fn f() { g().into_iter(); }");
        assert!(edges_of(&out, "calls_api").is_empty());
    }

    #[test]
    fn a_call_named_in_a_string_literal_is_not_a_call() {
        // The reason regex extraction was rejected.
        let out = run("src/a.rs", "fn f() { let s = \"call .expect() here\"; }");
        assert!(edges_of(&out, "calls_api").is_empty());
    }

    #[test]
    fn a_call_inside_a_comment_is_not_a_call() {
        let out = run("src/a.rs", "fn f() { // x.expect(\"m\")\n }");
        assert!(edges_of(&out, "calls_api").is_empty());
    }

    #[test]
    fn the_watchlist_bounds_what_is_recorded() {
        let out = extract_rust(
            "src/a.rs",
            "fn f() { g().expect(\"m\"); }",
            &["unwrap"],
            &UnitContext::default(),
        );
        assert!(edges_of(&out, "calls_api").is_empty());
    }

    #[test]
    fn repeated_calls_collapse_to_one_edge() {
        let out = run(
            "src/a.rs",
            "fn f() { a().expect(\"m\"); b().expect(\"m\"); }",
        );
        assert_eq!(edges_of(&out, "calls_api").len(), 1);
    }

    // ─── imports ────────────────────────────────────────────────────

    #[test]
    fn a_use_declaration_becomes_an_import_edge() {
        let out = run("src/a.rs", "use crate::network::Thing;");
        assert_eq!(
            edges_of(&out, "imports"),
            vec![vec![
                "rust:crate::a".to_string(),
                "rust:crate::network".to_string()
            ]]
        );
    }

    #[test]
    fn a_module_only_use_keeps_the_module_as_the_target() {
        // `use crate::rules_file;` names a module, not an item in one. Popping
        // the last segment here collapses the edge onto the crate root, which
        // both loses the real dependency and manufactures a crate-to-crate
        // self-edge that `in_cycle` then reports as a cycle.
        let out = run("src/a.rs", "use crate::rules_file;");
        assert_eq!(
            edges_of(&out, "imports"),
            vec![vec![
                "rust:crate::a".to_string(),
                "rust:crate::rules_file".to_string()
            ]]
        );
    }

    #[test]
    fn a_use_inside_a_function_body_becomes_an_import_edge() {
        // Function-local `use` is how a dependency needed by exactly one
        // function is conventionally scoped. Skipping the body means a file
        // that visibly imports a module reports no edge to it.
        let out = run(
            "src/a.rs",
            "fn f() { use crate::network::Thing; let _ = Thing; }",
        );
        assert_eq!(
            edges_of(&out, "imports"),
            vec![vec![
                "rust:crate::a".to_string(),
                "rust:crate::network".to_string()
            ]]
        );
    }

    #[test]
    fn a_self_import_is_not_recorded() {
        let out = run("src/a.rs", "use crate::a::Thing;");
        assert!(edges_of(&out, "imports").is_empty());
    }

    #[test]
    fn a_super_import_resolves_against_the_enclosing_module() {
        // ~40% of this repo's intra-crate `use` statements are `super::`.
        // Dropping them understates fan-in and hides import cycles.
        let out = run("src/syntax/rust/signatures.rs", "use super::walk::helper;");
        assert_eq!(
            edges_of(&out, "imports"),
            vec![vec![
                "rust:crate::syntax::rust::signatures".to_string(),
                "rust:crate::syntax::rust::walk".to_string()
            ]]
        );
    }

    #[test]
    fn a_super_import_of_a_bare_item_targets_the_parent_module() {
        let out = run("src/syntax/rust/signatures.rs", "use super::Thing;");
        assert_eq!(edges_of(&out, "imports")[0][1], "rust:crate::syntax::rust");
    }

    #[test]
    fn a_doubled_super_climbs_two_levels() {
        let out = run(
            "src/syntax/rust/signatures.rs",
            "use super::super::facts::F;",
        );
        assert_eq!(edges_of(&out, "imports")[0][1], "rust:crate::syntax::facts");
    }

    #[test]
    fn a_super_glob_targets_the_parent_module() {
        let out = run("src/syntax/rust/signatures.rs", "use super::*;");
        assert_eq!(edges_of(&out, "imports")[0][1], "rust:crate::syntax::rust");
    }

    #[test]
    fn a_test_modules_super_glob_is_a_self_import_not_a_parent_edge() {
        // `#[cfg(test)] mod tests { use super::*; }` is the single most common
        // use statement in Rust. Resolving it against the file rather than the
        // inline module would invent an edge to the file's parent.
        let out = run("src/a.rs", "#[cfg(test)]\nmod tests { use super::*; }");
        assert!(
            edges_of(&out, "imports").is_empty(),
            "expected no edge, got {:?}",
            edges_of(&out, "imports")
        );
    }

    #[test]
    fn a_use_inside_a_cfg_test_module_is_not_a_production_import() {
        // Test-only imports must not feed `warn-import-cycle`: a test module
        // importing a sibling that imports this file is not a production
        // cycle. They are kept as `test_imports` so `tested_by` resolution
        // can still see what a test brings into scope.
        let out = run(
            "src/hook/mod.rs",
            "use crate::rules_file;\n#[cfg(test)]\nmod tests {\n use crate::hook_facts::Thing;\n fn t() { use crate::audit::run; }\n}",
        );
        assert_eq!(
            edges_of(&out, "imports"),
            vec![vec![
                "rust:crate::hook".to_string(),
                "rust:crate::rules_file".to_string()
            ]],
        );
        assert_eq!(
            edges_of(&out, "test_imports"),
            vec![
                vec![
                    "rust:crate::hook".to_string(),
                    "rust:crate::audit".to_string()
                ],
                vec![
                    "rust:crate::hook".to_string(),
                    "rust:crate::hook_facts".to_string()
                ],
            ],
        );
    }

    #[test]
    fn a_cfg_test_gated_use_item_is_not_a_production_import() {
        let out = run("src/a.rs", "#[cfg(test)]\nuse crate::fixtures::Thing;");
        assert!(edges_of(&out, "imports").is_empty());
        assert_eq!(edges_of(&out, "test_imports").len(), 1);
    }

    #[test]
    fn a_self_import_resolves_to_the_current_module() {
        let out = run("src/syntax/rust/signatures.rs", "use self::inner::Thing;");
        assert_eq!(
            edges_of(&out, "imports")[0][1],
            "rust:crate::syntax::rust::signatures::inner"
        );
    }

    #[test]
    fn a_super_import_that_would_climb_above_the_crate_root_is_ignored() {
        let out = run("src/a.rs", "use super::super::super::Thing;");
        assert!(edges_of(&out, "imports").is_empty());
    }

    #[test]
    fn external_crate_imports_are_not_recorded() {
        // Only intra-crate edges matter for cycle detection.
        let out = run("src/a.rs", "use serde::Serialize;");
        assert!(edges_of(&out, "imports").is_empty());
    }

    #[test]
    fn a_sibling_dependency_alias_resolves_to_the_siblings_unit() {
        let unit = UnitContext {
            id: "rust:app".to_string(),
            module_base: "crates/app/src/lib".to_string(),
            siblings: BTreeMap::from([("core".to_string(), "rust:core-lib".to_string())]),
            ts: TsConfig::default(),
            files: Vec::new(),
            lua_files: Vec::new(),
            cue_files: Vec::new(),
            test_target: false,
        };
        let out = extract_rust(
            "crates/app/src/a.rs",
            "use core::network::Thing;",
            DEFAULT_WATCHLIST,
            &unit,
        );
        assert_eq!(
            edges_of(&out, "imports"),
            vec![vec![
                "rust:app::a".to_string(),
                "rust:core-lib::network".to_string()
            ]]
        );
    }

    // ─── cfg gating ─────────────────────────────────────────────────

    #[test]
    fn a_cfg_test_gate_marks_a_test_function() {
        let out = run("src/a.rs", "#[cfg(test)]\nfn t() { fire(); }");
        assert!(edges_of(&out, "defines_fn").is_empty());
        assert_eq!(edges_of(&out, "tested_by")[0][0], "fire");
    }

    #[test]
    fn a_cfg_all_gate_naming_test_marks_a_test_function() {
        let out = run("src/a.rs", "#[cfg(all(test, unix))]\nfn t() { fire(); }");
        assert_eq!(edges_of(&out, "tested_by")[0][0], "fire");
    }

    #[test]
    fn a_negated_test_gate_is_production_code() {
        // `#[cfg(not(test))]` is the idiomatic way to mark production-only
        // code. Reading it as a test marker removed the function from
        // `defines_fn` and turned its calls into coverage edges.
        let out = run(
            "src/a.rs",
            "#[cfg(not(test))]\nfn prod() { g().expect(\"m\"); }",
        );
        assert_eq!(edges_of(&out, "defines_fn")[0][1], "rust:crate::a::prod");
        assert!(
            edges_of(&out, "tested_by").is_empty(),
            "production-only code provides no coverage"
        );
    }

    #[test]
    fn a_negated_test_gate_nested_in_all_is_still_production_code() {
        let out = run(
            "src/a.rs",
            "#[cfg(all(not(test), unix))]\nfn prod() { g().expect(\"m\"); }",
        );
        assert_eq!(edges_of(&out, "defines_fn").len(), 1);
        assert!(edges_of(&out, "tested_by").is_empty());
    }

    #[test]
    fn a_feature_whose_name_contains_test_is_not_a_test_gate() {
        let out = run(
            "src/a.rs",
            "#[cfg(feature = \"test-utils\")]\nfn helper() { g().expect(\"m\"); }",
        );
        assert_eq!(edges_of(&out, "defines_fn").len(), 1);
        assert!(edges_of(&out, "tested_by").is_empty());
    }

    #[test]
    fn a_feature_gate_beside_a_real_test_gate_still_marks_a_test() {
        let out = run(
            "src/a.rs",
            "#[cfg(all(feature = \"x\", test))]\nfn t() { fire(); }",
        );
        assert_eq!(edges_of(&out, "tested_by")[0][0], "fire");
    }

    // ─── tested_by ──────────────────────────────────────────────────

    #[test]
    fn a_test_function_calling_a_function_covers_it() {
        let src = "#[test]\nfn t_fire() { fire(); }";
        let out = run("tests/net.rs", src);
        let e = edges_of(&out, "tested_by");
        assert_eq!(e.len(), 1);
        assert_eq!(e[0][0], "fire");
        assert_eq!(edges_of(&out, "defines_test").len(), 1);
    }

    #[test]
    fn a_test_with_no_calls_still_has_an_independent_identity() {
        let out = run("tests/net.rs", "#[test]\nfn exists() { assert!(true); }");
        assert_eq!(
            edges_of(&out, "defines_test")[0][1],
            "rust:crate::net::exists"
        );
    }

    #[test]
    fn production_functions_emit_raw_calls_for_whole_graph_resolution() {
        let out = run("src/net.rs", "fn entry() { helper(); } fn helper() {}");
        assert_eq!(edges_of(&out, "calls")[0][1], "helper");
    }

    #[test]
    fn inherent_methods_and_receiver_calls_keep_method_evidence() {
        let out = run(
            "src/state.rs",
            "struct State; impl State { fn apply(&mut self) {} } fn use_it(state: &mut State) { state.apply(); }",
        );
        assert_eq!(edges_of(&out, "defines_method").len(), 1);
        // The parameter's declared type makes the receiver known.
        assert!(
            edges_of(&out, "calls")
                .iter()
                .any(|args| args[1] == "@method:State:apply")
        );
    }

    #[test]
    fn self_method_call_carries_enclosing_impl_type() {
        let out = run(
            "src/foo.rs",
            "struct Foo; impl Foo { fn baz(&self) {} fn call_it(&self) { self.baz(); } }",
        );
        assert!(
            edges_of(&out, "calls")
                .iter()
                .any(|args| args[1] == "@method:Foo:baz"),
            "self.baz() inside impl Foo should produce @method:Foo:baz, got: {:?}",
            edges_of(&out, "calls")
        );
    }

    #[test]
    fn self_method_call_in_generic_impl_strips_type_args() {
        let out = run(
            "src/vec.rs",
            "struct Vec<T> { items: Box<[T]> } impl<T> Vec<T> { fn push(&mut self, v: T) {} fn grow(&mut self) { self.push(self.items[0]); } }",
        );
        assert!(
            edges_of(&out, "calls")
                .iter()
                .any(|args| args[1] == "@method:Vec:push"),
            "self.push() inside impl<T> Vec<T> should produce @method:Vec:push, got: {:?}",
            edges_of(&out, "calls")
        );
    }

    #[test]
    fn self_assoc_fn_call_carries_enclosing_impl_type() {
        let out = run(
            "src/foo.rs",
            "struct Foo; impl Foo { fn new() -> Self { Foo } fn make(&self) -> Self { Self::new() } }",
        );
        assert!(
            edges_of(&out, "calls")
                .iter()
                .any(|args| args[1] == "@method:Foo:new"),
            "Self::new() inside impl Foo should produce @method:Foo:new, got: {:?}",
            edges_of(&out, "calls")
        );
    }

    // ─── adversarial self-receiver resolution (T4) ────────────────

    #[test]
    fn t4_a_same_impl_self_call_emits_typed_hint() {
        // Case A: `self.b()` inside `impl Foo` must produce `@method:Foo:b`,
        // the receiver evidence that lets derive resolve to Foo::b.
        let out = run(
            "src/foo.rs",
            "struct Foo; impl Foo { fn a(&self) { self.b(); } fn b(&self) {} }",
        );
        let calls = edges_of(&out, "calls");
        assert!(
            calls.iter().any(|args| args[1] == "@method:Foo:b"),
            "Case A: self.b() in impl Foo should emit @method:Foo:b, got: {:?}",
            calls
        );
    }

    #[test]
    fn t4_b_same_leaf_on_two_types_keeps_typed_hint_per_impl() {
        // Case B: Foo and Bar both define `b`. A call `self.b()` inside
        // `impl Foo` must carry `@method:Foo:b`, NOT `@method:Bar:b`.
        // The extractor cannot know which type wins; it only records the
        // enclosing impl as receiver evidence.
        let src = "
            struct Foo; struct Bar;
            impl Foo { fn a(&self) { self.b(); } fn b(&self) {} }
            impl Bar { fn b(&self) {} }
        ";
        let out = run("src/foo.rs", src);
        let calls = edges_of(&out, "calls");
        assert!(
            calls.iter().any(|args| args[1] == "@method:Foo:b"),
            "Case B: self.b() in impl Foo should emit @method:Foo:b, got: {:?}",
            calls
        );
        assert!(
            !calls.iter().any(|args| args[1] == "@method:Bar:b"),
            "Case B: self.b() in impl Foo must NOT emit @method:Bar:b, got: {:?}",
            calls
        );
    }

    #[test]
    fn t4_c_generic_impl_self_call_strips_type_args_in_hint() {
        // Case C: `self.b()` inside `impl<T> Foo<T>` must produce
        // `@method:Foo:b` (generics stripped), so derive can match a
        // candidate whose module last segment is `Foo`.
        let out = run(
            "src/foo.rs",
            "struct Foo<T>(T); impl<T> Foo<T> { fn a(&self) { self.b(); } fn b(&self) {} }",
        );
        let calls = edges_of(&out, "calls");
        assert!(
            calls.iter().any(|args| args[1] == "@method:Foo:b"),
            "Case C: self.b() in impl<T> Foo<T> should emit @method:Foo:b, got: {:?}",
            calls
        );
        assert!(
            !calls.iter().any(|args| args[1] == "@method:Foo<T>:b"),
            "Case C: hint must not retain generic args, got: {:?}",
            calls
        );
    }

    #[test]
    fn t4_d_self_assoc_fn_call_emits_typed_hint() {
        // Case D: `Self::b()` inside `impl Foo` must produce
        // `@method:Foo:b`.
        let out = run(
            "src/foo.rs",
            "struct Foo; impl Foo { fn a(&self) { Self::b(); } fn b() {} }",
        );
        let calls = edges_of(&out, "calls");
        assert!(
            calls.iter().any(|args| args[1] == "@method:Foo:b"),
            "Case D: Self::b() in impl Foo should emit @method:Foo:b, got: {:?}",
            calls
        );
    }

    #[test]
    fn t4_e_unknown_receiver_emits_bare_hint_no_guessing() {
        // Case E: a method call on an unknown receiver (not `self`, no
        // inferred type) must emit a BARE `@method:b` hint with no type,
        // so derive cannot guess a type by name alone.
        let out = run(
            "src/foo.rs",
            "struct Foo; impl Foo { fn a(&self) { let x = unknown(); x.b(); } }",
        );
        let calls = edges_of(&out, "calls");
        assert!(
            calls.iter().any(|args| args[1] == "@method:b"),
            "Case E: unknown receiver should emit bare @method:b, got: {:?}",
            calls
        );
        // No typed hint should be invented for an unknown receiver.
        assert!(
            !calls.iter().any(|args| args[1].starts_with("@method:Foo:b")
                || args[1].starts_with("@method:unknown")),
            "Case E: must not invent a type for unknown receiver, got: {:?}",
            calls
        );
    }

    #[test]
    fn t4_f_collision_across_unrelated_types_keeps_bare_hint() {
        // Case F: `.contains`-style collision — a call on a receiver whose
        // type is not known at extract time must NOT be attributed to any
        // specific type by name alone. Two unrelated types both define
        // `contains`; the call on an opaque receiver stays bare.
        let src = "
            struct Bag { items: Vec<u32> }
            struct StrWrap { s: String }
            impl Bag { fn contains(&self, n: u32) -> bool { false } }
            impl StrWrap { fn contains(&self, c: char) -> bool { false } }
            fn checker(bag: Bag) -> bool {
                let s = get_str();
                s.contains('x')
            }
            fn get_str() -> String { String::new() }
        ";
        let out = run("src/bag.rs", src);
        let calls = edges_of(&out, "calls");
        // The receiver `s` has no inferred type here, so the hint is bare.
        assert!(
            calls.iter().any(|args| args[1] == "@method:contains"),
            "Case F: opaque receiver should emit bare @method:contains, got: {:?}",
            calls
        );
        assert!(
            !calls
                .iter()
                .any(|args| args[1] == "@method:Bag:contains"
                    || args[1] == "@method:StrWrap:contains"),
            "Case F: must not attribute call to Bag or StrWrap by name, got: {:?}",
            calls
        );
    }

    #[test]
    fn t4_f1_qualified_impl_path_self_call_emits_last_segment_hint() {
        // F1: `impl<T> a::Foo<T>` — the extractor reads the impl type node
        // text, which is `a::Foo<T>`. After strip_generic_args the hint
        // is `@method:a::Foo:baz`. This is the raw extract output; derive
        // must handle the qualified receiver. We assert the hint shape
        // that extract actually emits so the derive test can falsify
        // whether it resolves.
        let out = run(
            "src/a.rs",
            "mod a { pub struct Foo<T>(T); } impl<T> a::Foo<T> { fn baz(&self) {} fn bar(&self) { self.baz(); } }",
        );
        let calls = edges_of(&out, "calls");
        // The impl type node text is `a::Foo<T>`; strip_generic_args
        // yields `a::Foo`. So the hint is `@method:a::Foo:baz`.
        assert!(
            calls.iter().any(|args| args[1] == "@method:a::Foo:baz"),
            "F1: self.baz() in impl<T> a::Foo<T> should emit @method:a::Foo:baz, got: {:?}",
            calls
        );
    }

    #[test]
    fn t4_f2_bracket_aware_impl_type_with_path_in_generic_args() {
        // F2: `impl Foo<std::vec::Vec<T>>` — the impl type node text is
        // `Foo<std::vec::Vec<T>>`. strip_generic_args (find '<') yields
        // `Foo`. So the hint is `@method:Foo:baz`. The concern in F2 is
        // whether *derive's* rsplit is bracket-aware; here we verify the
        // extract side produces a clean `Foo` receiver.
        let out = run(
            "src/foo.rs",
            "struct Foo<C> { col: C } impl<T> Foo<std::vec::Vec<T>> { fn baz(&self) {} fn bar(&self) { self.baz(); } }",
        );
        let calls = edges_of(&out, "calls");
        assert!(
            calls.iter().any(|args| args[1] == "@method:Foo:baz"),
            "F2: self.baz() in impl Foo<std::vec::Vec<T>> should emit @method:Foo:baz, got: {:?}",
            calls
        );
    }

    #[test]
    fn t4_f3_deref_autoderef_self_call_emits_wrapper_hint() {
        // F3: `impl Wrapper` with `Deref<Target=Inner>`, `self.foo()` from
        // `Wrapper::bar`. The extractor sees the enclosing impl type as
        // `Wrapper`, so it emits `@method:Wrapper:foo`. This is the
        // extract-side truth: the hint is `Wrapper`, NOT `Inner`. Whether
        // derive can still reach `Inner::foo` is a derive-side question
        // (and the review finding predicts it now blocks that). We assert
        // the hint shape here so the derive test can check the
        // consequence.
        let src = "
            struct Inner; impl Inner { fn foo(&self) {} }
            struct Wrapper { inner: Inner }
            impl std::ops::Deref for Wrapper {
                type Target = Inner;
                fn deref(&self) -> &Inner { &self.inner }
            }
            impl Wrapper { fn bar(&self) { self.foo(); } }
        ";
        let out = run("src/wrap.rs", src);
        let calls = edges_of(&out, "calls");
        assert!(
            calls.iter().any(|args| args[1] == "@method:Wrapper:foo"),
            "F3: self.foo() in impl Wrapper should emit @method:Wrapper:foo, got: {:?}",
            calls
        );
        // The extractor must NOT magically emit Inner — it has no Deref
        // knowledge.
        assert!(
            !calls.iter().any(|args| args[1] == "@method:Inner:foo"),
            "F3: extractor must not invent Inner via Deref, got: {:?}",
            calls
        );
    }

    #[test]
    fn t4_f4_self_assoc_fn_with_same_leaf_as_method_emits_typed_hint() {
        // F4: `Self::dup()` where the same type has both `fn dup() -> Foo`
        // (assoc fn) and `fn dup(&self)` (method). The extractor emits
        // `@method:Foo:dup` for `Self::dup()` — it does not distinguish
        // assoc-fn from method at the hint level. Whether derive can
        // resolve correctly is the derive-side question. We assert the
        // hint shape here.
        let out = run(
            "src/foo.rs",
            "struct Foo; impl Foo { fn dup() -> Foo { Foo } fn dup(&self) {} fn make(&self) -> Foo { Self::dup() } }",
        );
        let calls = edges_of(&out, "calls");
        assert!(
            calls.iter().any(|args| args[1] == "@method:Foo:dup"),
            "F4: Self::dup() in impl Foo should emit @method:Foo:dup, got: {:?}",
            calls
        );
    }

    #[test]
    fn a_test_call_inside_an_assertion_macro_is_coverage_evidence() {
        let out = run(
            "tests/net.rs",
            r#"#[test]
fn t_fire() { assert_eq!(fire(1), 2, "fake_call() is prose"); }"#,
        );
        let tested = edges_of(&out, "tested_by");
        assert!(tested.iter().any(|args| args[0] == "fire"));
        assert!(!tested.iter().any(|args| args[0] == "fake_call"));
    }

    #[test]
    fn turbofish_calls_keep_the_same_targets_inside_and_outside_assertions() {
        for body in [
            "checked::<u8>(1); x.read::<u8>(); Bar::make::<u8>();",
            r#"assert_eq!(checked::<u8>(1), x.read::<u8>(), "fake::<u8>()");
               assert!(Bar::make::<u8>());"#,
        ] {
            let source = format!("#[test] fn direct() {{ {body} }}");
            let out = run("tests/public.rs", &source);
            let tested = edges_of(&out, "tested_by");
            for want in ["checked", "@method:read", "@method:Bar:make"] {
                assert!(
                    tested.iter().any(|args| args[0] == want),
                    "{body}: {tested:?}"
                );
            }
            for wrong in ["read", "make", "fake", "u8"] {
                assert!(
                    !tested.iter().any(|args| args[0] == wrong),
                    "{body}: {tested:?}"
                );
            }
        }
    }

    #[test]
    fn imported_calls_keep_their_origin_in_tests() {
        let out = run(
            "tests/public.rs",
            "use std::hint::black_box; use crate::api::check as verify;
             #[test] fn direct() { assert!(verify(black_box(true))); black_box(false); }",
        );
        let tested = edges_of(&out, "tested_by");
        for want in ["@extern:std::hint:black_box", "@path:rust:crate::api:check"] {
            assert!(tested.iter().any(|args| args[0] == want), "{tested:?}");
        }
        assert!(!tested.iter().any(|args| args[0] == "black_box"));
    }

    #[test]
    fn a_test_can_import_a_private_binding_from_its_parent() {
        let out = run(
            "src/fixtures.rs",
            "use super::api::extract;
             #[cfg(test)] mod tests {
                 use super::extract;
                 #[test] fn direct() { extract(); }
             }",
        );
        let tested = edges_of(&out, "tested_by");
        assert_eq!(tested[0][0], "@path:rust:crate::api:extract");
    }

    #[test]
    fn a_callable_value_is_not_a_call_to_the_import_it_shadows() {
        let out = run(
            "src/lib.rs",
            "use crate::api::risk as verify;
             fn parameter(verify: fn()) { verify(); }
             fn closure() { let _f = |verify: fn()| verify(); }
             fn local() { let verify = || true; verify(); assert!(verify()); }
             fn pattern(pair: (fn(), u8)) { let (verify, _) = pair; verify(); }
             fn direct() { verify(); }",
        );
        assert_eq!(
            edges_of(&out, "calls"),
            vec![vec!["rust:crate::direct", "@path:rust:crate::api:risk"]]
        );
    }

    #[test]
    fn local_items_and_destructured_callbacks_shadow_named_imports() {
        let out = run(
            "src/lib.rs",
            "use crate::api::check as verify;
             struct Callbacks { verify: fn() }
             fn parameter((verify, _): (fn(), u8)) { verify(); }
             fn shorthand(c: Callbacks) { let Callbacks { verify } = c; verify(); }
             fn item() { verify(); fn verify() {} }
             fn direct() { verify(); }",
        );
        assert_eq!(
            edges_of(&out, "calls"),
            vec![vec!["rust:crate::direct", "@path:rust:crate::api:check"]]
        );
    }

    #[test]
    fn calling_an_import_in_a_match_guard_does_not_bind_its_name() {
        let out = run(
            "src/lib.rs",
            "use crate::api::check as verify;
             fn dispatch(v: Option<u8>) -> bool {
                 match v { Some(x) if verify(x) => true, _ => false }
             }",
        );
        assert_eq!(callees(&out), ["@path:rust:crate::api:check"]);
    }

    #[test]
    fn imports_remain_visible_before_and_outside_local_bindings() {
        let out = run(
            "src/lib.rs",
            "use crate::api::choose;
             fn initializer() { let choose = choose(); choose(); }
             fn conditional() { if let Some(choose) = choose() { choose(); } }
             fn alternative(x: Option<fn()>) {
                 if let Some(choose) = x { choose(); } else { choose(); }
             }
             fn iteration() { for choose in choose() { choose(); } }
             fn block() { { let choose = || {}; choose(); } choose(); }",
        );
        let calls = edges_of(&out, "calls");
        for caller in [
            "initializer",
            "conditional",
            "alternative",
            "iteration",
            "block",
        ] {
            assert!(
                calls
                    .iter()
                    .any(|args| args[0] == format!("rust:crate::{caller}")
                        && args[1] == "@path:rust:crate::api:choose"),
                "{caller}: {calls:?}"
            );
        }
    }

    #[test]
    fn a_non_test_function_does_not_create_coverage() {
        let out = run("src/a.rs", "fn helper() { fire(); }");
        assert!(edges_of(&out, "tested_by").is_empty());
    }

    #[test]
    fn an_attribute_that_merely_mentions_tests_is_not_a_test_attribute() {
        // `#[tool(description = "...which tests cover...")]` in server.rs was
        // read as `#[test]` by a substring match. The function then vanished
        // from `defines_fn` and — far worse — every call in its body became a
        // `tested_by` edge, silently inflating coverage.
        let src =
            "#[tool(description = \"which tests cover a function\")]\nfn handler() { helper(); }";
        let out = run("src/a.rs", src);
        assert!(
            edges_of(&out, "tested_by").is_empty(),
            "must not emit coverage: {:?}",
            edges_of(&out, "tested_by")
        );
        assert_eq!(
            edges_of(&out, "defines_fn")[0][1],
            "rust:crate::a::handler",
            "must still be a defined function"
        );
    }

    #[test]
    fn a_doc_comment_mentioning_tests_is_not_a_test_attribute() {
        let src = "#[doc = \"run the tests first\"]\nfn helper() { inner(); }";
        let out = run("src/a.rs", src);
        assert!(edges_of(&out, "tested_by").is_empty());
        assert_eq!(edges_of(&out, "defines_fn").len(), 1);
    }

    #[test]
    fn inner_cfg_test_at_file_root_reclassifies_helpers_and_keeps_test_entry() {
        let out = run(
            "src/a.rs",
            "#![cfg(test)]\nfn helper() { fire(); }\n#[test] fn actual() { helper(); }",
        );
        let helper = "rust:crate::a::helper";
        let actual = "rust:crate::a::actual";
        assert!(
            edges_of(&out, "rust_test_helper")
                .iter()
                .any(|row| row.iter().map(String::as_str).eq([helper]))
        );
        assert!(
            !edges_of(&out, "defines_fn")
                .iter()
                .any(|row| row.get(1).is_some_and(|id| id == helper))
        );
        assert!(
            edges_of(&out, "defines_test")
                .iter()
                .any(|row| row.get(1).is_some_and(|id| id == actual))
        );
    }

    #[test]
    fn inner_cfg_test_inline_module_keeps_production_sibling() {
        let out = run(
            "src/a.rs",
            "fn production() {}\nmod tests { #![cfg(test)] fn helper() { fire(); } #[test] fn actual() { helper(); } }",
        );
        assert!(edges_of(&out, "defines_fn").iter().any(|row| {
            row.get(1)
                .is_some_and(|id| id == "rust:crate::a::production")
        }));
        assert!(edges_of(&out, "rust_test_helper").iter().any(|row| {
            row.first()
                .is_some_and(|id| id == "rust:crate::a::tests::helper")
        }));
        assert!(!edges_of(&out, "defines_fn").iter().any(|row| {
            row.get(1)
                .is_some_and(|id| id == "rust:crate::a::tests::helper")
        }));
        assert!(edges_of(&out, "defines_test").iter().any(|row| {
            row.get(1)
                .is_some_and(|id| id == "rust:crate::a::tests::actual")
        }));
    }

    #[test]
    fn mixed_inner_cfg_does_not_assume_test_only() {
        let out = run(
            "src/a.rs",
            "#![cfg(any(test, feature = \"diagnostics\"))]\nfn helper() {}",
        );
        assert!(
            edges_of(&out, "defines_fn")
                .iter()
                .any(|row| row.get(1).is_some_and(|id| id == "rust:crate::a::helper"))
        );
        assert!(edges_of(&out, "rust_test_helper").is_empty());
    }

    #[test]
    fn a_cfg_test_module_function_counts_as_a_test() {
        let src = "#[cfg(test)]\nmod tests {\n #[test]\n fn t() { fire(); }\n}";
        let out = run("src/a.rs", src);
        assert!(!edges_of(&out, "tested_by").is_empty());
    }

    #[test]
    fn a_tokio_test_counts_as_a_test() {
        let src = "#[tokio::test]\nasync fn t() { fire(); }";
        let out = run("tests/a.rs", src);
        assert!(!edges_of(&out, "tested_by").is_empty());
    }

    #[test]
    fn a_helper_inside_a_cfg_test_module_is_test_code_not_a_risky_production_fn() {
        // A plain helper in `#[cfg(test)] mod tests` only runs under test. It
        // must not be a `defines_fn` / `calls_api` subject (which would make
        // `warn-untested-risky-call` flag fixture code), but its callees are
        // direct test evidence.
        let src = "#[cfg(test)]\nmod tests {\n fn write() { fire().unwrap(); }\n}";
        let out = run("src/a.rs", src);
        assert!(edges_of(&out, "defines_fn").is_empty(), "{:?}", out.edges);
        assert!(edges_of(&out, "calls_api").is_empty(), "{:?}", out.edges);
        assert!(edges_of(&out, "defines_test").is_empty(), "{:?}", out.edges);
        assert_eq!(
            edges_of(&out, "rust_test_helper"),
            vec![vec!["rust:crate::a::tests::write".to_string()]]
        );
        assert!(
            edges_of(&out, "tested_by")
                .iter()
                .any(|e| e[0] == "fire" && e[1] == "rust:crate::a::tests::write")
        );
    }

    // ─── provenance & failure ───────────────────────────────────────

    #[test]
    fn every_edge_carries_the_source_file_as_provenance() {
        let out = run(
            "src/a.rs",
            "use crate::b::T;\nfn f() { g().expect(\"m\"); }",
        );
        assert!(!out.edges.is_empty());
        assert!(out.edges.iter().all(|e| e.src == "src/a.rs" && !e.d));
    }

    #[test]
    fn the_extractor_never_emits_derived_edges() {
        let out = run("src/a.rs", "fn f() {}");
        assert!(
            out.edges
                .iter()
                .all(|e| e.p != "no_direct_test" && e.p != "in_cycle")
        );
    }

    // ─── scoped-path call hints (C6) ──────────────────────────────

    fn callees(out: &Extracted) -> Vec<String> {
        edges_of(out, "calls")
            .iter()
            .map(|args| args[1].clone())
            .collect()
    }

    #[test]
    fn c6_scoped_type_call_emits_a_typed_hint_not_a_bare_name() {
        let out = run(
            "src/log.rs",
            "struct LogEntry; impl LogEntry { fn new() -> Self { \
             let m = serde_json::Map::new(); let v = Vec::<u8>::new(); \
             let o = OpenOptions::new(); Self::build(); LogEntry } }",
        );
        let calls = callees(&out);
        assert!(
            calls.contains(&"@method:rust:crate::log::serde_json::Map:new".to_string()),
            "{calls:?}"
        );
        assert!(calls.contains(&"@method:Vec:new".to_string()), "{calls:?}");
        assert!(
            calls.contains(&"@method:OpenOptions:new".to_string()),
            "{calls:?}"
        );
        assert!(
            calls.contains(&"@method:LogEntry:build".to_string()),
            "{calls:?}"
        );
        assert!(
            !calls.contains(&"new".to_string()),
            "C6: bare `new`: {calls:?}"
        );
    }

    #[test]
    fn c6_module_path_and_primitive_calls_are_classified() {
        let out = run(
            "src/a.rs",
            "fn f(b: &[u8]) { helpers::build(); crate::m::go(); super::up(); \
             std::fs::write(b); str::from_utf8(b); }",
        );
        let calls = callees(&out);
        assert!(
            calls.contains(&"@path:rust:crate::a::helpers:build".to_string()),
            "{calls:?}"
        );
        assert!(
            calls.contains(&"@path:rust:crate::m:go".to_string()),
            "{calls:?}"
        );
        assert!(
            calls.contains(&"@path:rust:crate:up".to_string()),
            "{calls:?}"
        );
        assert!(
            calls.contains(&"@extern:std::fs:write".to_string()),
            "{calls:?}"
        );
        assert!(
            calls.contains(&"@method:str:from_utf8".to_string()),
            "{calls:?}"
        );
    }

    #[test]
    fn c6_a_module_function_result_is_not_a_receiver_type() {
        // `let x = helpers::build()` says nothing about x's type.
        let out = run("src/a.rs", "fn f() { let x = helpers::build(); x.len(); }");
        let calls = callees(&out);
        assert!(calls.contains(&"@method:len".to_string()), "{calls:?}");
    }

    #[test]
    fn typed_parameters_are_receiver_types() {
        let out = run(
            "src/state.rs",
            "struct State; impl State { fn apply(&mut self) {} } \
             fn use_it(state: &mut State, other: impl Fn()) { state.apply(); other.call(); }",
        );
        let calls = callees(&out);
        assert!(
            calls.contains(&"@method:State:apply".to_string()),
            "{calls:?}"
        );
        assert!(calls.contains(&"@method:call".to_string()), "{calls:?}");
    }

    #[test]
    fn macro_body_calls_carry_method_and_type_hints() {
        let out = run(
            "src/a.rs",
            "struct Foo; impl Foo { fn a(&self) { assert!(self.b()); \
             assert!(x.len() > 0); assert!(Bar::make().ok()); assert!(Self::c()); \
             assert!(helper()); } }",
        );
        let calls = callees(&out);
        for want in [
            "@method:Foo:b",
            "@method:len",
            "@method:Bar:make",
            "@method:ok",
            "@method:Foo:c",
            "helper",
        ] {
            assert!(
                calls.contains(&want.to_string()),
                "missing {want}: {calls:?}"
            );
        }
        assert!(!calls.contains(&"b".to_string()), "{calls:?}");
        assert!(!calls.contains(&"len".to_string()), "{calls:?}");
    }

    #[test]
    fn a_use_alias_is_followed_to_the_path_it_names() {
        let out = run(
            "src/main.rs",
            "use phronesis_mcp::graph::{query as q, store};\n\
             use crate::coverage::hydrate as coverage_hydrate;\n\
             use crate::net::Client as C;\n\
             fn f() { q::query(); coverage_hydrate::facts_for_event(); C::new(); }",
        );
        let calls = callees(&out);
        for want in [
            "@path:rust:crate::phronesis_mcp::graph::query:query",
            "@path:rust:crate::coverage::hydrate:facts_for_event",
            "@method:rust:crate::net::Client:new",
        ] {
            assert!(
                calls.contains(&want.to_string()),
                "missing {want}: {calls:?}"
            );
        }
    }

    #[test]
    fn a_glob_import_reaches_the_parents_bindings_and_child_modules() {
        let out = run(
            "src/a.rs",
            "use crate::context::config;\nuse std::fs;\n\
             #[cfg(test)]\nmod tests {\n    use super::*;\n    \
             fn t() { config::load(); fs::write(); helpers::go(); }\n}\n",
        );
        let calls = edges_of(&out, "tested_by")
            .iter()
            .map(|args| args[0].clone())
            .collect::<Vec<_>>();
        for want in [
            "@path:rust:crate::a::tests::config|rust:crate::context::config:load",
            "@path:rust:crate::a::helpers|rust:crate::a::tests::helpers:go",
        ] {
            assert!(
                calls.contains(&want.to_string()),
                "missing {want}: {calls:?}"
            );
        }
        // The explicit `use std::fs` binding reaches the test through the
        // glob, but the test's own child-module reading remains possible.
        assert!(
            calls
                .iter()
                .any(|c| c.starts_with("@path:rust:crate::a::tests::fs:")),
            "{calls:?}"
        );
    }

    #[test]
    fn pattern_bindings_shadow_a_typed_receiver() {
        let out = run(
            "src/a.rs",
            "struct Foo; fn f(x: Foo, o: Option<u8>) { x.a(); \
             if let Some(x) = o { x.b(); } let g = |x| x.c(); x.d(); }",
        );
        let calls = callees(&out);
        assert!(calls.contains(&"@method:Foo:a".to_string()), "{calls:?}");
        assert!(calls.contains(&"@method:b".to_string()), "{calls:?}");
        assert!(calls.contains(&"@method:c".to_string()), "{calls:?}");
        // The `if let` and closure bindings end with their scopes.
        assert!(calls.contains(&"@method:Foo:d".to_string()), "{calls:?}");
    }

    #[test]
    fn a_reexport_of_a_same_named_child_item_resolves_the_module() {
        // `pub use rebuild::{rebuild};` must not make the `rebuild` prefix
        // resolve through its own binding.
        let out = run(
            "src/sync/mod.rs",
            "mod rebuild;\npub use rebuild::{on_save, rebuild};\n",
        );
        let reexports = edges_of(&out, "reexports");
        assert!(
            reexports.contains(&vec![
                "rust:crate::sync".to_string(),
                "rust:crate::sync::rebuild".to_string(),
                "rebuild".to_string()
            ]),
            "{reexports:?}"
        );
    }

    #[test]
    fn a_dashed_sibling_crate_is_reached_by_its_underscore_name() {
        let mut unit = UnitContext::default();
        unit.siblings
            .insert("phronesis-metrics".into(), "rust:phronesis-metrics".into());
        let out = extract_rust(
            "src/a.rs",
            "fn f() { phronesis_metrics::serve::bind(); }",
            DEFAULT_WATCHLIST,
            &unit,
        );
        let calls = callees(&out);
        assert!(
            calls.contains(&"@path:rust:phronesis-metrics::serve:bind".to_string()),
            "{calls:?}"
        );
    }

    #[test]
    fn glob_reexports_are_recorded_once_without_nesting() {
        let out = run(
            "src/lib.rs",
            "mod agenda;\nmod network;\npub use agenda::*;\npub use network::*;\n",
        );
        let reexports = edges_of(&out, "reexports");
        assert_eq!(
            reexports,
            vec![
                vec![
                    "rust:crate".to_string(),
                    "rust:crate::agenda".to_string(),
                    "*".to_string()
                ],
                vec![
                    "rust:crate".to_string(),
                    "rust:crate::network".to_string(),
                    "*".to_string()
                ],
            ]
        );
    }

    #[test]
    fn an_impl_of_an_imported_type_records_the_type_it_names() {
        let out = run(
            "src/b.rs",
            "use crate::a;\nuse crate::c::Other;\npub struct Config;\n\
             impl Default for Config { fn default() -> Self { Config } }\n\
             impl Other { fn f(&self) {} }\n\
             impl a::Thing { fn g(&self) {} }\n",
        );
        assert_eq!(
            edges_of(&out, "impl_of"),
            vec![
                vec![
                    "rust:crate::b::Other".to_string(),
                    "rust:crate::c::Other".to_string()
                ],
                vec![
                    "rust:crate::b::a::Thing".to_string(),
                    "rust:crate::a::Thing".to_string()
                ],
            ]
        );
    }

    #[test]
    fn a_block_local_use_does_not_leak_to_sibling_functions() {
        let out = run(
            "src/k.rs",
            "fn b() { use crate::store as fs; fs::write(); }\n\
             fn a() { use std::fs; fs::write(); }\n",
        );
        let calls = edges_of(&out, "calls");
        assert!(calls.contains(&vec![
            "rust:crate::k::b".to_string(),
            "@path:rust:crate::store:write".to_string()
        ]));
        assert!(calls.contains(&vec![
            "rust:crate::k::a".to_string(),
            "@extern:fs:write".to_string()
        ]));
    }
}
