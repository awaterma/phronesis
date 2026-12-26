//! Unified drift detection across corpora. See
//! `docs/specs/SPEC-drift-consolidation.md`.

pub mod registry;
pub mod render;
pub mod types;

pub use registry::{
    BindingDrift, CodeDriftProbe, CodeDriftStatus, DEFAULT_LIMIT, MAX_LIMIT, NoGraphProbe,
    SourceInputs, run_all, run_all_with_probe, run_source, run_source_with_probe,
};
pub use render::{render_json, render_table};
pub use types::{
    AggregateReport, Availability, Category, DriftItem, DriftReport, Evidence, Family,
    MissingReason, Source, Totals, Verdict, uncovered_count,
};
