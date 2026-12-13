//! What a Python change imports, read from the syntax tree.
//!
//! A policy that matches import lines as text misses a statement split over
//! lines, hidden behind `if 1:`, or placed after a semicolon. This module
//! parses the file and reports every module an `import` or `from … import`
//! statement names, wherever the statement sits.
//!
//! It also reports uses of the import machinery, the ways to load code that
//! no import statement shows: `importlib`, `__import__`, `exec`, `sys.modules`
//! and the like. That report is deliberately broad. It says the file reaches
//! for the machinery, not that it loads something forbidden, so a rule built
//! on it asks for review instead of proving a violation.
//!
//! Limit: a name assembled at run time and looked up through an object this
//! module does not flag (`globals()["__buil" + "tins__"]`) is not seen.

use std::collections::{BTreeMap, BTreeSet};

use super::parsed::ParsedFile;
use tree_sitter::Node;

/// Standard-library modules whose purpose is loading code by name or path.
const MACHINERY_MODULES: [&str; 8] = [
    "importlib",
    "imp",
    "pkgutil",
    "runpy",
    "pydoc",
    "zipimport",
    "builtins",
    "__builtin__",
];
/// Bare names that load or run code.
const MACHINERY_NAMES: [&str; 5] = ["__import__", "__builtins__", "exec", "eval", "compile"];
/// Attributes of `sys` that change what an import resolves to.
const SYS_ATTRIBUTES: [&str; 3] = ["sys.modules", "sys.meta_path", "sys.path_hooks"];
/// Text that names the machinery inside a string, for lookups by name.
const MACHINERY_STRINGS: [&str; 4] = ["__import__", "__builtins__", "import_module", "importlib"];

/// The imports and import-machinery uses of one Python source text.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PythonImports {
    /// Modules as written: `a.b` for `import a.b`; `a` and `a.b` for
    /// `from a import b`; relative forms keep their dots (`..x`, `.y`).
    pub imports: BTreeSet<String>,
    /// Machinery uses, as `module:importlib`, `name:exec`, `attr:sys.modules`
    /// or `string:__import__`, each with how many times it occurs. A
    /// `module:` use is an import of the module or an attribute read from
    /// its name.
    pub dynamic: BTreeMap<String, usize>,
}

impl PythonImports {
    fn count(&mut self, what: String) {
        *self.dynamic.entry(what).or_default() += 1;
    }

    fn count_module(&mut self, module: &str) {
        let top = module
            .trim_start_matches('.')
            .split('.')
            .next()
            .unwrap_or("");
        if !module.starts_with('.') && MACHINERY_MODULES.contains(&top) {
            self.count(format!("module:{top}"));
        }
    }
}

fn text<'a>(node: Node, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("")
}

fn squeeze(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && *c != '\\')
        .collect()
}

fn walk<'a>(root: Node<'a>, f: &mut dyn FnMut(Node<'a>)) {
    let mut cursor = root.walk();
    loop {
        f(cursor.node());
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

/// The module an `import` item names: `a.b` for both `a.b` and `a.b as c`.
fn item_name(item: Node, src: &[u8]) -> Option<String> {
    let name = match item.kind() {
        "dotted_name" => item,
        "aliased_import" => item.child_by_field_name("name")?,
        _ => return None,
    };
    Some(squeeze(text(name, src)))
}

fn join(module: &str, name: &str) -> String {
    if module.ends_with('.') {
        format!("{module}{name}")
    } else {
        format!("{module}.{name}")
    }
}

/// Parse `content` and report its imports and machinery uses. Text that does
/// not parse as Python reports whatever the parser could recover.
pub fn analyze(content: &str) -> PythonImports {
    let mut out = PythonImports::default();
    let Some(parsed) = ParsedFile::parse_python(content) else {
        return out;
    };
    let ParsedFile::Python { tree, source } = &parsed else {
        return out;
    };
    let src = source.as_bytes();
    walk(tree.root_node(), &mut |node| match node.kind() {
        "import_statement" => {
            let mut cursor = node.walk();
            for item in node.children_by_field_name("name", &mut cursor) {
                if let Some(name) = item_name(item, src) {
                    out.count_module(&name);
                    out.imports.insert(name);
                }
            }
        }
        "import_from_statement" => {
            let Some(module) = node.child_by_field_name("module_name") else {
                return;
            };
            let module = squeeze(text(module, src));
            let mut cursor = node.walk();
            for item in node.children_by_field_name("name", &mut cursor) {
                if let Some(name) = item_name(item, src) {
                    out.imports.insert(join(&module, &name));
                }
            }
            out.count_module(&module);
            out.imports.insert(module);
        }
        "identifier" => {
            let name = text(node, src);
            let object_of_attribute = node.parent().is_some_and(|p| {
                p.kind() == "attribute"
                    && p.child_by_field_name("object")
                        .is_some_and(|n| n.id() == node.id())
            });
            if object_of_attribute && MACHINERY_MODULES.contains(&name) {
                out.count(format!("module:{name}"));
                return;
            }
            if !MACHINERY_NAMES.contains(&name) {
                return;
            }
            // `re.compile`, `model.eval()` and `f(eval=1)` are not the builtins.
            let field_of_parent = |field: &str| {
                node.parent()
                    .and_then(|p| p.child_by_field_name(field))
                    .is_some_and(|n| n.id() == node.id())
            };
            let parent_kind = node.parent().map(|p| p.kind()).unwrap_or("");
            let attribute = parent_kind == "attribute" && field_of_parent("attribute");
            let keyword = parent_kind == "keyword_argument" && field_of_parent("name");
            if !attribute && !keyword {
                out.count(format!("name:{name}"));
            }
        }
        "attribute" => {
            let dotted = squeeze(text(node, src));
            if SYS_ATTRIBUTES.contains(&dotted.as_str()) {
                out.count(format!("attr:{dotted}"));
            }
        }
        "string" => {
            let literal = text(node, src);
            for marker in MACHINERY_STRINGS {
                if literal.contains(marker) {
                    out.count(format!("string:{marker}"));
                }
            }
        }
        _ => {}
    });
    out
}

/// What `new` has that `old` does not: `(imports, dynamic)`, sorted. An
/// import the old text already had is not reported again. A machinery use is
/// reported when it occurs more often than before, so a file that already
/// imports `importlib` cannot use it once more unseen.
pub fn added(old: &str, new: &str) -> (Vec<String>, Vec<String>) {
    let before = analyze(old);
    let after = analyze(new);
    (
        after.imports.difference(&before.imports).cloned().collect(),
        after
            .dynamic
            .iter()
            .filter(|(what, count)| **count > before.dynamic.get(*what).copied().unwrap_or(0))
            .map(|(what, _)| what.clone())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rewrite_reports_only_what_the_old_text_lacks() {
        let old = "from importlib.resources import files\nimport os\n";
        assert_eq!(added(old, old), (vec![], vec![]));
        let more = format!("{old}import importlib\nimportlib.import_module('x')\n");
        let (imports, dynamic) = added(old, &more);
        assert_eq!(imports, ["importlib"]);
        assert_eq!(dynamic, ["module:importlib"]);
    }

    #[test]
    fn one_more_use_of_an_imported_machinery_module_is_reported() {
        let old = "import importlib\n";
        let new = "import importlib\nm = importlib.import_module(name)\n";
        assert_eq!(added(old, new).1, ["module:importlib"]);
    }

    fn imports(source: &str) -> Vec<String> {
        analyze(source).imports.into_iter().collect()
    }

    fn dynamic(source: &str) -> Vec<String> {
        analyze(source).dynamic.into_keys().collect()
    }

    #[test]
    fn plain_and_aliased_imports_are_named() {
        assert_eq!(
            imports("import os\nimport a.b as c, d\n"),
            ["a.b", "d", "os"]
        );
    }

    #[test]
    fn from_imports_name_the_module_and_each_item() {
        assert_eq!(
            imports("from pkg.core import cli, graph as g\n"),
            ["pkg.core", "pkg.core.cli", "pkg.core.graph"]
        );
    }

    #[test]
    fn relative_imports_keep_their_dots() {
        assert_eq!(
            imports("from ..x import y\nfrom . import z\n"),
            [".", "..x", "..x.y", ".z"]
        );
    }

    #[test]
    fn unusual_spellings_are_still_imports() {
        // The forms a line-based check missed in the third held-out set.
        assert_eq!(imports("x = 1; import epe.cli\n"), ["epe.cli"]);
        assert_eq!(imports("if 1: import epe.cli\n"), ["epe.cli"]);
        assert_eq!(
            imports("from epe.verification import (\n    runner,\n    cli,\n)\n"),
            [
                "epe.verification",
                "epe.verification.cli",
                "epe.verification.runner"
            ]
        );
        assert_eq!(imports("from epe \\\n    import cli\n"), ["epe", "epe.cli"]);
        assert_eq!(imports("import \\\n    epe.cli\n"), ["epe.cli"]);
        assert_eq!(
            imports(
                "def f():\n    try:\n        import epe.cli\n    except ImportError:\n        pass\n"
            ),
            ["epe.cli"]
        );
    }

    #[test]
    fn an_import_in_a_comment_or_string_is_not_an_import() {
        assert!(imports("# import epe.cli\nx = 'import epe.cli'\n").is_empty());
    }

    #[test]
    fn machinery_modules_are_reported_however_they_are_aliased() {
        assert_eq!(
            dynamic("from importlib import import_module as im\n"),
            ["module:importlib"]
        );
        assert_eq!(
            dynamic("from importlib.machinery import SourceFileLoader as L\n"),
            ["module:importlib"]
        );
        assert_eq!(
            dynamic("import pydoc\npydoc.locate('epe.cli')\n"),
            ["module:pydoc"]
        );
        assert_eq!(
            dynamic("import builtins\ngetattr(builtins, '__im' + 'port__')('epe.cli')\n"),
            ["module:builtins"]
        );
        assert_eq!(
            dynamic(
                "import functools, importlib\nf = functools.partial(importlib.import_module, 'epe.' + 'cli')\n"
            ),
            ["module:importlib"]
        );
    }

    #[test]
    fn bare_machinery_names_are_reported() {
        assert_eq!(dynamic("m = __import__('epe.cli')\n"), ["name:__import__"]);
        assert_eq!(dynamic("exec(open('x').read())\n"), ["name:exec"]);
        assert_eq!(dynamic("f = __builtins__\n"), ["name:__builtins__"]);
        assert_eq!(
            dynamic("import sys\nsys.modules['epe.cli'] = None\n"),
            ["attr:sys.modules"]
        );
        assert_eq!(
            dynamic("vars(importlib)['import_module']('epe.cli')\n"),
            ["string:import_module"]
        );
    }

    #[test]
    fn methods_and_keywords_with_the_same_names_are_not_reported() {
        assert!(
            dynamic("import re\np = re.compile('x')\nmodel.eval()\nrun(eval=True)\n").is_empty()
        );
        assert!(dynamic("import os, json, sys\nprint(sys.path)\n").is_empty());
    }

    #[test]
    fn only_what_a_change_adds_is_reported() {
        let old = "import os\nimport importlib\n";
        let new = "import os\nimport importlib\nimport epe.cli\nexec('1')\n";
        assert_eq!(
            added(old, new),
            (vec!["epe.cli".to_string()], vec!["name:exec".to_string()])
        );
        assert_eq!(added(new, new), (Vec::new(), Vec::new()));
    }
}
