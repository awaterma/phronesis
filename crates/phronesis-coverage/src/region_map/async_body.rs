use super::{all_nodes, function_sites_by_node, parse};
use std::collections::HashMap;
use tree_sitter::Node;

/// Exact opening-brace position for a named async function body. This stays
/// crate-private because it is collector evidence, not a region schema.
#[derive(Clone, Debug)]
pub(crate) struct AsyncFunctionBodySite {
    pub(crate) item_path: String,
    pub(crate) name: String,
    /// One-based start of the signature, before the body brace.
    pub(crate) declaration: (u64, u64),
    /// Only an impl or trait directly containing the function qualifies it.
    pub(crate) receiver: Option<String>,
    pub(crate) trait_name: Option<String>,
    pub(crate) start_line: u64,
    /// LLVM coverage export columns are one-based; tree-sitter columns are 0-based.
    pub(crate) start_column: u64,
}

/// Named async function bodies with exact LLVM-coordinate opening braces.
/// The collector uses the position and name together; a symbol name alone is
/// never sufficient to turn a closure or future constructor into a body hit.
pub(crate) fn extract_async_function_body_sites(
    source: &str,
) -> anyhow::Result<Vec<AsyncFunctionBodySite>> {
    let tree = parse(source)?;
    let visits = all_nodes(tree.root_node(), source);
    let nodes: HashMap<usize, Node<'_>> = visits
        .iter()
        .map(|visit| (visit.node.id(), visit.node))
        .collect();
    let mut out = Vec::new();
    for (id, site, _) in function_sites_by_node(&visits) {
        let Some(node) = nodes.get(&id).copied() else {
            continue;
        };
        if !node
            .children(&mut node.walk())
            .any(super::has_async_modifier)
        {
            continue;
        }
        let Some(body) = node.child_by_field_name("body") else {
            continue;
        };
        let parent = node
            .parent()
            .filter(|list| list.kind() == "declaration_list")
            .and_then(|list| list.parent());
        let field = |name| {
            parent?
                .child_by_field_name(name)?
                .utf8_text(source.as_bytes())
                .ok()
                .map(str::to_owned)
        };
        let (receiver, trait_name) = match parent.map(|item| item.kind()) {
            Some("impl_item") => (field("type"), field("trait")),
            Some("trait_item") => (None, field("name")),
            _ => (None, None),
        };
        let start = body.start_position();
        let name = site.name().to_string();
        out.push(AsyncFunctionBodySite {
            item_path: site.item_path,
            name,
            declaration: (site.start_line, node.start_position().column as u64 + 1),
            receiver,
            trait_name,
            start_line: start.row as u64 + 1,
            start_column: start.column as u64 + 1,
        });
    }
    Ok(out)
}
