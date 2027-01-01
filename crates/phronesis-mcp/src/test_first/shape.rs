//! What a file says once formatting and comments are set aside, split into
//! source code, individual tests, and the code that supports tests.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::sync::LazyLock;

use phronesis_syntax::parsed::ParsedFile;
use regex::Regex;
use tree_sitter::{Node, Tree};

use crate::coverage::language::language_for_path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Source,
    Test,
    /// Documentation, configuration, generated or vendored code, and any
    /// language Phronesis does not parse.
    Other,
}

/// The part a project-relative path plays.
pub(super) fn role(rel: &str) -> Role {
    let Some(language) = language_for_path(rel) else {
        return Role::Other;
    };
    let mut dirs: Vec<&str> = rel.split('/').collect();
    let name = dirs.pop().unwrap_or(rel);
    let stem = name.split('.').next().unwrap_or(name);
    if dirs
        .iter()
        .any(|dir| dir.starts_with('.') || matches!(*dir, "node_modules" | "vendor" | "target"))
        || matches!(name, "Package.swift" | "build.rs")
    {
        return Role::Other;
    }
    let test = dirs.iter().any(|dir| {
        matches!(
            *dir,
            "tests" | "test" | "__tests__" | "spec" | "benches" | "Tests"
        )
    }) || matches!(stem, "tests" | "test" | "conftest")
        || stem.starts_with("test_")
        || ["_test", "_tests", "_spec"]
            .iter()
            .any(|end| stem.ends_with(end))
        || name.contains(".test.")
        || name.contains(".spec.")
        || (matches!(language.id, "java" | "swift")
            && (stem.ends_with("Test") || stem.ends_with("Tests")));
    if test {
        Role::Test
    } else if language.id == "typescript" && !(language.is_wanted_source)(rel) {
        Role::Other
    } else {
        Role::Source
    }
}

#[derive(Default)]
struct Test {
    shape: String,
}

#[derive(Default)]
pub(super) struct Shape {
    pub(super) source: String,
    /// By the test's own name or title. Same-named tests share an entry.
    tests: BTreeMap<String, Test>,
    /// Imports, helpers and fixtures of the tests.
    support: String,
    /// 1-based lines of test code inside a source file.
    test_lines: Vec<RangeInclusive<usize>>,
}

/// Where a syntax node's text is written.
#[derive(Clone)]
enum Part {
    Source,
    Support,
    Test(String),
}

fn parse(rel: &str, text: &str) -> Option<Tree> {
    let parsed = match language_for_path(rel)?.id {
        "rust" => ParsedFile::parse_rust(text),
        "python" => ParsedFile::parse_python(text),
        "java" => ParsedFile::parse_java(text),
        "swift" => ParsedFile::parse_swift(text),
        "lua" => ParsedFile::parse_lua(text),
        "typescript" => {
            ParsedFile::parse_typescript(text, rel.ends_with(".tsx") || rel.ends_with(".jsx"))
        }
        #[cfg(feature = "go-grammar")]
        "go" => {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&tree_sitter_go::LANGUAGE.into()).ok()?;
            return parser.parse(text, None);
        }
        _ => None,
    }?;
    Some(match parsed {
        ParsedFile::Rust { tree, .. }
        | ParsedFile::Swift { tree, .. }
        | ParsedFile::Python { tree, .. }
        | ParsedFile::TypeScript { tree, .. }
        | ParsedFile::Java { tree, .. }
        | ParsedFile::Lua { tree, .. } => tree,
    })
}

impl Shape {
    pub(super) fn of(rel: &str, text: &str) -> Self {
        let mut shape = Shape::default();
        if text.trim().is_empty() {
            return shape;
        }
        let part = if role(rel) == Role::Test {
            Part::Support
        } else {
            Part::Source
        };
        match parse(rel, text) {
            Some(tree) => shape.visit(tree.root_node(), text, &part),
            None => shape.write(&part, text.trim()),
        }
        shape
    }

    fn write(&mut self, part: &Part, text: &str) {
        let out = match part {
            Part::Source => &mut self.source,
            Part::Support => &mut self.support,
            Part::Test(name) => &mut self.tests.entry(name.clone()).or_default().shape,
        };
        out.push_str(text);
        out.push('\u{1f}');
    }

    fn visit(&mut self, node: Node<'_>, text: &str, part: &Part) {
        if node.child_count() == 0 {
            return self.write(part, &text[node.byte_range()]);
        }
        let mut cursor = node.walk();
        let children: Vec<Node> = node
            .children(&mut cursor)
            .filter(|child| !child.kind().contains("comment"))
            .collect();
        // A file or block of nothing but comments says nothing.
        if children.is_empty() {
            return;
        }
        // The node kinds keep the structure that layout expresses in Python.
        self.write(part, node.kind());
        let gated = children.iter().any(|child| {
            child.kind() == "inner_attribute_item" && is_test_attribute(&text[child.byte_range()])
        });
        let part = &self.enter(gated, node, part);
        let mut end = node.start_byte();
        let mut at = 0;
        while at < children.len() {
            // Rust attributes are siblings that precede their item.
            let mut item = at;
            while item + 1 < children.len() && children[item].kind() == "attribute_item" {
                item += 1;
            }
            let attributes = &children[at..item];
            let gated = attributes
                .iter()
                .any(|a| is_test_attribute(&text[a.byte_range()]));
            let outer = self.enter(gated, children[item], part);
            let inner = match (&outer, test_name(children[item], text, gated)) {
                (Part::Support, Some(name)) => Part::Test(name),
                _ => outer,
            };
            for child in &children[at..=item] {
                // Some grammars leave tokens out of the tree.
                let gap = text.get(end..child.start_byte()).unwrap_or("").trim();
                if !gap.is_empty() && !has_comment(node) {
                    self.write(part, gap);
                }
                end = child.end_byte();
                self.visit(*child, text, &inner);
            }
            at = item + 1;
        }
        self.write(part, ")");
    }

    /// Move from source into test code when `gated`, noting the lines.
    fn enter(&mut self, gated: bool, node: Node<'_>, part: &Part) -> Part {
        if !gated || !matches!(part, Part::Source) {
            return part.clone();
        }
        self.test_lines
            .push(node.start_position().row + 1..=node.end_position().row + 1);
        Part::Support
    }
}

/// Comments are filtered out of the children, so the text they leave between
/// two siblings is not a missing token.
fn has_comment(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|child| child.kind().contains("comment"))
}

fn is_test_attribute(text: &str) -> bool {
    phronesis_graph::mcp_support::is_rust_test_attribute(text)
        || text.contains("rstest")
        || text.contains("test_case")
}

static TITLED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^(?:it|test|specify)(?:\.\w+)*\s*\(\s*(?:'((?:[^'\\]|\\.)+)'|"((?:[^"\\]|\\.)+)"|`([^`$]+)`)"#,
    )
    .expect("static test title pattern")
});

/// The name a runner reports for this node, when it is a test.
fn test_name(node: Node<'_>, text: &str, gated: bool) -> Option<String> {
    let body = &text[node.byte_range()];
    match node.kind() {
        "function_item" if gated => {}
        "function_definition" | "function_declaration" | "method_declaration" => {
            let name = &text[node.child_by_field_name("name")?.byte_range()];
            let annotated = body.trim_start().starts_with('@')
                && body
                    .lines()
                    .take(6)
                    .any(|line| line.contains("@Test") || line.contains("@ParameterizedTest"));
            if !(annotated || name.to_lowercase().starts_with("test")) {
                return None;
            }
        }
        "call_expression" | "function_call" => {
            let title = TITLED.captures(body)?;
            return title
                .iter()
                .skip(1)
                .flatten()
                .next()
                .map(|title| title.as_str().to_string());
        }
        _ => return None,
    }
    node.child_by_field_name("name")
        .map(|name| text[name.byte_range()].to_string())
}

/// The tests of one file that are new or different.
pub(super) struct ChangedTests {
    rel: String,
    /// Empty when the file changed but its tests have no readable names.
    pub(super) names: Vec<String>,
    /// Test code within a source file; `None` when the whole file is tests.
    lines: Option<Vec<RangeInclusive<usize>>>,
}

impl ChangedTests {
    pub(super) fn between(rel: &str, old: &str, new: &str) -> Option<Self> {
        let whole = match role(rel) {
            Role::Other => return None,
            Role::Test => true,
            Role::Source => false,
        };
        let (old, new) = (Shape::of(rel, old), Shape::of(rel, new));
        let mut names: Vec<String> = new
            .tests
            .iter()
            .filter(|(name, test)| {
                old.tests
                    .get(*name)
                    .is_none_or(|before| before.shape != test.shape)
            })
            .map(|(name, _)| name.clone())
            .collect();
        if names.is_empty() {
            if new.support == old.support {
                return None;
            }
            // Only a helper or a table of cases changed: any test may use it.
            names = new.tests.into_keys().collect();
        }
        Some(Self {
            rel: rel.to_string(),
            names,
            lines: (!whole).then_some(new.test_lines),
        })
    }

    /// Does `path`, as a tool printed it, name this file?
    pub(super) fn is_file(&self, path: &str) -> bool {
        let path = path.replace('\\', "/");
        let path = path.trim_start_matches("./");
        let ends = |long: &str, short: &str| {
            long.strip_suffix(short)
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('/'))
        };
        ends(&self.rel, path) || ends(path, &self.rel)
    }

    pub(super) fn covers(&self, line: usize) -> bool {
        self.lines
            .as_ref()
            .is_none_or(|lines| lines.iter().any(|range| range.contains(&line)))
    }
}
