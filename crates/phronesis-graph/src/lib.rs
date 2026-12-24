//! Structural code-graph facts.
//!
//! Implements `docs/specs/SPEC-triple-store-rete.md` (rev 4): a durable,
//! gitignored graph of architectural relations at `.phronesis/graph.jsonl`,
//! rebuilt incrementally by the extractor on `PostToolUse` and hydrated into
//! the RETE network on `PreToolUse`.
//!
//! No engine changes are required: edges hydrate as ordinary
//! `Fact { predicate, args }` with the relation as the predicate.

pub mod binary_runs;
pub mod bindings;
pub mod cue;
pub mod data_contracts;
pub mod decisions;
pub mod derive;
pub mod extract;
pub mod helm3;
pub mod hydrate;
pub mod java;
pub mod json_extractor;
pub mod lua;
#[doc(hidden)]
pub mod mcp_support;
pub mod model;
pub mod ownership;
mod pack_provider;
pub mod python;
pub mod query;
pub mod resolve;
pub mod rhai;
mod rules_io;
mod safe_read;
pub mod store;
pub mod swift;
pub mod sync;
pub mod typescript;
pub mod unit;
pub mod yaml;

pub use model::Edge;
pub use pack_provider::{
    NoopPackGraphProvider, PackGraphProvider, PackGraphSnapshot, PackLoadError, PackSource,
};
