//! Per-test coverage evidence: collection, import, region mapping,
//! demand-gated hydration and change-based test selection
//! (`SPEC-coverage-evidence.md`).
//!
//! Language packs are a host concern. Functions that need them come in two
//! forms: `*_with_provider` takes a [`PackSelectionProvider`], and the plain
//! name uses [`NoopPackSelectionProvider`].

pub mod collect;
pub mod collect_java;
pub mod collect_js;
pub mod collect_lua;
pub mod collect_swift;
pub mod hydrate;
pub mod import;
pub mod jacoco;
pub mod language;
pub mod lcov;
mod pack_provider;
pub mod pytest;
pub mod region_map;
pub mod select;
pub mod store;

pub use pack_provider::{
    NoopPackSelectionProvider, PackChangedSymbol, PackSelectionProvider, PackSelectionSnapshot,
};
pub use store::{COVERAGE_FORMAT, CoverageIndex, HitRecord};
