pub use phronesis_drift::{claude_md_drift, decision_store, memory_drift, wiki, wiki_drift};

pub mod action_log;
pub mod audit;
pub mod capsule;
pub mod catalogue;
pub mod change_set;
pub mod claude_hook;
pub mod clock_facts;
pub mod codex_hook;
pub mod context;
pub mod coverage;
pub mod doctor;
pub mod drift;
pub mod durable_migrate;
pub mod effect_observer;
pub(crate) use phronesis_syntax::fact_id;
pub mod git_log;
pub mod git_log_remote;
pub mod graph;
mod graph_audit;
pub mod hook;
pub(crate) mod hook_facts;
pub(crate) mod hook_logged;
pub mod init;
pub mod journey;
pub mod journey_cli;
pub mod language_packs;
pub mod lifecycle;
pub mod local_state;
pub mod migrate_extracted;
pub mod net;
pub mod outcomes;
pub mod payload_scrub;
pub mod predicate_provider;
pub mod properties;
pub mod rule_layers;
pub mod rules_file;
pub mod scrub_payload;
pub mod seal;
pub mod security;
pub mod server;
pub mod server_params;
pub(crate) mod server_persistence;
pub mod state;
pub mod stats;
pub mod test_evidence;
pub mod test_first;
pub mod work_calendar;
/// Syntax-aware fact extraction, re-exported from `phronesis-syntax`. Only the
/// names listed here are part of this crate's public surface.
pub mod syntax {
    pub use phronesis_syntax::{
        SyntaxFacts, extract, facts, parsed, python, python_imports, rust, swift, typescript,
    };
}

pub use phronesis_syntax::diff_extract;
