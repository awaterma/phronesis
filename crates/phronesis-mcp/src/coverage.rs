//! Per-test coverage evidence.
//!
//! The implementation lives in the `phronesis-coverage` crate. This module
//! keeps its public paths, and binds the entry points that need language
//! packs to the packs this binary ships and the project installs.

pub use phronesis_coverage::{
    COVERAGE_FORMAT, CoverageIndex, HitRecord, collect_java, collect_js, collect_lua,
    collect_swift, import, jacoco, pytest, store,
};

/// The `collect` surface of `phronesis-coverage`, bound to language packs.
pub mod collect {
    use anyhow::Result;
    use phronesis_coverage::HitRecord;
    use phronesis_coverage::collect as core;
    use std::path::Path;

    use crate::language_packs::selection_provider::LanguagePackSelectionProvider;

    pub use phronesis_coverage::collect::{
        LlvmCovDocument, check_clean_tree, dirty_tracked_paths, leaf_ident, list_tests,
        read_document, repo_rel, run_isolated, write_export,
    };

    /// Convert already-collected llvm-cov JSON exports into per-test hit
    /// records.
    pub fn collect_from_documents(
        root: &Path,
        revision: &str,
        docs: &[(String, LlvmCovDocument)],
    ) -> Result<Vec<HitRecord>> {
        core::collect_from_documents_with_provider(
            root,
            revision,
            docs,
            &LanguagePackSelectionProvider,
        )
    }
}

/// The `hydrate` surface of `phronesis-coverage`, bound to language packs.
pub mod hydrate {
    use phronesis_coverage::hydrate as core;

    use crate::language_packs::selection_provider::LanguagePackSelectionProvider;

    pub use phronesis_coverage::hydrate::{
        CoverageFact, EditedFile, Hydration, HydrationInput, RELATIONS,
    };

    /// The coverage facts for this event.
    pub fn facts_for_event(input: &HydrationInput) -> anyhow::Result<Vec<CoverageFact>> {
        core::facts_for_event_with_provider(input, &LanguagePackSelectionProvider)
    }

    /// Derive this event's coverage facts and report store corruption.
    pub fn hydrate(input: &HydrationInput) -> anyhow::Result<Hydration> {
        core::hydrate_with_provider(input, &LanguagePackSelectionProvider)
    }
}

/// The `language` surface of `phronesis-coverage`, bound to language packs.
pub mod language {
    pub use phronesis_coverage::language::{
        CoverageLanguage, FunctionSitesForPath, LANGUAGES, RenderCommandWithTool, java,
        language_for_path, language_for_test_id, lua, python, rust, swift, typescript,
    };

    /// Go coverage, using the installed Go graph pack.
    pub mod go {
        use std::path::Path;

        use anyhow::Result;
        use phronesis_coverage::language::go as core;
        use phronesis_coverage::region_map::FunctionSite;

        use crate::language_packs::selection_provider::LanguagePackSelectionProvider;

        pub use core::{LANGUAGE, region_item};

        /// Function sites of a Go file, identified by the graph pack's
        /// declarations.
        pub fn function_sites(root: &Path, file: &str, source: &str) -> Result<Vec<FunctionSite>> {
            core::function_sites_with_provider(root, file, source, &LanguagePackSelectionProvider)
        }
    }
}

/// The `lcov` surface of `phronesis-coverage`, bound to language packs.
pub mod lcov {
    use anyhow::Result;
    use phronesis_coverage::HitRecord;
    use phronesis_coverage::lcov as core;
    use std::path::Path;

    use crate::language_packs::selection_provider::LanguagePackSelectionProvider;

    pub use phronesis_coverage::lcov::{
        LcovDirSummary, LcovFile, LcovOptions, LcovSource, Manifest, Relativized, hit_sites,
        manifest_source_path, parse_lcov, relativize, report_paths,
    };

    /// Attribute already-parsed per-test line hits to function regions.
    pub fn records_from_sources(
        root: &Path,
        sources: Vec<(String, Vec<LcovSource>)>,
        tool: &str,
        revision: &str,
    ) -> Result<(Vec<HitRecord>, LcovDirSummary)> {
        core::records_from_sources_with_provider(
            root,
            sources,
            tool,
            revision,
            &LanguagePackSelectionProvider,
        )
    }

    /// Records from a directory of per-test lcov reports.
    pub fn records_from_lcov_dir(
        root: &Path,
        dir: &Path,
        tool: &str,
        revision: &str,
    ) -> Result<(Vec<HitRecord>, LcovDirSummary)> {
        core::records_from_lcov_dir_with_provider(
            root,
            dir,
            tool,
            revision,
            &LanguagePackSelectionProvider,
        )
    }

    /// [`records_from_lcov_dir`] with an explicit test id or workspace prefix.
    pub fn records_from_lcov_dir_with_options(
        root: &Path,
        dir: &Path,
        tool: &str,
        revision: &str,
        options: &LcovOptions,
    ) -> Result<(Vec<HitRecord>, LcovDirSummary)> {
        core::records_from_lcov_dir_with_options_and_provider(
            root,
            dir,
            tool,
            revision,
            options,
            &LanguagePackSelectionProvider,
        )
    }
}

/// The `region_map` surface of `phronesis-coverage`, bound to language packs.
pub mod region_map {
    use anyhow::Result;
    use phronesis_coverage::region_map as core;
    use std::path::Path;

    use crate::language_packs::selection_provider::LanguagePackSelectionProvider;

    pub use phronesis_coverage::region_map::{
        BranchSite, ChangedRegions, FunctionSite, MAX_REGION_ID_BYTES, REGION_MAP_MAX_BYTES,
        branch_region_id, changed_regions, extract_branch_sites, extract_function_sites,
        extract_function_sites_for, file_region_id, file_segment, function_region_id,
        is_qualified_region_id, python_function_sites, reference_matches, repo_relative_path,
    };

    /// Function sites with repository context, needed for Go module and
    /// receiver identities.
    pub fn extract_function_sites_in(
        root: &Path,
        file: &str,
        source: &str,
    ) -> Result<Vec<FunctionSite>> {
        core::extract_function_sites_in_with_provider(
            root,
            file,
            source,
            &LanguagePackSelectionProvider,
        )
    }

    /// Root-aware changed regions, used by selection and hook hydration.
    pub fn changed_regions_in(
        root: &Path,
        file: &str,
        old: &str,
        new: &str,
    ) -> Result<ChangedRegions> {
        core::changed_regions_in_with_provider(root, file, old, new, &LanguagePackSelectionProvider)
    }
}

/// The `select` surface of `phronesis-coverage`, bound to language packs.
pub mod select {
    use anyhow::Result;
    use phronesis_coverage::select as core;
    use std::path::Path;

    use crate::language_packs::selection_provider::LanguagePackSelectionProvider;

    pub use phronesis_coverage::select::{
        FileDiff, SelectedTest, Selection, changed_regions_from_diffs, render_json, render_table,
        to_json, working_tree_diffs,
    };

    /// Run selection against the coverage store, the graph store, and the
    /// working-tree diff.
    pub fn select(root: &Path, change_override: Option<&str>) -> Result<Selection> {
        core::select_with_provider(root, change_override, &LanguagePackSelectionProvider)
    }
}
