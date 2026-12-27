//! Derived facts: whole-graph computations the engine cannot express.
//!
//! The engine has no negation-as-failure at the pattern level and no forward
//! chaining, so "no_direct_test" (closed-world negation) and "in_cycle" (transitive
//! closure) are computed here instead (spec §4.5).
//!
//! Both are pure functions of the edge set — no source parsing, no I/O — which
//! is why they can run on *every* save without reparsing the repository.

use super::binary_runs::{BIN_HINT, package_of};
use super::model::Edge;
use std::collections::{BTreeMap, BTreeSet};

/// Per-file resolution breakdown: `(unresolved, ambiguous)` counts keyed by
/// the source-file provenance (`Edge::src`) of the dropped edge.
pub type PerFileResolution = BTreeMap<String, (usize, usize)>;

/// Replace extractor-local bare `tested_by` callees with canonical
/// `defines_fn` identities using only same-module or explicit-import evidence.
/// Unresolved and ambiguous calls are discarded rather than attributed to
/// every definition sharing a leaf name.
///
/// Returns the global `(unresolved, ambiguous)` totals alongside a per-file
/// breakdown keyed by the dropped edge's `src` provenance. The sum of all
/// per-file counts equals the global totals.
pub fn canonicalize_function_edges(base: &mut Vec<Edge>) -> (usize, usize, PerFileResolution) {
    let mut unresolved = 0usize;
    let mut ambiguous = 0usize;
    let mut per_file: PerFileResolution = BTreeMap::new();
    let definitions = base_edges(base, "defines_fn")
        .filter_map(|edge| edge.a.get(1).cloned())
        .collect::<BTreeSet<_>>();
    let definition_files = base_edges(base, "defines_fn").fold(
        BTreeMap::<String, BTreeSet<String>>::new(),
        |mut by_id, edge| {
            if let (Some(file), Some(id)) = (edge.a.first(), edge.a.get(1)) {
                by_id.entry(id.clone()).or_default().insert(file.clone());
            }
            by_id
        },
    );
    let test_helpers = base_edges(base, "rust_test_helper")
        .filter_map(|edge| edge.a.first().cloned())
        .collect::<BTreeSet<_>>();
    let test_entries = base_edges(base, "defines_test")
        .filter_map(|edge| edge.a.get(1).cloned())
        .collect::<BTreeSet<_>>();
    let methods = base_edges(base, "defines_method")
        .filter_map(|edge| edge.a.get(1).cloned())
        .collect::<BTreeSet<_>>();
    let production_files = base_edges(base, "file_type")
        .filter_map(|edge| {
            (edge.a.get(1).map(String::as_str) == Some("production"))
                .then(|| edge.a.first().cloned())
                .flatten()
        })
        .collect::<BTreeSet<_>>();
    let mut production_definitions = base_edges(base, "defines_fn")
        .filter(|edge| {
            edge.a
                .first()
                .is_some_and(|file| production_files.contains(file))
        })
        .filter_map(|edge| edge.a.get(1).cloned())
        .collect::<BTreeSet<_>>();
    if production_files.is_empty() {
        production_definitions = definitions.clone();
    }
    let production_methods = base_edges(base, "defines_method")
        .filter(|edge| {
            production_files.is_empty()
                || edge
                    .a
                    .first()
                    .is_some_and(|file| production_files.contains(file))
        })
        .filter_map(|edge| edge.a.get(1).cloned())
        .collect::<BTreeSet<_>>();
    let call_definitions = definitions
        .iter()
        .cloned()
        .chain(test_helpers.iter().cloned())
        .collect::<BTreeSet<_>>();
    let test_helper_leaves = test_helpers
        .iter()
        .map(|id| id.rsplit("::").next().unwrap_or(id).to_string())
        .collect::<BTreeSet<_>>();
    let direct_test_calls = base_edges(base, "tested_by")
        .filter_map(|edge| {
            Some((
                edge.src.clone(),
                edge.a.get(1)?.clone(),
                edge.a.first()?.clone(),
            ))
        })
        .collect::<BTreeSet<_>>();
    let by_leaf = call_definitions.iter().fold(
        BTreeMap::<String, BTreeSet<String>>::new(),
        |mut map, definition| {
            let leaf = definition.rsplit("::").next().unwrap_or(definition);
            map.entry(leaf.to_string())
                .or_default()
                .insert(definition.clone());
            map
        },
    );
    let production_by_leaf = production_definitions.iter().fold(
        BTreeMap::<String, BTreeSet<String>>::new(),
        |mut map, definition| {
            let leaf = definition.rsplit("::").next().unwrap_or(definition);
            map.entry(leaf.to_string())
                .or_default()
                .insert(definition.clone());
            map
        },
    );
    let method_by_leaf = methods.iter().fold(
        BTreeMap::<String, BTreeSet<String>>::new(),
        |mut map, definition| {
            let leaf = definition.rsplit("::").next().unwrap_or(definition);
            map.entry(leaf.to_string())
                .or_default()
                .insert(definition.clone());
            map
        },
    );
    let production_method_by_leaf = production_methods.iter().fold(
        BTreeMap::<String, BTreeSet<String>>::new(),
        |mut map, definition| {
            let leaf = definition.rsplit("::").next().unwrap_or(definition);
            map.entry(leaf.to_string())
                .or_default()
                .insert(definition.clone());
            map
        },
    );
    // `test_imports` (a `use` under `#[cfg(test)]`) counts for resolving what a
    // test can see, but never for `in_cycle`, which reads `imports` alone.
    let imports = base_edges(base, "imports")
        .chain(base_edges(base, "test_imports"))
        .fold(
            BTreeMap::<String, BTreeSet<String>>::new(),
            |mut map, edge| {
                if let (Some(from), Some(to)) = (edge.a.first(), edge.a.get(1)) {
                    map.entry(from.clone()).or_default().insert(to.clone());
                }
                map
            },
        );
    let reexports = base_edges(base, "reexports").fold(
        BTreeMap::<(String, String), BTreeSet<String>>::new(),
        |mut map, edge| {
            if let (Some(module), Some(target), Some(item)) =
                (edge.a.first(), edge.a.get(1), edge.a.get(2))
            {
                map.entry((module.clone(), item.clone()))
                    .or_default()
                    .insert(target.clone());
            }
            map
        },
    );

    // (package, binary name) -> the binary's `main`, for `@bin:` hints.
    let declared_module_targets = base_edges(base, "rust_module_target")
        .filter_map(|edge| match edge.a.as_slice() {
            [owner, parent, name, target] => Some((
                (owner.clone(), parent.clone(), name.clone()),
                target.clone(),
            )),
            _ => None,
        })
        .fold(
            BTreeMap::<(String, String, String), BTreeSet<String>>::new(),
            |mut map, (key, target)| {
                map.entry(key).or_default().insert(target);
                map
            },
        );
    let modules_by_file = base_edges(base, "declares_module")
        .filter_map(|edge| Some((edge.a.first()?.clone(), edge.a.get(1)?.clone())))
        .fold(
            BTreeMap::<String, BTreeSet<String>>::new(),
            |mut map, (file, module)| {
                map.entry(file).or_default().insert(module);
                map
            },
        );

    let binary_mains = base_edges(base, "cargo_bin")
        .filter_map(|edge| match edge.a.as_slice() {
            [package, name, target] => {
                Some(((package.clone(), name.clone()), format!("{target}::main")))
            }
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();

    let impl_of = base_edges(base, "impl_of").fold(
        BTreeMap::<String, BTreeSet<String>>::new(),
        |mut map, edge| {
            if let (Some(impl_type), Some(ty)) = (edge.a.first(), edge.a.get(1)) {
                map.entry(impl_type.clone()).or_default().insert(ty.clone());
            }
            map
        },
    );
    // The absolute types an `impl` block's identity path can denote: the
    // types `impl_of` records for it, or else the path itself.
    let denotes = |impl_type: &str| -> BTreeSet<String> {
        impl_of
            .get(impl_type)
            .cloned()
            .unwrap_or_else(|| BTreeSet::from([impl_type.to_string()]))
    };

    let pack_symbols = base_edges(base, "pack_declaration")
        .filter_map(|edge| edge.a.get(1).cloned())
        .collect::<BTreeSet<_>>();
    let mut normalized = Vec::with_capacity(base.len());
    for mut edge in base.drain(..) {
        if (edge.a.len() == 2
            && pack_symbols.contains(&edge.a[0])
            && pack_symbols.contains(&edge.a[1]))
            || !matches!(edge.p.as_str(), "tested_by" | "calls")
            || edge.a.len() != 2
        {
            normalized.push(edge);
            continue;
        }
        let (callee_index, caller) = if edge.p == "tested_by" {
            (0, edge.a[1].as_str())
        } else if canonicalizes_calls(&edge.a[0]) {
            (1, edge.a[0].as_str())
        } else {
            normalized.push(edge);
            continue;
        };
        let raw_callee = &edge.a[callee_index];
        let method_hint = raw_callee.strip_prefix("@method:");
        let (receiver_type, callee) = method_hint.map_or((None, raw_callee.as_str()), |hint| {
            hint.rsplit_once(':')
                .map_or((None, hint), |(ty, method)| (Some(ty), method))
        });
        let caller_module = caller.rsplit_once("::").map(|(module, _)| module);
        let exact_test_helper = if test_entries.contains(caller) {
            if let Some((modules, name)) = raw_callee
                .strip_prefix("@path:")
                .and_then(|hint| hint.rsplit_once(':'))
            {
                let mut found = BTreeSet::new();
                for module in modules.split('|').filter(|module| !module.is_empty()) {
                    resolve_in_module(
                        module,
                        name,
                        &test_helpers,
                        &methods,
                        &reexports,
                        0,
                        &mut found,
                    );
                }
                !found.is_empty()
            } else {
                caller_module
                    .is_some_and(|module| test_helpers.contains(&format!("{module}::{callee}")))
            }
        } else {
            false
        };
        if edge.p == "tested_by" && exact_test_helper {
            // Test-to-helper calls are represented by `calls`, which is the
            // edge used for transitive test reach. Keep helpers out of direct
            // production-test attribution, including leaf-name collisions.
            continue;
        }
        if edge.p == "calls"
            && test_entries.contains(caller)
            && method_hint.is_none()
            && let Some(module) = caller_module
        {
            let local_helper = format!("{module}::{callee}");
            if test_helpers.contains(&local_helper) {
                edge.a[callee_index] = local_helper;
                normalized.push(edge);
                continue;
            }
        }
        if edge.p == "tested_by"
            && test_helper_leaves.contains(callee)
            && !production_by_leaf.contains_key(callee)
        {
            continue;
        }
        if edge.p == "calls"
            && !test_helpers.contains(caller)
            && direct_test_calls.contains(&(
                edge.src.clone(),
                caller.to_string(),
                raw_callee.clone(),
            ))
            && !test_helper_leaves.contains(callee)
            && !exact_test_helper
        {
            continue;
        }
        // `@bin:<name>`: a Cargo binary run through
        // `env!("CARGO_BIN_EXE_<name>")`. It names the `main` of a bin target
        // of the caller's own package, and only one that is in the graph.
        if let Some(name) = raw_callee.strip_prefix(BIN_HINT) {
            let pool = if edge.p == "tested_by" {
                &production_definitions
            } else {
                &definitions
            };
            match binary_mains
                .get(&(package_of(caller).to_string(), name.to_string()))
                .filter(|main| pool.contains(*main))
            {
                Some(main) => {
                    edge.a[callee_index] = main.clone();
                    normalized.push(edge);
                }
                None => {
                    unresolved += 1;
                    per_file.entry(edge.src.clone()).or_insert((0, 0)).0 += 1;
                }
            }
            continue;
        }
        // Conflicting named imports have no single target, even if the
        // alias happens to match exactly one definition in the project.
        if raw_callee.starts_with("@ambiguous:") {
            ambiguous += 1;
            per_file.entry(edge.src.clone()).or_insert((0, 0)).1 += 1;
            continue;
        }
        // `@extern:…`: the extractor resolved the written path outside the
        // project (`fs::write` under `use std::fs;`).
        if raw_callee.starts_with("@extern:") {
            unresolved += 1;
            per_file.entry(edge.src.clone()).or_insert((0, 0)).0 += 1;
            continue;
        }
        // `@path:<module>[|<module>…]:name`: a call through a module path,
        // already resolved by the extractor to the absolute modules it can
        // name. Only a free function defined in one of them, or re-exported
        // by one of them with `pub use`, qualifies — never a module that
        // merely ends in the same spelling.
        if let Some((modules, name)) = raw_callee
            .strip_prefix("@path:")
            .and_then(|hint| hint.rsplit_once(':'))
        {
            let pool = if edge.p == "tested_by" {
                if test_entries.contains(caller) {
                    &call_definitions
                } else {
                    &production_definitions
                }
            } else {
                &call_definitions
            };
            let mut found = BTreeSet::new();
            let mut explicit_target = false;
            if edge.p == "calls"
                && let Some(caller_module) = caller_module
            {
                for module in modules.split('|').filter(|module| !module.is_empty()) {
                    let Some(path) = module.strip_prefix(&format!("{caller_module}::")) else {
                        continue;
                    };
                    let mut owner = edge.src.clone();
                    let mut parent = caller_module.to_string();
                    let mut target_file = None;
                    let mut complete = true;
                    for child in path.split("::") {
                        let Some(targets) = declared_module_targets.get(&(
                            owner.clone(),
                            parent.clone(),
                            child.to_string(),
                        )) else {
                            complete = false;
                            break;
                        };
                        explicit_target = true;
                        if targets.len() != 1 {
                            complete = false;
                            break;
                        }
                        let Some(target) = targets.iter().next() else {
                            complete = false;
                            break;
                        };
                        let Some(modules) = modules_by_file.get(target) else {
                            complete = false;
                            break;
                        };
                        if modules.len() != 1 {
                            complete = false;
                            break;
                        }
                        target_file = Some(target.clone());
                        owner = target.clone();
                        if let Some(module_id) = modules.iter().next() {
                            parent = module_id.clone();
                        } else {
                            complete = false;
                            break;
                        }
                    }
                    if complete
                        && let Some(target_file) = target_file
                        && let Some(target_modules) = modules_by_file.get(&target_file)
                        && let Some(target_module) = target_modules.iter().next()
                    {
                        resolve_in_module(
                            target_module,
                            name,
                            pool,
                            &methods,
                            &reexports,
                            0,
                            &mut found,
                        );
                    }
                }
            }
            if !explicit_target {
                for module in modules.split('|').filter(|module| !module.is_empty()) {
                    resolve_in_module(module, name, pool, &methods, &reexports, 0, &mut found);
                }
            }
            if explicit_target
                && found.iter().any(|target| {
                    definition_files
                        .get(target)
                        .is_some_and(|files| files.len() > 1)
                })
            {
                ambiguous += 1;
                per_file.entry(edge.src.clone()).or_insert((0, 0)).1 += 1;
                continue;
            }
            match found.len() {
                1 => {
                    if let Some(target) = found.into_iter().next() {
                        edge.a[callee_index] = target;
                        normalized.push(edge);
                    }
                }
                0 => {
                    unresolved += 1;
                    per_file.entry(edge.src.clone()).or_insert((0, 0)).0 += 1;
                }
                _ => {
                    ambiguous += 1;
                    per_file.entry(edge.src.clone()).or_insert((0, 0)).1 += 1;
                }
            }
            continue;
        }
        let method_call = method_hint.is_some();
        let (eligible, candidates_by_leaf) = if edge.p == "tested_by" && method_call {
            (&production_methods, &production_method_by_leaf)
        } else if method_call {
            (&methods, &method_by_leaf)
        } else if edge.p == "tested_by" {
            (&production_definitions, &production_by_leaf)
        } else {
            (&call_definitions, &by_leaf)
        };
        // The raw callee, not the hint-stripped leaf: `@method:b` must never
        // pass through unchanged because an identity happens to be `b`.
        if eligible.contains(raw_callee.as_str()) {
            normalized.push(edge);
            continue;
        }
        // A method call on a receiver whose type the extractor could not
        // read names only a method leaf. Picking the one visible project
        // method with that leaf is a guess (`.clone()` on a `String` is not
        // `TaggerConfig::clone`), so the call stays unresolved and counted.
        if method_call && receiver_type.is_none() {
            unresolved += 1;
            per_file.entry(edge.src.clone()).or_insert((0, 0)).0 += 1;
            continue;
        }
        // The type whose impl the caller sits in, when the caller is a method.
        // A typed hint naming that type is how `self.f()` / `Self::f()`
        // arrive, and may reach any `impl` block of the same type — the same
        // absolute type, per `impl_of`, not merely the same name.
        let caller_impl = methods
            .contains(caller)
            .then_some(caller_module)
            .flatten()
            .map(strip_generic_args);
        let caller_type = caller_impl.map(last_path_segment);
        let caller_denotes = caller_impl.map(denotes).unwrap_or_default();
        let Some(candidates) = candidates_by_leaf.get(callee) else {
            unresolved += 1;
            per_file.entry(edge.src.clone()).or_insert((0, 0)).0 += 1;
            continue;
        };
        let receiver = receiver_type.map(normalize_receiver);
        // A qualified receiver is a path the extractor resolved (absolute,
        // `|`-separated alternatives) or an impl type as written: it must
        // match the candidate's type path. An unqualified one is compared by
        // its last segment, under the visibility rules below.
        let qualified_receiver = receiver.is_some_and(|r| r.contains("::"));
        let filter_candidates = || {
            candidates
                .iter()
                .filter(|candidate| {
                    let Some((module, _)) = candidate.rsplit_once("::") else {
                        return false;
                    };
                    // A bare (non-method) call is a free function: `helper()`
                    // inside `impl Foo` never means `Foo::helper`.
                    if !method_call && methods.contains(*candidate) {
                        return false;
                    }
                    let method_scope = method_call.then(|| module.rsplit_once("::")).flatten();
                    if receiver.is_some_and(|receiver| {
                        let candidate_type = strip_generic_args(module);
                        if qualified_receiver {
                            !receiver.split('|').any(|alternative| {
                                qualified_type_matches(
                                    candidate_type,
                                    alternative,
                                    &reexports,
                                    &impl_of,
                                    0,
                                )
                            })
                        } else {
                            last_path_segment(candidate_type) != last_path_segment(receiver)
                        }
                    }) {
                        return false;
                    }
                    // A qualified receiver that names the candidate's type
                    // path (`phronesis_rhai::RhaiFactProvider::new()`) is its
                    // own visibility evidence.
                    if qualified_receiver {
                        return true;
                    }
                    let visible_imports = caller_module.into_iter().flat_map(|caller| {
                        imports.iter().filter_map(move |(module, targets)| {
                            (caller == module
                                || caller
                                    .strip_prefix(module)
                                    .is_some_and(|suffix| suffix.starts_with("::")))
                            .then_some(targets)
                        })
                    });
                    caller_module.is_some_and(|caller_module| {
                        caller_module == module
                            || caller_module
                                .strip_prefix(module)
                                .is_some_and(|suffix| suffix.starts_with("::"))
                    }) || visible_imports.into_iter().any(|targets| {
                        targets.contains(module)
                            || targets
                                .iter()
                                .any(|imported| unit_contains(imported, module))
                            || (method_call
                                && targets.iter().any(|imported| {
                                    method_scope.is_some_and(|(parent, ty)| {
                                        imported == parent
                                            || reexports
                                                .get(&(imported.clone(), ty.to_string()))
                                                .is_some_and(|modules| modules.contains(parent))
                                    })
                                }))
                            || targets.iter().any(|imported| {
                                reexports
                                    .get(&(imported.clone(), callee.to_string()))
                                    .is_some_and(|modules| modules.contains(module))
                            })
                    }) || method_scope.is_some_and(|(parent, _)| {
                        // The type is declared in the caller's own module.
                        caller_module.is_some_and(|caller_module| {
                            caller_module == parent
                                || caller_module
                                    .strip_prefix(parent)
                                    .is_some_and(|suffix| suffix.starts_with("::"))
                        })
                    }) || receiver.is_some_and(|receiver| {
                        caller_type == Some(last_path_segment(receiver))
                            && !caller_denotes.is_disjoint(&denotes(strip_generic_args(module)))
                    })
                })
                .collect::<Vec<_>>()
        };
        // No fallback from a qualified path to its last segment: a path that
        // names no project type (`io::Error`) must not become the caller's
        // own same-named `Error`.
        let resolved = filter_candidates();
        // An unqualified typed hint names a type by its last segment, which
        // several modules can share (one `Sensor` per language extractor).
        // When the caller is itself a method of exactly one of the matching
        // types, the hint means that type: Rust resolves an unqualified type
        // name to the enclosing module's own definition. Otherwise the call
        // stays ambiguous.
        let resolved = if resolved.len() > 1 && receiver.is_some() && !qualified_receiver {
            let caller_type = caller_module.map(strip_generic_args);
            let same_type = resolved
                .iter()
                .copied()
                .filter(|candidate| {
                    candidate
                        .rsplit_once("::")
                        .is_some_and(|(module, _)| Some(strip_generic_args(module)) == caller_type)
                })
                .collect::<Vec<_>>();
            if same_type.len() == 1 {
                same_type
            } else {
                resolved
            }
        } else {
            resolved
        };
        if resolved.len() == 1 {
            edge.a[callee_index] = (*resolved[0]).clone();
            normalized.push(edge);
        } else if resolved.is_empty() {
            unresolved += 1;
            per_file.entry(edge.src.clone()).or_insert((0, 0)).0 += 1;
        } else {
            ambiguous += 1;
            per_file.entry(edge.src.clone()).or_insert((0, 0)).1 += 1;
        }
    }
    *base = normalized;
    (unresolved, ambiguous, per_file)
}

/// Strip `<...>` generic arguments from a type name, returning the base name.
/// A receiver type as the resolver compares it: generic arguments dropped,
/// and the leading `crate::`/`self::`/`super::` segments removed, since
/// canonical identities name the unit and module path, never those keywords.
fn normalize_receiver(receiver: &str) -> &str {
    let mut receiver = strip_generic_args(receiver);
    while let Some(rest) = ["crate::", "self::", "super::"]
        .iter()
        .find_map(|prefix| receiver.strip_prefix(prefix))
    {
        receiver = rest;
    }
    receiver
}

fn last_path_segment(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

fn strip_generic_args(ty: &str) -> &str {
    match ty.find('<') {
        Some(idx) => &ty[..idx],
        None => ty,
    }
}

/// Extract the last `::`-separated path segment, skipping `::` inside `<...>`
/// generic argument lists. For `Foo<std::vec::Vec<T>>` returns `Foo`.
fn bracket_aware_last_segment(path: &str) -> &str {
    let bytes = path.as_bytes();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'<' => depth += 1,
            b'>' => depth -= 1,
            b':' if depth == 0 => {
                start = i + 1;
            }
            _ => {}
        }
    }
    &path[start..]
}

/// Whether a qualified receiver hint (e.g. `a::Foo`) suffix-matches the
/// candidate's full type path (e.g. `rust:app::a::Foo`). The hint must be a
/// suffix of the candidate path aligned on `::` segment boundaries, and the
/// final segments must be equal. This prevents `a::Foo` from matching
/// `rust:app::x::Foo` (different module, same leaf).
fn receiver_matches_qualified(candidate_type: &str, hint: &str) -> bool {
    // Crate names are identified with `-` but written with `_`.
    let candidate_type = candidate_type.replace('-', "_");
    let hint = hint.replace('-', "_");
    let (candidate_type, hint) = (candidate_type.as_str(), hint.as_str());
    let candidate_last = bracket_aware_last_segment(candidate_type);
    let hint_last = bracket_aware_last_segment(hint);
    if candidate_last != hint_last {
        return false;
    }
    candidate_type.ends_with(hint)
        && (candidate_type.len() == hint.len()
            || candidate_type
                .as_bytes()
                .get(candidate_type.len() - hint.len() - 1)
                .is_some_and(|&c| c == b':'))
}

/// The modules `module` re-exports `item` from: by name, or by a glob
/// (`pub use network::*;`, recorded as item `*`).
fn reexported_from<'r>(
    reexports: &'r BTreeMap<(String, String), BTreeSet<String>>,
    module: &str,
    item: &str,
) -> impl Iterator<Item = &'r String> {
    [item, "*"].into_iter().flat_map(move |item| {
        reexports
            .get(&(module.to_string(), item.to_string()))
            .into_iter()
            .flatten()
    })
}

/// Collect into `found` the free function `name` that `module` defines, or
/// re-exports with `pub use` (followed a few levels).
fn resolve_in_module(
    module: &str,
    name: &str,
    pool: &BTreeSet<String>,
    methods: &BTreeSet<String>,
    reexports: &BTreeMap<(String, String), BTreeSet<String>>,
    depth: usize,
    found: &mut BTreeSet<String>,
) {
    let id = format!("{module}::{name}");
    if pool.contains(&id) && !methods.contains(&id) {
        found.insert(id);
        return;
    }
    if depth >= 4 {
        return;
    }
    for target in reexported_from(reexports, module, name) {
        resolve_in_module(target, name, pool, methods, reexports, depth + 1, found);
    }
}

/// Whether a qualified receiver type `hint` names the type a candidate
/// method's identity carries (`candidate_type`, which is the path of the
/// module holding the `impl` block plus the type as written there).
///
/// Besides a direct path match, two Rust facts are followed for a path the
/// extractor resolved to an absolute one (`rust:app::net::Client`): the type
/// can be re-exported (`pub use network::ReteNetwork;` at the crate root,
/// followed through `reexports`), and its `impl` block can live in another
/// module whose `impl` names it through a `use` (`impl EpistemeMcp` in
/// `server_persistence`, recorded as `impl_of`). A same-named type the other
/// module defines itself is a different type. A written relative path (an
/// impl type such as `a::Foo`) keeps plain suffix matching.
fn qualified_type_matches(
    candidate_type: &str,
    hint: &str,
    reexports: &BTreeMap<(String, String), BTreeSet<String>>,
    impl_of: &BTreeMap<String, BTreeSet<String>>,
    depth: usize,
) -> bool {
    if receiver_matches_qualified(candidate_type, hint) {
        return true;
    }
    let absolute = hint
        .split("::")
        .next()
        .is_some_and(|root| root.contains(':'));
    let Some((module, ty)) = hint.rsplit_once("::") else {
        return false;
    };
    if !absolute {
        return false;
    }
    if impl_of
        .get(candidate_type)
        .is_some_and(|types| types.iter().any(|named| named == hint))
    {
        return true;
    }
    depth < 4
        && reexported_from(reexports, module, ty).any(|target| {
            qualified_type_matches(
                candidate_type,
                &format!("{target}::{ty}"),
                reexports,
                impl_of,
                depth + 1,
            )
        })
}

/// Whether a function identity belongs to a language whose extractor emits
/// bare-callee `calls` edges for resolution here. Rust resolves by module and
/// `use` evidence; Swift by the unit-wide `imports` every file states.
fn canonicalizes_calls(function: &str) -> bool {
    function.starts_with("rust:") || function.starts_with("swift:")
}

/// Whether `imported` names a whole unit (`swift:project`, `rust:app` — a
/// language tag and unit name with no module path) that `module` belongs to.
/// Importing a unit, rather than a module inside it, is how a language with
/// target-wide namespaces states that a file sees everything in its target.
fn unit_contains(imported: &str, module: &str) -> bool {
    !imported.contains("::")
        && module
            .strip_prefix(imported)
            .is_some_and(|rest| rest.starts_with("::"))
}

/// Compute all derived edges over a complete base-edge set.
pub fn derive_all(base: &[Edge]) -> Vec<Edge> {
    let mut out = inventory(base);
    out.extend(data_flows_to(base));
    out.extend(configuration_lifecycle_gaps(base));
    out.extend(rhai_reachability(base));
    out.extend(rhai_predicate_flow(base));
    out.extend(test_reachability(base));
    out.extend(no_direct_test(base));
    out.extend(in_cycle(base));
    out
}

/// Statically resolved transitive test reachability. `tested_by` remains the
/// direct call evidence; this relation follows only canonical function call
/// edges and therefore makes no claim about dynamic dispatch or execution.
///
/// A Cargo binary's `main` (a `cargo_bin` target's `::main`) is a stop: the
/// test gets `test_reaches(test, main)`, and `main`'s own closure is stored
/// once as `bin_reaches(main, function)` instead of being copied into every
/// test that runs the binary — hundreds of tests each reaching most of a
/// CLI would otherwise multiply the graph several times over. What a test
/// can exercise is therefore `test_reaches(T, F)`, or `test_reaches(T, M)`
/// joined with `bin_reaches(M, F)`; one hop suffices because `bin_reaches`
/// is `main`'s full closure.
pub fn test_reachability(base: &[Edge]) -> Vec<Edge> {
    let pack_symbols = base_edges(base, "pack_declaration")
        .filter_map(|edge| edge.a.get(1).map(String::as_str))
        .collect::<BTreeSet<_>>();
    let mut calls: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for edge in base_edges(base, "calls") {
        let (Some(caller), Some(callee)) = (edge.a.first(), edge.a.get(1)) else {
            continue;
        };
        if (canonicalizes_calls(caller) && canonicalizes_calls(callee))
            || (pack_symbols.contains(caller.as_str()) && pack_symbols.contains(callee.as_str()))
        {
            calls.entry(caller).or_default().insert(callee);
        }
    }

    let binary_mains = base_edges(base, "cargo_bin")
        .filter_map(|edge| edge.a.get(2))
        .map(|target| format!("{target}::main"))
        .collect::<BTreeSet<_>>();
    // Everything reachable from `start`, `start` included. Under `stop`, a
    // binary `main` is recorded but not entered.
    fn closure<'a>(
        start: &'a str,
        calls: &BTreeMap<&'a str, BTreeSet<&'a str>>,
        stop: Option<&BTreeSet<String>>,
    ) -> BTreeSet<&'a str> {
        let mut pending = vec![start];
        let mut seen = BTreeSet::new();
        while let Some(current) = pending.pop() {
            if !seen.insert(current) {
                continue;
            }
            if stop.is_some_and(|mains| mains.contains(current)) {
                continue;
            }
            pending.extend(calls.get(current).into_iter().flatten().copied());
        }
        seen
    }

    let mut out = BTreeSet::new();
    let test_helpers = base_edges(base, "rust_test_helper")
        .filter_map(|edge| edge.a.first().map(String::as_str))
        .collect::<BTreeSet<_>>();
    for edge in base_edges(base, "tested_by") {
        let (Some(function), Some(test)) = (edge.a.first(), edge.a.get(1)) else {
            continue;
        };
        if test_helpers.contains(test.as_str()) {
            continue;
        }
        for reached in closure(function, &calls, Some(&binary_mains)) {
            out.insert(("test_reaches", test.as_str(), reached));
        }
    }
    // A real test may reach production only through one or more local test
    // helpers. Helpers remain call-graph nodes, but are never evidence origins.
    for edge in base_edges(base, "defines_test") {
        let (Some(_file), Some(test)) = (edge.a.first(), edge.a.get(1)) else {
            continue;
        };
        if test_helpers.contains(test.as_str()) {
            continue;
        }
        for callee in calls.get(test.as_str()).into_iter().flatten() {
            for reached in closure(callee, &calls, Some(&binary_mains)) {
                out.insert(("test_reaches", test.as_str(), reached));
            }
        }
    }
    for main in &binary_mains {
        for reached in closure(main, &calls, None) {
            if reached != main {
                out.insert(("bin_reaches", main.as_str(), reached));
            }
        }
    }
    out.into_iter()
        .map(|(p, from, to)| Edge::derived(p, &[from, to]))
        .collect()
}

pub fn rhai_predicate_flow(base: &[Edge]) -> Vec<Edge> {
    let emitted: BTreeMap<&str, BTreeSet<&str>> = base_edges(base, "rhai_emits_predicate")
        .filter_map(|edge| Some((edge.a.get(1)?.as_str(), edge.a.first()?.as_str())))
        .fold(BTreeMap::new(), |mut map, (predicate, script)| {
            map.entry(predicate).or_default().insert(script);
            map
        });
    let mut out = BTreeSet::new();
    for edge in base_edges(base, "rule_uses_predicate") {
        let (Some(rule), Some(predicate)) = (edge.a.first(), edge.a.get(1)) else {
            continue;
        };
        if let Some(scripts) = emitted.get(predicate.as_str()) {
            for script in scripts {
                out.insert((script.to_string(), predicate.clone(), rule.clone()));
            }
        }
    }
    out.into_iter()
        .map(|(script, predicate, rule)| {
            Edge::derived("rhai_implements_predicate", &[&script, &predicate, &rule])
        })
        .collect()
}

pub fn rhai_reachability(base: &[Edge]) -> Vec<Edge> {
    let mut registered_names = BTreeSet::new();
    for edge in base_edges(base, "exposes") {
        if let Some(callable) = edge.a.get(1)
            && callable.starts_with("rhai:callable::")
        {
            registered_names.insert(callable.as_str());
        }
    }
    let mut definitions: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for edge in base_edges(base, "defines_fn") {
        if let Some(function) = edge.a.get(1) {
            let name = function.rsplit("::").next().unwrap_or(function);
            definitions.entry(name).or_default().insert(function);
        }
    }
    let backing_names: BTreeMap<&str, BTreeSet<&str>> = base_edges(base, "rhai_callable_backing")
        .filter_map(|edge| Some((edge.a.first()?.as_str(), edge.a.get(1)?.as_str())))
        .fold(BTreeMap::new(), |mut map, (callable, backing)| {
            map.entry(callable).or_default().insert(backing);
            map
        });
    let mut out = BTreeSet::new();
    for edge in base_edges(base, "calls") {
        let (Some(script), Some(callable)) = (edge.a.first(), edge.a.get(1)) else {
            continue;
        };
        if !callable.starts_with("rhai:callable::") || !registered_names.contains(callable.as_str())
        {
            continue;
        }
        let exposed_name = callable
            .strip_prefix("rhai:callable::")
            .expect("checked Rhai callable prefix");
        let candidates = match backing_names.get(callable.as_str()) {
            Some(names) if names.len() == 1 => *names.first().expect("one backing name"),
            Some(_) => {
                out.insert((
                    "rhai_binding_diagnostic",
                    vec![script.as_str(), callable.as_str(), "ambiguous_backing"],
                ));
                continue;
            }
            None => exposed_name,
        };
        match definitions.get(candidates) {
            Some(functions) if functions.len() == 1 => {
                let function = *functions.first().expect("one registration");
                out.insert(("resolves_to", vec![callable.as_str(), function]));
                out.insert(("runtime_reachable", vec![function, script.as_str()]));
            }
            Some(_) => {
                out.insert((
                    "rhai_binding_diagnostic",
                    vec![script.as_str(), callable.as_str(), "ambiguous"],
                ));
            }
            None => {
                // Registration proves that the script call is bound, but a
                // closure or differently named host implementation prevents
                // a sound Rust-function identity.
            }
        }
    }
    out.into_iter()
        .map(|(predicate, args)| Edge::derived(predicate, &args))
        .collect()
}

/// Closed-world lifecycle evidence for project-specific policy. These facts
/// are derived centrally because RETE conditions intentionally have no
/// negation-as-failure. Starter packs do not warn on them: deployment outputs
/// and hand-authored configuration make the policy project-dependent.
pub fn configuration_lifecycle_gaps(base: &[Edge]) -> Vec<Edge> {
    let generated = base_edges(base, "generates")
        .filter_map(|edge| edge.a.get(1).map(String::as_str))
        .collect::<BTreeSet<_>>();
    let consumed = base_edges(base, "consumes_data")
        .filter_map(|edge| edge.a.get(1).map(String::as_str))
        .collect::<BTreeSet<_>>();
    let mut out = Vec::new();
    for artifact in generated.difference(&consumed) {
        out.push(Edge::derived("generated_without_consumer", &[artifact]));
    }
    for artifact in consumed.difference(&generated) {
        out.push(Edge::derived("consumed_without_producer", &[artifact]));
    }
    out
}

/// `data_flows_to(artifact_module, consumer)` is the navigational inverse of
/// `deserializes(consumer, artifact_module)`. Keeping both
/// preserves the precise consumer claim while making producer -> artifact ->
/// consumer flow follow one direction in graph renderers and queries.
pub fn data_flows_to(base: &[Edge]) -> Vec<Edge> {
    base.iter()
        .filter(|edge| !edge.d && matches!(edge.p.as_str(), "consumes_data" | "deserializes"))
        .filter_map(|edge| Some((edge.a.first()?, edge.a.get(1)?)))
        .map(|(consumer, artifact)| (artifact.as_str(), consumer.as_str()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|(artifact, consumer)| Edge::derived("data_flows_to", &[artifact, consumer]))
        .collect()
}

/// Materialize the positive unary inventory promised by graph format 5 and
/// containment for callable elements.  These facts are mechanical projections
/// of the older binary relations, so deriving them centrally keeps every
/// language extractor on the same contract.
pub fn inventory(base: &[Edge]) -> Vec<Edge> {
    let mut out: BTreeSet<(String, Vec<String>)> = BTreeSet::new();
    let mut modules_by_file: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();

    for edge in base_edges(base, "file_type") {
        if let Some(file) = edge.a.first() {
            out.insert(("graph_file".into(), vec![file.clone()]));
        }
    }
    for edge in base_edges(base, "declares_module") {
        if let (Some(file), Some(module)) = (edge.a.first(), edge.a.get(1)) {
            out.insert(("graph_file".into(), vec![file.clone()]));
            out.insert(("graph_module".into(), vec![module.clone()]));
            modules_by_file
                .entry(file.as_str())
                .or_default()
                .insert(module.as_str());
        }
    }
    for edge in base_edges(base, "defines_fn") {
        if let (Some(file), Some(function)) = (edge.a.first(), edge.a.get(1)) {
            out.insert(("graph_function".into(), vec![function.clone()]));
            out.insert((
                "element_in_file".into(),
                vec![function.clone(), file.clone()],
            ));
            for module in modules_by_file.get(file.as_str()).into_iter().flatten() {
                out.insert((
                    "element_in_module".into(),
                    vec![function.clone(), (*module).to_string()],
                ));
            }
        }
    }
    for edge in base_edges(base, "defines_test") {
        if let (Some(file), Some(test)) = (edge.a.first(), edge.a.get(1)) {
            out.insert(("graph_function".into(), vec![test.clone()]));
            out.insert(("graph_test".into(), vec![test.clone()]));
            out.insert(("element_in_file".into(), vec![test.clone(), file.clone()]));
            for module in modules_by_file.get(file.as_str()).into_iter().flatten() {
                out.insert((
                    "element_in_module".into(),
                    vec![test.clone(), (*module).to_string()],
                ));
            }
        }
    }

    out.into_iter()
        .map(|(predicate, args)| {
            Edge::derived(
                &predicate,
                &args.iter().map(String::as_str).collect::<Vec<_>>(),
            )
        })
        .collect()
}

/// Iterate base (non-derived) edges of one relation. Pre-existing derived
/// edges are ignored so that a stale `untested` cannot feed back into the
/// next derivation and pin itself in place.
fn base_edges<'a>(base: &'a [Edge], p: &'a str) -> impl Iterator<Item = &'a Edge> {
    base.iter().filter(move |e| !e.d && e.p == p)
}

/// `no_direct_test(F)` for every `F` in `defines_fn` with no `tested_by`
/// edge naming it.
pub fn no_direct_test(base: &[Edge]) -> Vec<Edge> {
    let covered: BTreeSet<&str> = base_edges(base, "tested_by")
        .filter_map(|e| e.a.first())
        .map(String::as_str)
        .collect();
    let production_files = base_edges(base, "file_type")
        .filter_map(|edge| {
            (edge.a.get(1).map(String::as_str) == Some("production"))
                .then(|| edge.a.first().map(String::as_str))
                .flatten()
        })
        .collect::<BTreeSet<_>>();

    base_edges(base, "defines_fn")
        .filter(|edge| {
            production_files.is_empty()
                || edge
                    .a
                    .first()
                    .is_some_and(|file| production_files.contains(file.as_str()))
        })
        .filter_map(|e| e.a.get(1))
        .map(String::as_str)
        .filter(|f| !covered.contains(f))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|f| Edge::derived("no_direct_test", &[f]))
        .collect()
}

/// `in_cycle(M, C)` for every module in a non-trivial SCC of the `imports`
/// graph, via Tarjan. `C` is a stable cycle identifier.
///
/// Stability matters: the cycle id lands in user-visible rule output, so it
/// must not churn as unrelated edges are added or reordered. Naming the cycle
/// after its sorted members (`cycle:a+b+c`) makes the id a function of the
/// cycle's contents alone, and also makes it self-describing: an id named after
/// only the smallest member read as "module `a` is in cycle `a`", which looked
/// like a self-import when `a` was the module being reported.
pub fn in_cycle(base: &[Edge]) -> Vec<Edge> {
    // Adjacency over sorted collections, so traversal order — and therefore
    // the SCC grouping — does not depend on edge insertion order.
    let mut adj: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for e in base_edges(base, "imports") {
        let (Some(from), Some(to)) = (e.a.first(), e.a.get(1)) else {
            continue;
        };
        adj.entry(from.as_str()).or_default().insert(to.as_str());
        adj.entry(to.as_str()).or_default();
    }

    let mut out = Vec::new();
    for scc in tarjan_sccs(&adj) {
        let Some(&first) = scc.first() else { continue };
        // A lone node is a cycle only if it imports itself.
        let is_cycle = scc.len() > 1 || adj.get(first).is_some_and(|succ| succ.contains(&first));
        if !is_cycle {
            continue;
        }
        let members: BTreeSet<&str> = scc.iter().copied().collect();
        let cycle_id = format!(
            "cycle:{}",
            members.iter().copied().collect::<Vec<_>>().join("+")
        );
        for m in scc {
            out.push(Edge::derived("in_cycle", &[m, &cycle_id]));
        }
    }
    out
}

/// Per-node Tarjan bookkeeping.
#[derive(Clone, Copy)]
struct Meta {
    index: usize,
    lowlink: usize,
    on_stack: bool,
}

/// Iterative Tarjan SCC. Iterative rather than recursive because import graphs
/// in generated or vendored trees can be deep enough to blow the stack, and a
/// hook that panics takes enforcement offline.
///
/// Each returned SCC is sorted, and the SCC list is sorted, so the output is a
/// deterministic function of the graph alone.
fn tarjan_sccs<'a>(adj: &BTreeMap<&'a str, BTreeSet<&'a str>>) -> Vec<Vec<&'a str>> {
    let mut meta: BTreeMap<&str, Meta> = BTreeMap::new();
    let mut stack: Vec<&str> = Vec::new();
    let mut next_index = 0usize;
    let mut sccs: Vec<Vec<&str>> = Vec::new();

    /// Lower `node`'s lowlink, ignoring nodes we have not visited. Every
    /// caller has already inserted `node`, so absence is a no-op rather than
    /// an error worth propagating out of a hook.
    fn relax(meta: &mut BTreeMap<&str, Meta>, node: &str, candidate: usize) {
        if let Some(m) = meta.get_mut(node) {
            m.lowlink = m.lowlink.min(candidate);
        }
    }

    for &root in adj.keys() {
        if meta.contains_key(root) {
            continue;
        }
        meta.insert(
            root,
            Meta {
                index: next_index,
                lowlink: next_index,
                on_stack: true,
            },
        );
        next_index += 1;
        stack.push(root);
        // (node, index of the next successor to visit)
        let mut work: Vec<(&str, usize)> = vec![(root, 0)];

        while let Some(&mut (node, ref mut succ_idx)) = work.last_mut() {
            let next = adj.get(node).and_then(|s| s.iter().nth(*succ_idx)).copied();
            let Some(w) = next else {
                // Node exhausted: close it out.
                work.pop();
                let Some(&nm) = meta.get(node) else { continue };
                if nm.lowlink == nm.index {
                    let mut scc = Vec::new();
                    while let Some(popped) = stack.pop() {
                        if let Some(m) = meta.get_mut(popped) {
                            m.on_stack = false;
                        }
                        scc.push(popped);
                        if popped == node {
                            break;
                        }
                    }
                    scc.sort_unstable();
                    sccs.push(scc);
                }
                if let Some(&(parent, _)) = work.last() {
                    relax(&mut meta, parent, nm.lowlink);
                }
                continue;
            };

            *succ_idx += 1;
            match meta.get(w).copied() {
                None => {
                    meta.insert(
                        w,
                        Meta {
                            index: next_index,
                            lowlink: next_index,
                            on_stack: true,
                        },
                    );
                    next_index += 1;
                    stack.push(w);
                    work.push((w, 0));
                }
                Some(m) if m.on_stack => relax(&mut meta, node, m.index),
                Some(_) => {}
            }
        }
    }

    sccs.sort_unstable();
    sccs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defines(file: &str, func: &str) -> Edge {
        Edge::base("defines_fn", &[file, func], file)
    }
    fn tested(func: &str, test: &str) -> Edge {
        Edge::base("tested_by", &[func, test], "tests/t.rs")
    }
    fn imports(from: &str, to: &str) -> Edge {
        Edge::base("imports", &[from, to], from)
    }

    #[test]
    fn unique_rhai_registration_makes_the_rust_proxy_runtime_reachable() {
        let base = vec![
            defines("src/bridge.rs", "rust:game::state_attempt_stunning_strike"),
            Edge::base(
                "exposes",
                &["rust:game::bridge", "rhai:callable::stunning_strike"],
                "src/bridge.rs",
            ),
            Edge::base(
                "rhai_callable_backing",
                &[
                    "rhai:callable::stunning_strike",
                    "state_attempt_stunning_strike",
                ],
                "src/bridge.rs",
            ),
            Edge::base(
                "calls",
                &["rhai:game::combat", "rhai:callable::stunning_strike"],
                "scripts/combat.rhai",
            ),
        ];
        let out = rhai_reachability(&base);
        assert!(out.iter().any(|edge| {
            edge.p == "runtime_reachable"
                && edge.a
                    == [
                        "rust:game::state_attempt_stunning_strike",
                        "rhai:game::combat",
                    ]
        }));
        assert!(out.iter().any(|edge| edge.p == "resolves_to"));
    }

    #[test]
    fn ambiguous_rhai_registration_is_diagnostic_not_reachability() {
        let base = vec![
            defines("src/a.rs", "rust:game::a::proxy"),
            defines("src/b.rs", "rust:game::b::proxy"),
            Edge::base(
                "exposes",
                &["rust:game::bridge", "rhai:callable::proxy"],
                "src/a.rs",
            ),
            Edge::base("calls", &["rhai:script", "rhai:callable::proxy"], "x.rhai"),
        ];
        let out = rhai_reachability(&base);
        assert!(!out.iter().any(|edge| edge.p == "runtime_reachable"));
        assert!(
            out.iter()
                .any(|edge| { edge.p == "rhai_binding_diagnostic" && edge.a[2] == "ambiguous" })
        );
    }

    #[test]
    fn rhai_provider_predicate_connects_to_the_rule_that_consumes_it() {
        let base = vec![
            Edge::base(
                "rhai_emits_predicate",
                &["rhai:project::change_set", "production_without_test"],
                ".phronesis/predicates/change_set.rhai",
            ),
            Edge::base(
                "rule_uses_predicate",
                &["require-tests", "production_without_test"],
                ".phronesis/rules.json",
            ),
        ];
        assert_eq!(
            rhai_predicate_flow(&base)[0].a,
            [
                "rhai:project::change_set",
                "production_without_test",
                "require-tests"
            ]
        );
    }

    #[test]
    fn inventory_projects_modules_functions_tests_and_containment() {
        let base = vec![
            Edge::base("file_type", &["src/lib.rs", "production"], "src/lib.rs"),
            Edge::base("declares_module", &["src/lib.rs", "rust:app"], "src/lib.rs"),
            defines("src/lib.rs", "rust:app::run"),
            Edge::base("file_type", &["tests/run.rs", "test"], "tests/run.rs"),
            Edge::base(
                "declares_module",
                &["tests/run.rs", "rust:app#test:run"],
                "tests/run.rs",
            ),
            Edge::base(
                "defines_test",
                &["tests/run.rs", "rust:app#test:run::works"],
                "tests/run.rs",
            ),
        ];

        let out = inventory(&base);
        assert!(
            out.iter()
                .any(|e| e.p == "graph_file" && e.a == ["src/lib.rs"])
        );
        assert!(
            out.iter()
                .any(|e| e.p == "graph_module" && e.a == ["rust:app"])
        );
        assert!(
            out.iter()
                .any(|e| e.p == "graph_function" && e.a == ["rust:app::run"])
        );
        assert!(
            out.iter()
                .any(|e| e.p == "graph_test" && e.a == ["rust:app#test:run::works"])
        );
        assert!(
            out.iter()
                .any(|e| { e.p == "element_in_module" && e.a == ["rust:app::run", "rust:app"] })
        );
    }

    fn args_of<'a>(edges: &'a [Edge], p: &str) -> Vec<&'a Vec<String>> {
        edges.iter().filter(|e| e.p == p).map(|e| &e.a).collect()
    }

    // ─── untested ───────────────────────────────────────────────────

    #[test]
    fn function_with_no_test_edge_is_untested() {
        let out = no_direct_test(&[defines("a.rs", "crate::a")]);
        assert_eq!(args_of(&out, "no_direct_test").len(), 1);
        assert_eq!(out[0].a, vec!["crate::a"]);
    }

    #[test]
    fn helpers_defined_in_test_files_are_not_production_test_gaps() {
        let base = vec![
            defines("src/lib.rs", "rust:app::run"),
            defines("tests/common.rs", "rust:app#test:common::fixture"),
            Edge::base("file_type", &["src/lib.rs", "production"], "src/lib.rs"),
            Edge::base("file_type", &["tests/common.rs", "test"], "tests/common.rs"),
        ];
        let out = no_direct_test(&base);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].a, ["rust:app::run"]);
    }

    #[test]
    fn no_direct_test_preserves_legacy_raw_tested_by_helper_behavior() {
        let helper = "rust:app#test:common::fixture";
        let base = vec![
            defines("src/lib.rs", "rust:app::run"),
            Edge::base("file_type", &["src/lib.rs", "production"], "src/lib.rs"),
            tested("rust:app::run", helper),
            Edge::base("rust_test_helper", &[helper], "src/lib.rs"),
        ];
        assert!(no_direct_test(&base).is_empty());
    }

    #[test]
    fn function_with_a_test_edge_is_not_untested() {
        let base = vec![defines("a.rs", "crate::a"), tested("crate::a", "t::ta")];
        assert!(no_direct_test(&base).is_empty());
    }

    #[test]
    fn untested_edges_are_marked_derived() {
        let out = no_direct_test(&[defines("a.rs", "crate::a")]);
        assert!(out.iter().all(|e| e.d && e.src.is_empty()));
    }

    #[test]
    fn a_test_edge_covers_only_its_own_function() {
        let base = vec![
            defines("a.rs", "crate::a"),
            defines("a.rs", "crate::b"),
            tested("crate::a", "t::ta"),
        ];
        let out = no_direct_test(&base);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].a, vec!["crate::b"]);
    }

    #[test]
    fn a_test_edge_from_another_file_still_covers_the_function() {
        // Coverage is whole-repo: this is why derivation cannot be per-file.
        let base = vec![
            defines("a.rs", "crate::a"),
            tested("crate::a", "t::elsewhere"),
        ];
        assert!(no_direct_test(&base).is_empty());
    }

    #[test]
    fn an_imported_test_call_is_canonicalized_before_coverage_derivation() {
        let mut base = vec![
            defines("a.rs", "rust:app::a::fire"),
            imports("rust:app#test:integration", "rust:app::a"),
            tested("fire", "rust:app#test:integration::test_fire"),
        ];
        let _ = canonicalize_function_edges(&mut base);
        assert_eq!(args_of(&base, "tested_by")[0][0], "rust:app::a::fire");
        assert!(no_direct_test(&base).is_empty());
    }

    #[test]
    fn a_whole_unit_import_makes_every_module_in_the_unit_visible() {
        // Swift files see their entire target without naming a module, so
        // the extractor imports the unit itself rather than a module in it.
        let mut base = vec![
            defines("App/A.swift", "swift:project::App::A::Overlay::tap"),
            imports("swift:project::AppTests::ATests", "swift:project"),
            tested("tap", "swift:project::AppTests::ATests::ATests::testTap"),
        ];
        let _ = canonicalize_function_edges(&mut base);
        assert_eq!(
            args_of(&base, "tested_by")[0][0],
            "swift:project::App::A::Overlay::tap"
        );
        assert!(no_direct_test(&base).is_empty());
    }

    #[test]
    fn an_ambiguous_bare_test_call_is_not_guessed() {
        let mut base = vec![
            defines("a.rs", "rust:app::a::fire"),
            defines("b.rs", "rust:app::b::fire"),
            tested("fire", "rust:app#test:integration::test_fire"),
        ];
        let _ = canonicalize_function_edges(&mut base);
        assert!(args_of(&base, "tested_by").is_empty());
        assert_eq!(no_direct_test(&base).len(), 2);
    }

    #[test]
    fn ordinary_calls_are_canonicalized_without_guessing_ambiguous_names() {
        let mut base = vec![
            defines("a.rs", "rust:app::a::entry"),
            defines("a.rs", "rust:app::a::helper"),
            defines("b.rs", "rust:app::b::helper"),
            Edge::base("calls", &["rust:app::a::entry", "helper"], "a.rs"),
        ];
        let _ = canonicalize_function_edges(&mut base);
        assert!(base.iter().any(|edge| {
            edge.p == "calls" && edge.a == ["rust:app::a::entry", "rust:app::a::helper"]
        }));
    }

    #[test]
    fn swift_calls_are_canonicalized_through_unit_wide_visibility() {
        let caller = "swift:project::App::A::Overlay::tap";
        let helper = "swift:project::App::B::helper";
        let mut base = vec![
            defines("App/A.swift", caller),
            defines("App/B.swift", helper),
            imports("swift:project::App::A", "swift:project"),
            Edge::base("calls", &[caller, "helper"], "App/A.swift"),
        ];
        let _ = canonicalize_function_edges(&mut base);
        assert!(
            base.iter()
                .any(|edge| edge.p == "calls" && edge.a == [caller, helper]),
            "{base:?}"
        );
    }

    #[test]
    fn imported_unique_inherent_method_is_attributed_only_through_a_typed_receiver() {
        // Policy change (D4): a unique visible method name is no longer
        // enough. `state.apply_damage()` on a receiver of unknown type stays
        // unresolved; the same call on a receiver typed `GameState` resolves.
        let method = "rust:app::state::GameState::apply_damage";
        let test = "rust:app::state::tests::damage_works";
        let fixture = |hint: &str| {
            vec![
                defines("src/state.rs", method),
                Edge::base("defines_method", &["src/state.rs", method], "src/state.rs"),
                Edge::base("file_type", &["src/state.rs", "production"], "src/state.rs"),
                Edge::base("file_type", &["tests/state.rs", "test"], "tests/state.rs"),
                imports("rust:app::state::tests", "rust:app::state"),
                tested(hint, test),
            ]
        };
        let mut bare = fixture("@method:apply_damage");
        let (unresolved, _, _) = canonicalize_function_edges(&mut bare);
        assert!(args_of(&bare, "tested_by").is_empty(), "{bare:?}");
        assert_eq!(unresolved, 1);
        let mut typed = fixture("@method:GameState:apply_damage");
        let _ = canonicalize_function_edges(&mut typed);
        assert!(
            typed
                .iter()
                .any(|edge| { edge.p == "tested_by" && edge.a == [method, test] })
        );
    }

    #[test]
    fn ambiguous_inherent_method_names_are_not_guessed() {
        let mut base = vec![
            defines("src/a.rs", "rust:app::state::A::refresh"),
            defines("src/b.rs", "rust:app::state::B::refresh"),
            Edge::base(
                "defines_method",
                &["src/a.rs", "rust:app::state::A::refresh"],
                "src/a.rs",
            ),
            Edge::base(
                "defines_method",
                &["src/b.rs", "rust:app::state::B::refresh"],
                "src/b.rs",
            ),
            Edge::base("file_type", &["src/a.rs", "production"], "src/a.rs"),
            Edge::base("file_type", &["src/b.rs", "production"], "src/b.rs"),
            imports("rust:app::state::tests", "rust:app::state"),
            tested("@method:refresh", "rust:app::state::tests::works"),
        ];
        let _ = canonicalize_function_edges(&mut base);
        assert!(args_of(&base, "tested_by").is_empty());
    }

    #[test]
    fn test_reachability_includes_direct_and_transitive_resolved_calls() {
        let base = vec![
            tested("rust:app::entry", "rust:app#test:flow::works"),
            Edge::base(
                "calls",
                &["rust:app::entry", "rust:app::helper"],
                "src/lib.rs",
            ),
            Edge::base(
                "calls",
                &["rust:app::helper", "rust:app::leaf"],
                "src/lib.rs",
            ),
        ];
        let out = test_reachability(&base);
        assert_eq!(
            out.iter().map(|edge| edge.a.clone()).collect::<Vec<_>>(),
            vec![
                vec![
                    String::from("rust:app#test:flow::works"),
                    String::from("rust:app::entry")
                ],
                vec![
                    String::from("rust:app#test:flow::works"),
                    String::from("rust:app::helper")
                ],
                vec![
                    String::from("rust:app#test:flow::works"),
                    String::from("rust:app::leaf")
                ],
            ]
        );
    }

    #[test]
    fn test_reachability_terminates_on_call_cycles_and_ignores_bare_calls() {
        let base = vec![
            tested("rust:app::a", "rust:app#test:flow::works"),
            Edge::base("calls", &["rust:app::a", "rust:app::b"], "src/lib.rs"),
            Edge::base("calls", &["rust:app::b", "rust:app::a"], "src/lib.rs"),
            Edge::base("calls", &["rust:app::a", "ambiguous"], "src/lib.rs"),
        ];
        assert_eq!(test_reachability(&base).len(), 2);
    }

    #[test]
    fn untested_edges_keep_the_qualified_name() {
        let out = no_direct_test(&[defines("a.rs", "crate::a::fire")]);
        assert_eq!(out[0].a, vec!["crate::a::fire"]);
    }

    #[test]
    fn duplicate_definitions_yield_one_untested_edge() {
        let base = vec![defines("a.rs", "crate::a"), defines("a.rs", "crate::a")];
        assert_eq!(no_direct_test(&base).len(), 1);
    }

    // ─── in_cycle ───────────────────────────────────────────────────

    #[test]
    fn acyclic_imports_produce_no_cycle_edges() {
        let base = vec![imports("a", "b"), imports("b", "c")];
        assert!(in_cycle(&base).is_empty());
    }

    #[test]
    fn a_two_module_cycle_marks_both_modules() {
        let base = vec![imports("a", "b"), imports("b", "a")];
        let out = in_cycle(&base);
        let mut modules: Vec<&str> = out.iter().map(|e| e.a[0].as_str()).collect();
        modules.sort();
        assert_eq!(modules, vec!["a", "b"]);
    }

    #[test]
    fn a_three_module_cycle_marks_all_three() {
        let base = vec![imports("a", "b"), imports("b", "c"), imports("c", "a")];
        assert_eq!(in_cycle(&base).len(), 3);
    }

    #[test]
    fn modules_in_one_cycle_share_a_cycle_id() {
        let base = vec![imports("a", "b"), imports("b", "a")];
        let out = in_cycle(&base);
        assert_eq!(out[0].a[1], out[1].a[1]);
    }

    #[test]
    fn separate_cycles_get_distinct_ids() {
        let base = vec![
            imports("a", "b"),
            imports("b", "a"),
            imports("x", "y"),
            imports("y", "x"),
        ];
        let out = in_cycle(&base);
        let id_of = |m: &str| {
            out.iter()
                .find(|e| e.a[0] == m)
                .map(|e| e.a[1].clone())
                .unwrap()
        };
        assert_ne!(id_of("a"), id_of("x"));
    }

    #[test]
    fn a_self_import_is_a_cycle() {
        let out = in_cycle(&[imports("a", "a")]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].a[1], "cycle:a");
    }

    /// Regression: a two-module cycle used to be named after its smallest
    /// member only (`cycle:a`), so the `a` row of the audit read as
    /// "a is in cycle a" — indistinguishable from a self-import. The id now
    /// enumerates every member, sorted, regardless of edge order.
    #[test]
    fn cycle_id_names_every_member_not_just_the_smallest() {
        let base = vec![imports("wme", "binding"), imports("binding", "wme")];
        let out = in_cycle(&base);
        assert_eq!(out.len(), 2);
        for e in &out {
            assert_eq!(e.a[1], "cycle:binding+wme", "edge {:?}", e.a);
            assert_ne!(
                format!("cycle:{}", e.a[0]),
                e.a[1],
                "id must not equal a lone member"
            );
        }
    }

    #[test]
    fn cycle_ids_are_stable_across_edge_ordering() {
        let forward = vec![imports("a", "b"), imports("b", "a")];
        let reversed = vec![imports("b", "a"), imports("a", "b")];
        let norm = |base: &[Edge]| {
            let mut v: Vec<(String, String)> = in_cycle(base)
                .iter()
                .map(|e| (e.a[0].clone(), e.a[1].clone()))
                .collect();
            v.sort();
            v
        };
        assert_eq!(norm(&forward), norm(&reversed));
    }

    #[test]
    fn cycle_edges_are_marked_derived() {
        let out = in_cycle(&[imports("a", "b"), imports("b", "a")]);
        assert!(out.iter().all(|e| e.d && e.src.is_empty()));
    }

    // ─── derive_all ─────────────────────────────────────────────────

    #[test]
    fn derive_all_emits_both_relations() {
        let base = vec![
            defines("a.rs", "crate::a"),
            imports("a", "b"),
            imports("b", "a"),
        ];
        let out = derive_all(&base);
        assert_eq!(args_of(&out, "no_direct_test").len(), 1);
        assert_eq!(args_of(&out, "in_cycle").len(), 2);
    }

    #[test]
    fn deserialization_derives_forward_config_to_rust_flow() {
        let base = vec![Edge::base(
            "deserializes",
            &[
                "rust:app::config::Manifest",
                "yaml:project::config::manifest",
            ],
            ".phronesis/graph.toml",
        )];
        let derived = derive_all(&base);
        let flows = args_of(&derived, "data_flows_to");
        assert_eq!(flows.len(), 1);
        assert_eq!(
            flows[0],
            &[
                "yaml:project::config::manifest".to_string(),
                "rust:app::config::Manifest".to_string()
            ]
        );
    }

    #[test]
    fn generic_consumption_derives_forward_config_flow() {
        let base = vec![Edge::base(
            "consumes_data",
            &["python:app::config::load", "json:project::config::manifest"],
            ".phronesis/graph.toml",
        )];
        let derived = derive_all(&base);
        assert_eq!(
            args_of(&derived, "data_flows_to")[0],
            &[
                "json:project::config::manifest".to_string(),
                "python:app::config::load".to_string()
            ]
        );
    }

    #[test]
    fn configuration_lifecycle_gaps_are_derived_without_policy() {
        let base = vec![
            Edge::base(
                "generates",
                &["cue:app::export", "yaml:app::unused"],
                "graph.toml",
            ),
            Edge::base(
                "consumes_data",
                &["rust:app::load", "json:app::hand_authored"],
                "graph.toml",
            ),
        ];
        let derived = derive_all(&base);
        assert_eq!(
            args_of(&derived, "generated_without_consumer")[0],
            &["yaml:app::unused".to_string()]
        );
        assert_eq!(
            args_of(&derived, "consumed_without_producer")[0],
            &["json:app::hand_authored".to_string()]
        );
    }

    #[test]
    fn a_both_generated_and_consumed_artifact_is_not_a_gap() {
        // The complement of the gap: an artifact with both a producer and a
        // consumer is connected, so neither closed-world relation may fire.
        let base = vec![
            Edge::base(
                "generates",
                &["rust:app::emit", "json:app::shared"],
                "graph.toml",
            ),
            Edge::base(
                "consumes_data",
                &["rust:app::load", "json:app::shared"],
                "graph.toml",
            ),
        ];
        let derived = derive_all(&base);
        assert!(args_of(&derived, "generated_without_consumer").is_empty());
        assert!(args_of(&derived, "consumed_without_producer").is_empty());
    }

    #[test]
    fn multiple_producers_and_consumers_produce_no_false_gap() {
        // Several producers and several consumers for one artifact must not
        // invent a gap: the set difference is over artifact identities, so a
        // matched artifact is excluded regardless of how many edges name it.
        let base = vec![
            Edge::base(
                "generates",
                &["rust:app::emit_a", "yaml:app::bundle"],
                "graph.toml",
            ),
            Edge::base(
                "generates",
                &["cue:app::emit_b", "yaml:app::bundle"],
                "graph.toml",
            ),
            Edge::base(
                "consumes_data",
                &["rust:app::load_a", "yaml:app::bundle"],
                "graph.toml",
            ),
            Edge::base(
                "consumes_data",
                &["python:app::load_b", "yaml:app::bundle"],
                "graph.toml",
            ),
        ];
        let derived = derive_all(&base);
        assert!(args_of(&derived, "generated_without_consumer").is_empty());
        assert!(args_of(&derived, "consumed_without_producer").is_empty());
    }

    #[test]
    fn deployment_export_and_hand_authored_config_fire_as_evidence() {
        // The spec's legitimate exceptions are not exclusions: a deployment
        // export with no indexed consumer and a hand-authored config with no
        // indexed producer both surface as closed-world evidence. The policy
        // of warning on them is the deferred, project-specific decision, not
        // the derivation — the derivation only reports the gap.
        let base = vec![
            Edge::base(
                "generates",
                &["rust:app::deploy::export", "yaml:app::release_manifest"],
                "graph.toml",
            ),
            Edge::base(
                "consumes_data",
                &["rust:app::runtime::load", "json:app::hand_authored_config"],
                "graph.toml",
            ),
        ];
        let derived = derive_all(&base);
        let generated: Vec<_> = args_of(&derived, "generated_without_consumer");
        let consumed: Vec<_> = args_of(&derived, "consumed_without_producer");
        assert_eq!(generated, vec![&["yaml:app::release_manifest".to_string()]]);
        assert_eq!(
            consumed,
            vec![&["json:app::hand_authored_config".to_string()]]
        );
    }

    #[test]
    fn derive_all_ignores_preexisting_derived_edges() {
        // Derived edges are regenerated wholesale; stale ones must not feed back.
        let base = vec![
            defines("a.rs", "crate::a"),
            tested("crate::a", "t::ta"),
            Edge::derived("no_direct_test", &["crate::a"]),
        ];
        assert!(args_of(&derive_all(&base), "no_direct_test").is_empty());
    }

    #[test]
    fn generic_receiver_type_matches_non_generic_method_definition() {
        // The extractor emits `@method:Vec<u32>:push` when a `let v: Vec<u32>`
        // variable calls `.push()`. The method is defined under
        // `rust:app::Vec::push` — the last module segment is `Vec` (no generics).
        // Generics normalization should strip `<u32>` from the receiver hint
        // so the comparison `Vec == Vec` succeeds.
        let method = "rust:app::Vec::push";
        let caller = "rust:app::container::fill";
        let mut base = vec![
            defines("src/vec.rs", method),
            Edge::base("defines_method", &["src/vec.rs", method], "src/vec.rs"),
            defines("src/container.rs", caller),
            Edge::base("file_type", &["src/vec.rs", "production"], "src/vec.rs"),
            Edge::base(
                "file_type",
                &["src/container.rs", "production"],
                "src/container.rs",
            ),
            Edge::base(
                "calls",
                &[caller, "@method:Vec<u32>:push"],
                "src/container.rs",
            ),
        ];
        let _ = canonicalize_function_edges(&mut base);
        assert!(
            base.iter()
                .any(|edge| { edge.p == "calls" && edge.a == [caller, method] }),
            "generic receiver should resolve to non-generic method def: {base:?}"
        );
    }

    #[test]
    fn self_receiver_hint_resolves_same_impl_among_same_leaf_methods() {
        // DoD case: two types in different modules define the same method
        // leaf (`dup`), both visible to the caller via imports. A call
        // emitted from inside `impl A` as `@method:A:dup` (the `self`
        // receiver hint from the extractor) must resolve to A's method —
        // receiver evidence decides, the leaf name alone stays ambiguous.
        let caller = "rust:app::a::entry";
        let a_method = "rust:app::a::A::dup";
        let mut base = vec![
            defines("src/a.rs", caller),
            defines("src/a.rs", a_method),
            Edge::base("defines_method", &["src/a.rs", a_method], "src/a.rs"),
            defines("src/b.rs", "rust:app::b::B::dup"),
            Edge::base(
                "defines_method",
                &["src/b.rs", "rust:app::b::B::dup"],
                "src/b.rs",
            ),
            Edge::base("file_type", &["src/a.rs", "production"], "src/a.rs"),
            Edge::base("file_type", &["src/b.rs", "production"], "src/b.rs"),
            imports("rust:app::a", "rust:app::b"),
            Edge::base("calls", &[caller, "@method:A:dup"], "src/a.rs"),
        ];
        canonicalize_function_edges(&mut base);
        assert!(
            base.iter()
                .any(|edge| edge.p == "calls" && edge.a == [caller, a_method]),
            "typed self hint should resolve to the same-impl candidate: {base:?}"
        );
    }

    #[test]
    fn unresolved_and_ambiguous_counts_are_reported() {
        // One call to `missing` (no definition at all → unresolved),
        // one call to `dup` where two definitions share the leaf name and
        // both are visible to the caller via imports (→ ambiguous).
        let mut base = vec![
            defines("src/a.rs", "rust:app::a::entry"),
            defines("src/b.rs", "rust:app::b::dup"),
            defines("src/c.rs", "rust:app::c::dup"),
            Edge::base("file_type", &["src/a.rs", "production"], "src/a.rs"),
            Edge::base("file_type", &["src/b.rs", "production"], "src/b.rs"),
            Edge::base("file_type", &["src/c.rs", "production"], "src/c.rs"),
            imports("rust:app::a", "rust:app::b"),
            imports("rust:app::a", "rust:app::c"),
            Edge::base("calls", &["rust:app::a::entry", "missing"], "src/a.rs"),
            Edge::base("calls", &["rust:app::a::entry", "dup"], "src/a.rs"),
        ];
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(unresolved, 1, "one unresolved call expected");
        assert_eq!(ambiguous, 1, "one ambiguous call expected");
    }

    #[test]
    fn per_file_resolution_attributes_to_edge_src() {
        // src/a.rs: one unresolved call (to `missing`) + one ambiguous call
        //           (to `dup` — two defs visible via imports).
        // src/b.rs: one unresolved call (to `ghost`).
        let mut base = vec![
            defines("src/a.rs", "rust:app::a::entry"),
            defines("src/b.rs", "rust:app::b::entry"),
            defines("src/c.rs", "rust:app::c::dup"),
            defines("src/d.rs", "rust:app::d::dup"),
            Edge::base("file_type", &["src/a.rs", "production"], "src/a.rs"),
            Edge::base("file_type", &["src/b.rs", "production"], "src/b.rs"),
            Edge::base("file_type", &["src/c.rs", "production"], "src/c.rs"),
            Edge::base("file_type", &["src/d.rs", "production"], "src/d.rs"),
            imports("rust:app::a", "rust:app::c"),
            imports("rust:app::a", "rust:app::d"),
            // src/a.rs: unresolved call to `missing`
            Edge::base("calls", &["rust:app::a::entry", "missing"], "src/a.rs"),
            // src/a.rs: ambiguous call to `dup` (two defs visible)
            Edge::base("calls", &["rust:app::a::entry", "dup"], "src/a.rs"),
            // src/b.rs: unresolved call to `ghost`
            Edge::base("calls", &["rust:app::b::entry", "ghost"], "src/b.rs"),
        ];
        let (unresolved, ambiguous, per_file) = canonicalize_function_edges(&mut base);
        assert_eq!(per_file.get("src/a.rs"), Some(&(1, 1)));
        assert_eq!(per_file.get("src/b.rs"), Some(&(1, 0)));
        // Sum over files equals global totals.
        let total_u: usize = per_file.values().map(|(u, _)| u).sum();
        let total_a: usize = per_file.values().map(|(_, a)| a).sum();
        assert_eq!(total_u, unresolved);
        assert_eq!(total_a, ambiguous);
    }

    // ─── adversarial self-receiver resolution (T4) ────────────────

    /// Helper: a `defines_fn` + `defines_method` + `file_type=production`
    /// triple for a method inside a module.
    fn method_def(file: &str, method: &str) -> Vec<Edge> {
        vec![
            defines(file, method),
            Edge::base("defines_method", &[file, method], file),
            Edge::base("file_type", &[file, "production"], file),
        ]
    }

    #[test]
    fn t4_a_same_impl_self_call_resolves_to_same_type_method() {
        // Case A: `self.b()` inside `impl Foo` emits `@method:Foo:b`.
        // Foo::a and Foo::b both exist; the receiver hint `Foo` must
        // resolve the call to `Foo::b` (not dropped, not misattributed).
        let caller = "rust:app::foo::Foo::a";
        let target = "rust:app::foo::Foo::b";
        let mut base = vec![];
        base.extend(method_def("src/foo.rs", caller));
        base.extend(method_def("src/foo.rs", target));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:Foo:b"],
            "src/foo.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(unresolved, 0, "Case A: no unresolved expected");
        assert_eq!(ambiguous, 0, "Case A: no ambiguous expected");
        assert!(
            base.iter()
                .any(|e| e.p == "calls" && e.a == [caller, target]),
            "Case A: calls(Foo::a, Foo::b) must exist, got: {base:?}"
        );
    }

    #[test]
    fn t4_b_same_leaf_on_two_types_resolves_by_receiver_not_name() {
        // Case B: Foo and Bar both define `b`. A call `@method:Foo:b`
        // from Foo::a must resolve to Foo::b, NOT Bar::b. Both directions
        // asserted.
        let caller = "rust:app::foo::Foo::a";
        let foo_b = "rust:app::foo::Foo::b";
        let bar_b = "rust:app::bar::Bar::b";
        let mut base = vec![];
        base.extend(method_def("src/foo.rs", caller));
        base.extend(method_def("src/foo.rs", foo_b));
        base.extend(method_def("src/bar.rs", bar_b));
        // cross-module import so both candidates are visible
        base.push(imports("rust:app::foo", "rust:app::bar"));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:Foo:b"],
            "src/foo.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(unresolved, 0, "Case B: no unresolved expected");
        assert_eq!(
            ambiguous, 0,
            "Case B: receiver evidence should disambiguate"
        );
        assert!(
            base.iter()
                .any(|e| e.p == "calls" && e.a == [caller, foo_b]),
            "Case B: Foo::a -> Foo::b must exist, got: {base:?}"
        );
        assert!(
            !base
                .iter()
                .any(|e| e.p == "calls" && e.a == [caller, bar_b]),
            "Case B: Foo::a -> Bar::b must NOT exist, got: {base:?}"
        );
    }

    #[test]
    fn same_named_types_in_two_modules_resolve_self_calls_to_the_callers_own_type() {
        // One `Sensor` per language extractor: a typed `self` hint matches
        // both by last segment, so the caller's own impl type decides.
        let rust_walk = "rust:app::rust::Sensor<'_>::walk";
        let rust_visit = "rust:app::rust::Sensor<'_>::visit";
        let py_walk = "rust:app::python::Sensor<'_>::walk";
        let py_visit = "rust:app::python::Sensor<'_>::visit";
        let mut base = vec![];
        base.extend(method_def("src/rust.rs", rust_walk));
        base.extend(method_def("src/rust.rs", rust_visit));
        base.extend(method_def("src/python.rs", py_walk));
        base.extend(method_def("src/python.rs", py_visit));
        base.push(Edge::base(
            "calls",
            &[rust_walk, "@method:Sensor:visit"],
            "src/rust.rs",
        ));
        base.push(Edge::base(
            "calls",
            &[py_walk, "@method:Sensor:visit"],
            "src/python.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!((unresolved, ambiguous), (0, 0), "{base:?}");
        assert!(
            base.iter()
                .any(|e| e.p == "calls" && e.a == [rust_walk, rust_visit])
        );
        assert!(
            base.iter()
                .any(|e| e.p == "calls" && e.a == [py_walk, py_visit])
        );
        assert!(
            !base
                .iter()
                .any(|e| e.p == "calls" && e.a == [rust_walk, py_visit])
        );
    }

    #[test]
    fn same_named_types_stay_ambiguous_for_a_caller_outside_both() {
        let caller = "rust:app::driver::run";
        let mut base = vec![];
        base.extend(method_def("src/driver.rs", caller));
        base.extend(method_def("src/rust.rs", "rust:app::rust::Sensor::visit"));
        base.extend(method_def(
            "src/python.rs",
            "rust:app::python::Sensor::visit",
        ));
        // Both types must be visible for the question to be ambiguity
        // rather than visibility (D5).
        base.push(imports("rust:app::driver", "rust:app::rust"));
        base.push(imports("rust:app::driver", "rust:app::python"));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:Sensor:visit"],
            "src/driver.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(
            (unresolved, ambiguous),
            (0, 1),
            "no guess between two Sensors"
        );
        assert!(!base.iter().any(|e| e.p == "calls" && e.a[0] == caller));
    }

    #[test]
    fn t4_c_generic_impl_self_call_resolves_after_normalization() {
        // Case C: `@method:Foo:b` (generics already stripped by extract)
        // must resolve to `rust:app::foo::Foo::b` whose module last
        // segment is `Foo`.
        let caller = "rust:app::foo::Foo::a";
        let target = "rust:app::foo::Foo::b";
        let mut base = vec![];
        base.extend(method_def("src/foo.rs", caller));
        base.extend(method_def("src/foo.rs", target));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:Foo:b"],
            "src/foo.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(unresolved, 0, "Case C: no unresolved expected");
        assert_eq!(ambiguous, 0, "Case C: no ambiguous expected");
        assert!(
            base.iter()
                .any(|e| e.p == "calls" && e.a == [caller, target]),
            "Case C: generic impl self call must resolve, got: {base:?}"
        );
    }

    #[test]
    fn t4_d_self_assoc_fn_resolves_to_same_type() {
        // Case D: `Self::b()` emits `@method:Foo:b`. Must resolve to
        // Foo::b (here an associated function, but the graph does not
        // distinguish — receiver type filter matches `Foo`).
        let caller = "rust:app::foo::Foo::a";
        let target = "rust:app::foo::Foo::b";
        let mut base = vec![];
        base.extend(method_def("src/foo.rs", caller));
        base.extend(method_def("src/foo.rs", target));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:Foo:b"],
            "src/foo.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(unresolved, 0, "Case D: no unresolved expected");
        assert_eq!(ambiguous, 0, "Case D: no ambiguous expected");
        assert!(
            base.iter()
                .any(|e| e.p == "calls" && e.a == [caller, target]),
            "Case D: Self::b() must resolve to Foo::b, got: {base:?}"
        );
    }

    #[test]
    fn t4_e_unknown_receiver_bare_hint_no_invented_edge() {
        // Case E: bare `@method:b` (no receiver type). Two types define
        // `b`, both visible. The call must NOT be guessed; a bare hint is
        // never resolved by name (D4), so it is counted as unresolved and
        // dropped (no invented edge).
        let caller = "rust:app::foo::Foo::a";
        let foo_b = "rust:app::foo::Foo::b";
        let bar_b = "rust:app::bar::Bar::b";
        let mut base = vec![];
        base.extend(method_def("src/foo.rs", caller));
        base.extend(method_def("src/foo.rs", foo_b));
        base.extend(method_def("src/bar.rs", bar_b));
        base.push(imports("rust:app::foo", "rust:app::bar"));
        base.push(Edge::base("calls", &[caller, "@method:b"], "src/foo.rs"));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(
            unresolved, 1,
            "Case E: a bare hint is unresolved even with visible candidates"
        );
        assert_eq!(
            ambiguous, 0,
            "Case E: a bare hint is not ranked as ambiguous"
        );
        assert!(
            !base
                .iter()
                .any(|e| e.p == "calls" && (e.a == [caller, foo_b] || e.a == [caller, bar_b])),
            "Case E: no invented edge to Foo::b or Bar::b, got: {base:?}"
        );
    }

    #[test]
    fn t4_e_unknown_receiver_no_definition_is_unresolved() {
        // Case E (complement): bare `@method:b` with NO definition at all
        // → unresolved, not ambiguous.
        let caller = "rust:app::foo::Foo::a";
        let mut base = vec![];
        base.extend(method_def("src/foo.rs", caller));
        base.push(Edge::base("calls", &[caller, "@method:b"], "src/foo.rs"));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(unresolved, 1, "Case E: no definition → unresolved");
        assert_eq!(ambiguous, 0, "Case E: no candidates → not ambiguous");
    }

    #[test]
    fn t4_f_collision_across_unrelated_types_no_resolution_by_name() {
        // Case F: `.contains` on an opaque receiver (bare hint). Bag and
        // StrWrap both define `contains`, both visible to the caller via
        // imports of their type modules. The call must NOT resolve to
        // either by name alone — it is unresolved (D4) and dropped.
        let caller = "rust:app::bag::checker";
        let bag_contains = "rust:app::bag::Bag::contains";
        let str_contains = "rust:app::strwrap::StrWrap::contains";
        let mut base = vec![];
        base.extend(method_def("src/bag.rs", caller));
        base.extend(method_def("src/bag.rs", bag_contains));
        base.extend(method_def("src/strwrap.rs", str_contains));
        // Import the type's parent module so method_scope visibility
        // matches for both candidates.
        base.push(imports("rust:app::bag", "rust:app::strwrap"));
        // Bag::contains is in the caller's own module, but the method's
        // module path includes the type (`rust:app::bag::Bag`), which
        // does not match the caller's module (`rust:app::bag`). The
        // method_scope path matches `imported == parent` where parent is
        // `rust:app::bag`, so we need the caller's own module as an
        // import target too — or a self-import. Use a reexport-free
        // self-referencing import to make Bag visible.
        base.push(imports("rust:app::bag", "rust:app::bag"));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:contains"],
            "src/bag.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(unresolved, 1, "Case F: a bare hint stays unresolved (D4)");
        assert_eq!(
            ambiguous, 0,
            "Case F: a bare hint is not ranked as ambiguous"
        );
        assert!(
            !base.iter().any(|e| e.p == "calls"
                && (e.a == [caller, bag_contains] || e.a == [caller, str_contains])),
            "Case F: no resolution to unrelated type by name, got: {base:?}"
        );
    }

    // ─── T4 review findings F1–F4 (derive side) ───────────────────

    #[test]
    fn t4_f1_qualified_impl_path_resolves_to_qualified_candidate() {
        // F1: extract emits `@method:a::Foo:baz` for `impl<T> a::Foo<T>`.
        // The candidate method is `rust:app::a::Foo::baz`. Derive's
        // receiver filter compares `strip_generic_args(module_last)` to
        // `strip_generic_args(receiver)`. module_last is `Foo` (from
        // `rust:app::a::Foo`), receiver is `a::Foo` (from the hint).
        // `Foo != a::Foo` → the edge is dropped. This test falsifies the
        // fix: a qualified impl path hint does not match the candidate.
        let caller = "rust:app::a::Foo::bar";
        let target = "rust:app::a::Foo::baz";
        let mut base = vec![];
        base.extend(method_def("src/a.rs", caller));
        base.extend(method_def("src/a.rs", target));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:a::Foo:baz"],
            "src/a.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        // Expected if the fix is correct: resolves. If F1 is a real bug,
        // unresolved=1 and no edge. We assert the GROUND TRUTH: the call
        // SHOULD resolve (same impl, same type).
        let resolved = base
            .iter()
            .any(|e| e.p == "calls" && e.a == [caller, target]);
        if !resolved {
            // F1 defect exposed: the qualified receiver `a::Foo` does not
            // match the candidate module last segment `Foo`. Record it.
            // We do NOT weaken conservative behavior; we just report.
        }
        // Ground truth from fixture: bar and baz are on the same impl,
        // so this MUST resolve. If it doesn't, the fix has a defect.
        assert!(
            resolved,
            "F1: qualified impl path should resolve to same-type candidate \
             (unresolved={unresolved}, ambiguous={ambiguous}), base: {base:?}"
        );
    }

    #[test]
    fn t4_f2_bracket_aware_rsplit_for_generic_impl_with_path_in_args() {
        // F2: candidate module `rust:app::Foo<std::vec::Vec<T>>`.
        // `module.rsplit(\"::\").next()` would yield `Vec<T>>` (wrong).
        // The fix uses `strip_generic_args` on `module_last`, but
        // `module_last` itself is already wrong if rsplit is not
        // bracket-aware. Ground truth: `self.baz()` in
        // `impl Foo<std::vec::Vec<T>>` should resolve to `Foo::baz`.
        let caller = "rust:app::foo::Foo::bar";
        let _target = "rust:app::foo::Foo::baz";
        // Simulate a candidate whose module path contains generic args
        // with `::` inside the brackets. The defines_method identity is
        // the fully-qualified path including generics.
        let target_with_generics = "rust:app::foo::Foo<std::vec::Vec<T>>::baz";
        let mut base = vec![];
        base.extend(method_def("src/foo.rs", caller));
        base.push(defines("src/foo.rs", target_with_generics));
        base.push(Edge::base(
            "defines_method",
            &["src/foo.rs", target_with_generics],
            "src/foo.rs",
        ));
        base.push(Edge::base(
            "file_type",
            &["src/foo.rs", "production"],
            "src/foo.rs",
        ));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:Foo:baz"],
            "src/foo.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        // Ground truth: the leaf is `baz`, the receiver is `Foo`, the
        // candidate type (after stripping generics) is `Foo`. This should
        // resolve. If rsplit is bracket-unaware, module_last becomes
        // `Vec<T>>` and strip_generic_args yields `Vec`, which != `Foo`.
        let resolved = base
            .iter()
            .any(|e| e.p == "calls" && e.a[0] == caller && e.a[1].ends_with("::baz"));
        assert!(
            resolved,
            "F2: bracket-unaware rsplit must not block resolution of \
             Foo<std::vec::Vec<T>>::baz (unresolved={unresolved}, \
             ambiguous={ambiguous}), base: {base:?}"
        );
    }

    #[test]
    fn t4_f3_deref_autoderef_typed_hint_blocks_inner_resolution() {
        // F3: `impl Wrapper` with `Deref<Target=Inner>`. `self.foo()`
        // from `Wrapper::bar` emits `@method:Wrapper:foo`. The candidate
        // is `Inner::foo` (module last segment `Inner`). The receiver
        // filter rejects `Inner != Wrapper`. Ground truth from the
        // review finding: ideally `Wrapper::bar` should still reach
        // `Inner::foo` via autoderef. The typed hint now BLOCKS that
        // unique resolution. We assert the CONSERVATIVE ground truth:
        // the call does NOT resolve (the fix is conservative, not
        // magic), AND we record this as a known limitation (false
        // negative relative to Rust's real method resolution).
        let caller = "rust:app::wrap::Wrapper::bar";
        let inner_foo = "rust:app::wrap::Inner::foo";
        let mut base = vec![];
        base.extend(method_def("src/wrap.rs", caller));
        base.extend(method_def("src/wrap.rs", inner_foo));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:Wrapper:foo"],
            "src/wrap.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        // The typed hint `Wrapper` does not match candidate `Inner`.
        // Conservatively, the call is unresolved (no Wrapper::foo def).
        assert_eq!(
            unresolved, 1,
            "F3: Wrapper::foo has no definition → unresolved (conservative)"
        );
        assert_eq!(ambiguous, 0, "F3: not ambiguous");
        assert!(
            !base
                .iter()
                .any(|e| e.p == "calls" && e.a == [caller, inner_foo]),
            "F3: typed hint blocks Inner::foo resolution (conservative false negative), \
             got: {base:?}"
        );
        // Record: this is a known limitation. The fix is conservative and
        // does NOT perform autoderef. This is acceptable (no guessing),
        // but it IS a false negative vs Rust's real resolution.
    }

    #[test]
    fn t4_f4_assoc_fn_and_method_sharing_leaf() {
        // F4: `Self::dup()` emits `@method:Foo:dup`. The same type has
        // both `fn dup() -> Foo` (assoc fn) and `fn dup(&self)` (method).
        // Both are defines_fn/defines_method with the same identity
        // `rust:app::foo::Foo::dup` (the graph does not distinguish
        // assoc fn from method). The receiver filter matches `Foo` for
        // both. But since they share the SAME identity, there is only
        // ONE candidate — resolved.len() == 1, not 2. So the call
        // resolves. If the graph DID emit two distinct identities, it
        // would be ambiguous. We assert ground truth: one candidate,
        // resolves.
        let caller = "rust:app::foo::Foo::make";
        let dup = "rust:app::foo::Foo::dup";
        let mut base = vec![];
        base.extend(method_def("src/foo.rs", caller));
        base.extend(method_def("src/foo.rs", dup));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:Foo:dup"],
            "src/foo.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        // Ground truth: only one candidate identity exists, so this
        // resolves unambiguously. The review finding's concern about
        // double-counting does not materialize because the graph uses a
        // single identity per function name.
        assert_eq!(unresolved, 0, "F4: one candidate → not unresolved");
        assert_eq!(ambiguous, 0, "F4: one candidate → not ambiguous");
        assert!(
            base.iter().any(|e| e.p == "calls" && e.a == [caller, dup]),
            "F4: Self::dup() should resolve to Foo::dup, got: {base:?}"
        );
    }

    // ─── T4 transitive reachability (G, H) ────────────────────────

    #[test]
    fn t4_g_transitive_test_reachability_through_resolved_self_calls() {
        // Case G: test_t -> A::a -> A::b -> A::c. All calls are typed
        // self-receiver hints that resolve. test_reachability (via
        // derive_all) must cover a, b, AND c.
        let a = "rust:app::a::A::a";
        let b = "rust:app::a::A::b";
        let c = "rust:app::a::A::c";
        let test = "rust:app#test:a::test_t";
        let mut base = vec![];
        base.extend(method_def("src/a.rs", a));
        base.extend(method_def("src/a.rs", b));
        base.extend(method_def("src/a.rs", c));
        base.push(tested(a, test));
        base.push(Edge::base("calls", &[a, "@method:A:b"], "src/a.rs"));
        base.push(Edge::base("calls", &[b, "@method:A:c"], "src/a.rs"));
        // Canonicalize first (as the sync pipeline does), then derive.
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(unresolved, 0, "Case G: all calls should resolve");
        assert_eq!(ambiguous, 0, "Case G: no ambiguity");
        let derived = derive_all(&base);
        let reaches: BTreeSet<String> = derived
            .iter()
            .filter(|e| e.p == "test_reaches" && e.a[0] == test)
            .map(|e| e.a[1].clone())
            .collect();
        assert!(
            reaches.contains(a),
            "Case G: reachability must cover a, got: {reaches:?}"
        );
        assert!(
            reaches.contains(b),
            "Case G: reachability must cover b, got: {reaches:?}"
        );
        assert!(
            reaches.contains(c),
            "Case G: reachability must cover c (transitive), got: {reaches:?}"
        );
    }

    #[test]
    fn t4_h_negative_control_unresolvable_call_stops_reachability() {
        // Case H: same fixture but a->b is unresolvable (bare hint, two
        // candidates). Reachability must stop at a — b and c are NOT
        // reached. This demonstrates why the original bug (dropping all
        // self-receiver calls) produced false zeros.
        let a = "rust:app::a::A::a";
        let b1 = "rust:app::a::A::b";
        let b2 = "rust:app::b::B::b";
        let c = "rust:app::a::A::c";
        let test = "rust:app#test:a::test_t";
        let mut base = vec![];
        base.extend(method_def("src/a.rs", a));
        base.extend(method_def("src/a.rs", b1));
        base.extend(method_def("src/b.rs", b2));
        base.extend(method_def("src/a.rs", c));
        base.push(imports("rust:app::a", "rust:app::b"));
        base.push(tested(a, test));
        // a -> b is BARE (no receiver type) → unresolved (D4), dropped
        base.push(Edge::base("calls", &[a, "@method:b"], "src/a.rs"));
        // b -> c would be transitive, but since a->b is dropped, c is
        // unreachable. Add the edge anyway to prove the point.
        base.push(Edge::base("calls", &[b1, "@method:A:c"], "src/a.rs"));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(unresolved, 1, "Case H: the bare a->b hint is unresolved");
        assert_eq!(
            ambiguous, 0,
            "Case H: the typed b->c edge still resolves, so nothing is ambiguous"
        );
        let derived = derive_all(&base);
        let reaches: BTreeSet<String> = derived
            .iter()
            .filter(|e| e.p == "test_reaches" && e.a[0] == test)
            .map(|e| e.a[1].clone())
            .collect();
        assert!(
            reaches.contains(a),
            "Case H: reachability must cover a, got: {reaches:?}"
        );
        assert!(
            !reaches.contains(b1),
            "Case H: reachability must NOT cover b (a->b unresolved), got: {reaches:?}"
        );
        assert!(
            !reaches.contains(c),
            "Case H: reachability must NOT cover c (transitive gap), got: {reaches:?}"
        );
    }

    // ─── T4 integration fixture (I) ───────────────────────────────

    #[test]
    fn t4_i_integration_downstream_consumer_reach_parity() {
        // Case I: replicate the downstream-consumer shape. An impl method
        // calls `self.get_player_combatants()` where the same leaf is
        // defined on 2+ types across modules. Plus the reach parity
        // invariant:
        //   test_reaches(get_player_combatants) >= test_reaches(next_alive_enemy_id)
        // using those exact function names. No hard-coded counts.
        let caller = "rust:game::combat::CombatantList::resolve_target";
        let gpc_combat = "rust:game::combat::CombatantList::get_player_combatants";
        let gpc_party = "rust:game::party::PartyRoster::get_player_combatants";
        let nae = "rust:game::combat::CombatantList::next_alive_enemy_id";
        let test = "rust:game#test:combat::test_resolve";

        let mut base = vec![];
        base.extend(method_def("src/combat.rs", caller));
        base.extend(method_def("src/combat.rs", gpc_combat));
        base.extend(method_def("src/party.rs", gpc_party));
        base.extend(method_def("src/combat.rs", nae));
        // cross-module import so both get_player_combatants candidates
        // are visible
        base.push(imports("rust:game::combat", "rust:game::party"));
        // The test directly exercises `resolve_target` and
        // `next_alive_enemy_id`.
        base.push(tested(caller, test));
        base.push(tested(nae, test));
        // resolve_target calls self.get_player_combatants() — typed hint
        // `CombatantList` must disambiguate to the combat module's def.
        base.push(Edge::base(
            "calls",
            &[caller, "@method:CombatantList:get_player_combatants"],
            "src/combat.rs",
        ));
        // get_player_combatants calls next_alive_enemy_id via self
        base.push(Edge::base(
            "calls",
            &[gpc_combat, "@method:CombatantList:next_alive_enemy_id"],
            "src/combat.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(unresolved, 0, "Case I: no unresolved expected");
        assert_eq!(ambiguous, 0, "Case I: typed hints disambiguate");
        // Verify the typed hint resolved to the combat module's def, not party's
        assert!(
            base.iter()
                .any(|e| e.p == "calls" && e.a == [caller, gpc_combat]),
            "Case I: resolve_target -> CombatantList::get_player_combatants must exist, \
             got: {base:?}"
        );
        assert!(
            !base
                .iter()
                .any(|e| e.p == "calls" && e.a == [caller, gpc_party]),
            "Case I: must NOT resolve to PartyRoster::get_player_combatants, got: {base:?}"
        );
        let derived = derive_all(&base);
        let reaches: BTreeSet<String> = derived
            .iter()
            .filter(|e| e.p == "test_reaches" && e.a[0] == test)
            .map(|e| e.a[1].clone())
            .collect();
        // Reach parity invariant:
        //   test_reaches(get_player_combatants) >= test_reaches(next_alive_enemy_id)
        // Both are directly tested, and gpc is transitively reached from
        // resolve_target. The invariant holds as a set-containment check.
        let gpc_reached = reaches
            .iter()
            .any(|f| f.ends_with("::get_player_combatants") && f.starts_with("rust:game::combat"));
        let nae_reached = reaches
            .iter()
            .any(|f| f.ends_with("::next_alive_enemy_id") && f.starts_with("rust:game::combat"));
        assert!(
            gpc_reached,
            "Case I: test_reaches(get_player_combatants) must be true, got: {reaches:?}"
        );
        assert!(
            nae_reached,
            "Case I: test_reaches(next_alive_enemy_id) must be true, got: {reaches:?}"
        );
        // Parity: if next_alive_enemy_id is reached, get_player_combatants
        // must also be reached (it is a transitive predecessor in the
        // call chain). The invariant: gpc_reached >= nae_reached.
        assert!(
            gpc_reached || !nae_reached,
            "Case I: reach parity violated — next_alive_enemy_id reached \
             but get_player_combatants not, got: {reaches:?}"
        );
        // Exact-name assertions using the fixture function names.
        assert!(
            reaches.contains(gpc_combat),
            "Case I: test_reaches must contain the combat get_player_combatants, \
             got: {reaches:?}"
        );
        assert!(
            reaches.contains(nae),
            "Case I: test_reaches must contain next_alive_enemy_id, got: {reaches:?}"
        );
    }

    // ─── resolver soundness: no guessed edges (C6, C7, D4, D5) ─────

    fn calls_edges(base: &[Edge]) -> Vec<&Vec<String>> {
        args_of(base, "calls")
    }

    #[test]
    fn c6_bare_call_never_resolves_to_a_sibling_method_of_the_enclosing_impl() {
        // `impl LogEntry { fn new() { serde_json::Map::new() } }` used to
        // leave the bare hint `new`, and the caller-module prefix rule made
        // LogEntry's own `new` visible: a false self-loop.
        let caller = "rust:app::log::LogEntry::new";
        let mut base = method_def("src/log.rs", caller);
        base.push(Edge::base("calls", &[caller, "new"], "src/log.rs"));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert!(
            calls_edges(&base).is_empty(),
            "C6: bare `new` must not self-loop onto LogEntry::new, got: {base:?}"
        );
        assert_eq!((unresolved, ambiguous), (1, 0));
    }

    #[test]
    fn c6_bare_imported_helper_inside_an_impl_resolves_to_the_free_function() {
        let caller = "rust:app::m::Foo::run";
        let sibling = "rust:app::m::Foo::helper";
        let free = "rust:app::ext::helper";
        let mut base = method_def("src/m.rs", caller);
        base.extend(method_def("src/m.rs", sibling));
        base.push(defines("src/ext.rs", free));
        base.push(imports("rust:app::m", "rust:app::ext"));
        base.push(Edge::base("calls", &[caller, "helper"], "src/m.rs"));
        let _ = canonicalize_function_edges(&mut base);
        assert_eq!(
            calls_edges(&base),
            vec![&vec![caller.to_string(), free.to_string()]],
            "C6: imported `helper()` is ext::helper, never Foo::helper"
        );
    }

    #[test]
    fn c6_scoped_foreign_type_hint_does_not_resolve_to_the_callers_type() {
        // `OpenOptions::new()` inside `impl CapsuleStorage` now arrives as a
        // typed hint; no project type is named `OpenOptions`.
        let caller = "rust:app::capsule::CapsuleStorage::save";
        let own_new = "rust:app::capsule::CapsuleStorage::new";
        let mut base = method_def("src/capsule.rs", caller);
        base.extend(method_def("src/capsule.rs", own_new));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:std::fs::OpenOptions:new"],
            "src/capsule.rs",
        ));
        let (unresolved, _, _) = canonicalize_function_edges(&mut base);
        assert!(calls_edges(&base).is_empty(), "got: {base:?}");
        assert_eq!(unresolved, 1);
    }

    #[test]
    fn c7_fast_path_compares_the_raw_callee_not_the_stripped_hint() {
        // An unqualified identity `b` equals the hint-stripped callee of
        // `@method:b`; the fast path kept the raw hint, which the rebuild's
        // tested_by target check then rejects for the whole graph.
        let test = "rust:app::tests::t";
        let mut base = vec![
            defines("src/b.rs", "b"),
            Edge::base("defines_method", &["src/b.rs", "b"], "src/b.rs"),
            Edge::base("file_type", &["src/b.rs", "production"], "src/b.rs"),
            tested("@method:b", test),
        ];
        let _ = canonicalize_function_edges(&mut base);
        assert!(
            !base
                .iter()
                .any(|edge| edge.a.iter().any(|arg| arg.starts_with("@method:"))),
            "C7: a raw `@method:` hint survived canonicalization: {base:?}"
        );
    }

    #[test]
    fn d4_bare_method_hint_on_unknown_receiver_is_not_resolved_by_name() {
        // `.is_empty()` on a String must not become a call to the one
        // project method that happens to be named `is_empty`.
        let caller = "rust:app::report::render";
        let only = "rust:app::report::UnitMap::is_empty";
        let mut base = method_def("src/report.rs", caller);
        base.extend(method_def("src/report.rs", only));
        base.push(imports("rust:app::report", "rust:app::report"));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:is_empty"],
            "src/report.rs",
        ));
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert!(calls_edges(&base).is_empty(), "D4: guessed edge: {base:?}");
        assert_eq!((unresolved, ambiguous), (1, 0), "D4: counted as unresolved");
    }

    #[test]
    fn d5_typed_hint_for_an_invisible_type_is_not_resolved() {
        // `use reqwest::Client; let c = Client::new(); c.get()` must not bind
        // to a project `net::Client::get` the caller never imported.
        let caller = "rust:app::fetch::run";
        let get = "rust:app::net::Client::get";
        let mut base = method_def("src/fetch.rs", caller);
        base.extend(method_def("src/net.rs", get));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:Client:get"],
            "src/fetch.rs",
        ));
        let (unresolved, _, _) = canonicalize_function_edges(&mut base);
        assert!(
            calls_edges(&base).is_empty(),
            "D5: invisible type: {base:?}"
        );
        assert_eq!(unresolved, 1);
    }

    #[test]
    fn d5_typed_hint_resolves_when_the_type_is_imported_or_local() {
        let get = "rust:app::net::Client::get";
        // Imported module.
        let caller = "rust:app::fetch::run";
        let mut base = method_def("src/fetch.rs", caller);
        base.extend(method_def("src/net.rs", get));
        base.push(imports("rust:app::fetch", "rust:app::net"));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:Client:get"],
            "src/fetch.rs",
        ));
        let _ = canonicalize_function_edges(&mut base);
        assert_eq!(
            calls_edges(&base),
            vec![&vec![caller.to_string(), get.to_string()]]
        );
        // Same module, free-function caller.
        let local = "rust:app::net::download";
        let mut base = method_def("src/net.rs", local);
        base.extend(method_def("src/net.rs", get));
        base.push(Edge::base(
            "calls",
            &[local, "@method:Client:get"],
            "src/net.rs",
        ));
        let _ = canonicalize_function_edges(&mut base);
        assert_eq!(
            calls_edges(&base),
            vec![&vec![local.to_string(), get.to_string()]]
        );
    }

    #[test]
    fn d5_self_hint_resolves_across_impl_blocks_of_the_same_type_only() {
        // `self.y()` in `impl Foo` in `a` reaches an `impl Foo` block in `b`
        // only when `b`'s `Foo` is `a::Foo` (`use crate::a::Foo;`, recorded
        // as `impl_of`). A `Foo` that `b` defines itself is another type.
        let caller = "rust:app::a::Foo::x";
        let target = "rust:app::b::Foo::y";
        let fixture = |same_type: bool| {
            let mut base = method_def("src/a.rs", caller);
            base.extend(method_def("src/b.rs", target));
            if same_type {
                base.push(Edge::base(
                    "impl_of",
                    &["rust:app::b::Foo", "rust:app::a::Foo"],
                    "src/b.rs",
                ));
            }
            base.push(Edge::base("calls", &[caller, "@method:Foo:y"], "src/a.rs"));
            let _ = canonicalize_function_edges(&mut base);
            base
        };
        assert_eq!(
            calls_edges(&fixture(true)),
            vec![&vec![caller.to_string(), target.to_string()]]
        );
        assert!(calls_edges(&fixture(false)).is_empty());
    }

    #[test]
    fn module_path_hint_binds_only_to_a_function_of_a_named_module() {
        // The extractor resolved `helpers::build()` to the absolute child
        // module and `std::fs::write()` to `@extern:`. Neither may fall
        // back to a same-named project function.
        let caller = "rust:app::sync::write";
        let build = "rust:app::sync::helpers::build";
        let mut base = vec![
            defines("src/sync.rs", caller),
            defines("src/h.rs", build),
            defines("src/fs.rs", "rust:app::fs::write"),
        ];
        for hint in [
            "@extern:std::fs:write",
            "@path:rust:app::sync::helpers:build",
            // A module that does not exist names nothing, even though
            // `rust:app::fs::write` ends in the same spelling.
            "@path:rust:app::sync::fs:write",
        ] {
            base.push(Edge::base("calls", &[caller, hint], "src/sync.rs"));
        }
        let (unresolved, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert_eq!(
            calls_edges(&base),
            vec![&vec![caller.to_string(), build.to_string()]]
        );
        assert_eq!((unresolved, ambiguous), (2, 0));
    }

    #[test]
    fn module_path_hint_follows_a_pub_use_and_never_a_bare_descendant() {
        let caller = "rust:app#bin:app::main";
        let target = "rust:app::hook::post::run_post_check";
        let hidden = "rust:app::hook::inner::exit";
        let mut base = vec![
            defines("src/main.rs", caller),
            defines("src/hook/post.rs", target),
            defines("src/hook/mod.rs", hidden),
            Edge::base(
                "reexports",
                &["rust:app::hook", "rust:app::hook::post", "run_post_check"],
                "src/hook/mod.rs",
            ),
            Edge::base(
                "calls",
                &[caller, "@path:rust:app::hook:run_post_check"],
                "src/main.rs",
            ),
            Edge::base(
                "calls",
                &[caller, "@path:rust:app::hook:exit"],
                "src/main.rs",
            ),
        ];
        let _ = canonicalize_function_edges(&mut base);
        assert_eq!(
            calls_edges(&base),
            vec![&vec![caller.to_string(), target.to_string()]]
        );
    }

    #[test]
    fn module_path_hint_with_two_existing_candidates_is_ambiguous() {
        // A glob import can make a path name two modules; both defining the
        // function is not resolved by preference.
        let caller = "rust:app::a::tests::t";
        let mut base = vec![
            defines("src/a.rs", caller),
            defines("src/a.rs", "rust:app::a::tests::config::load"),
            defines("src/a.rs", "rust:app::a::config::load"),
            Edge::base(
                "calls",
                &[
                    caller,
                    "@path:rust:app::a::config|rust:app::a::tests::config:load",
                ],
                "src/a.rs",
            ),
        ];
        let (_, ambiguous, _) = canonicalize_function_edges(&mut base);
        assert!(calls_edges(&base).is_empty());
        assert_eq!(ambiguous, 1);
    }

    #[test]
    fn d5_a_fully_qualified_receiver_is_its_own_visibility_evidence() {
        // `phronesis_rhai::RhaiFactProvider::new()` with no `use`: the written
        // path names the type, with the crate's `-` written as `_`.
        let caller = "rust:app::provider::assert_facts";
        let target = "rust:phronesis-rhai::RhaiFactProvider::evaluate";
        let mut base = method_def("src/provider.rs", caller);
        base.extend(method_def("src/lib.rs", target));
        base.push(Edge::base(
            "calls",
            &[caller, "@method:phronesis_rhai::RhaiFactProvider:evaluate"],
            "src/provider.rs",
        ));
        let _ = canonicalize_function_edges(&mut base);
        assert_eq!(
            calls_edges(&base),
            vec![&vec![caller.to_string(), target.to_string()]]
        );
    }

    #[test]
    fn an_absolute_receiver_follows_a_type_reexport_and_an_impl_elsewhere() {
        // `use phr::ReteNetwork;` names the crate-root re-export of
        // `network::ReteNetwork`; `impl EpistemeMcp` in `server_persistence`
        // names `server::EpistemeMcp` through a `use` (`impl_of`).
        let caller = "rust:app::run";
        let add_rule = "rust:phr::network::ReteNetwork::add_rule";
        let autoload = "rust:app::server_persistence::EpistemeMcp::autoload";
        let unrelated = "rust:app::other::EpistemeMcp::autoload2";
        let mut base = method_def("src/lib.rs", caller);
        base.extend(method_def("src/network.rs", add_rule));
        base.extend(method_def("src/server_persistence.rs", autoload));
        base.extend(method_def("src/other.rs", unrelated));
        base.push(Edge::base(
            "reexports",
            &["rust:phr", "rust:phr::network", "ReteNetwork"],
            "src/lib.rs",
        ));
        base.push(Edge::base(
            "impl_of",
            &[
                "rust:app::server_persistence::EpistemeMcp",
                "rust:app::server::EpistemeMcp",
            ],
            "src/server_persistence.rs",
        ));
        for hint in [
            "@method:rust:phr::ReteNetwork:add_rule",
            "@method:rust:app::server::EpistemeMcp:autoload",
            // `other`'s same-named type has no `impl_of`: it is not it.
            "@method:rust:app::server::EpistemeMcp:autoload2",
        ] {
            base.push(Edge::base("calls", &[caller, hint], "src/lib.rs"));
        }
        let _ = canonicalize_function_edges(&mut base);
        assert_eq!(
            calls_edges(&base),
            vec![
                &vec![caller.to_string(), add_rule.to_string()],
                &vec![caller.to_string(), autoload.to_string()]
            ]
        );
    }
}
