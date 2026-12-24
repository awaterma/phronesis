//! Parse-once primitive shared across per-predicate extractors. Each language
//! variant carries the tree-sitter parse tree plus the original source bytes
//! (queries need both).

use std::sync::LazyLock;
use tree_sitter::{Parser, Tree};

static RUST_LANG: LazyLock<tree_sitter::Language> =
    LazyLock::new(|| tree_sitter_rust::LANGUAGE.into());

static SWIFT_LANG: LazyLock<tree_sitter::Language> =
    LazyLock::new(|| tree_sitter_swift::LANGUAGE.into());

static PYTHON_LANG: LazyLock<tree_sitter::Language> =
    LazyLock::new(|| tree_sitter_python::LANGUAGE.into());

static TYPESCRIPT_LANG: LazyLock<tree_sitter::Language> =
    LazyLock::new(|| tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into());

static TSX_LANG: LazyLock<tree_sitter::Language> =
    LazyLock::new(|| tree_sitter_typescript::LANGUAGE_TSX.into());

static JAVA_LANG: LazyLock<tree_sitter::Language> = LazyLock::new(crate::java_grammar::language);

static LUA_LANG: LazyLock<tree_sitter::Language> =
    LazyLock::new(|| tree_sitter_lua::LANGUAGE.into());

/// A parsed source file, tagged by language. Each variant owns the tree-sitter
/// tree and the source text it was parsed from.
pub enum ParsedFile {
    /// Parsed with the Rust grammar.
    Rust { tree: Tree, source: String },
    /// Parsed with the Swift grammar.
    Swift { tree: Tree, source: String },
    /// Parsed with the Python grammar.
    Python { tree: Tree, source: String },
    /// Parsed with the TypeScript or TSX grammar.
    TypeScript { tree: Tree, source: String },
    /// Parsed with the Java grammar.
    Java { tree: Tree, source: String },
    /// Parsed with the Lua grammar.
    Lua { tree: Tree, source: String },
}

impl ParsedFile {
    /// Parses `source` as Rust. Returns `None` if the grammar fails to load or
    /// the parser yields no tree; syntax errors still produce a tree.
    pub fn parse_rust(source: &str) -> Option<Self> {
        let mut parser = Parser::new();
        parser.set_language(&RUST_LANG).ok()?;
        let tree = parser.parse(source, None)?;
        Some(ParsedFile::Rust {
            tree,
            source: source.to_string(),
        })
    }

    pub fn parse_swift(source: &str) -> Option<Self> {
        let mut parser = Parser::new();
        parser.set_language(&SWIFT_LANG).ok()?;
        let tree = parser.parse(source, None)?;
        Some(ParsedFile::Swift {
            tree,
            source: source.to_string(),
        })
    }

    pub fn parse_python(source: &str) -> Option<Self> {
        let mut parser = Parser::new();
        parser.set_language(&PYTHON_LANG).ok()?;
        let tree = parser.parse(source, None)?;
        Some(ParsedFile::Python {
            tree,
            source: source.to_string(),
        })
    }

    /// `tsx: true` selects the TSX grammar (a superset that also parses
    /// plain TypeScript, but kept separate to match upstream's split).
    pub fn parse_typescript(source: &str, tsx: bool) -> Option<Self> {
        let mut parser = Parser::new();
        let lang = if tsx { &TSX_LANG } else { &TYPESCRIPT_LANG };
        parser.set_language(lang).ok()?;
        let tree = parser.parse(source, None)?;
        Some(ParsedFile::TypeScript {
            tree,
            source: source.to_string(),
        })
    }

    pub fn parse_java(source: &str) -> Option<Self> {
        let mut parser = Parser::new();
        parser.set_language(&JAVA_LANG).ok()?;
        let tree = parser.parse(source, None)?;
        Some(ParsedFile::Java {
            tree,
            source: source.to_string(),
        })
    }

    pub fn parse_lua(source: &str) -> Option<Self> {
        let mut parser = Parser::new();
        parser.set_language(&LUA_LANG).ok()?;
        let tree = parser.parse(source, None)?;
        Some(ParsedFile::Lua {
            tree,
            source: source.to_string(),
        })
    }
}
