//! Arguments of `phr-mcp coverage`.

use std::path::PathBuf;

#[derive(clap::Subcommand, Debug)]
pub(super) enum CoverageCmd {
    /// Collect real coverage (cargo-llvm-cov, not tarpaulin) and import it.
    ///
    /// Normalizes llvm-cov JSON exports into per-test hit records validated
    /// against the region map, then imports them into the evidence store at
    /// the current HEAD revision. With `--bins`, runs each listed test
    /// binary's tests in isolation under coverage first (per-test attribution
    /// by isolation, SPEC §2/§8).
    ///
    /// Refuses when tracked files differ from HEAD (staged or unstaged;
    /// untracked files and `.phronesis/` state are ignored), since the
    /// evidence would carry a revision that did not produce it. Applies to
    /// `--from-dir` too: it stamps HEAD and reads region maps from the tree.
    ///
    /// `--tool pytest-cov` emits Python per-test lcov collection, `--tool
    /// js-cov` emits JavaScript/TypeScript per-test lcov collection under
    /// vitest, jest, or `node --test` (runner detected from `package.json`,
    /// `--runner` overrides), and `--tool lua-cov` emits Lua per-test lcov
    /// collection under busted and luacov (entries from the graph's
    /// defines_test ids); none of them run cargo.
    Collect {
        /// Select a collector tool (`pytest-cov` enables Python collection,
        /// `swift-cov` SwiftPM collection, `java-cov` Maven/Gradle
        /// collection, `js-cov` JavaScript/TypeScript collection,
        /// `lua-cov` Lua collection under busted/luacov).
        #[arg(long)]
        tool: Option<String>,
        /// Build runner override: `mvn` or `gradle` for `--tool java-cov`
        /// (detected from the build files when absent); `vitest`, `jest`,
        /// or `node` for `--tool js-cov` (detected from `package.json`).
        #[arg(long, value_parser = ["mvn", "gradle", "vitest", "jest", "node"])]
        runner: Option<String>,
        /// Print the collection script (pytest-cov / swift-cov / java-cov /
        /// js-cov / lua-cov) for a devcontainer.
        #[arg(long)]
        emit_script: bool,
        /// Output directory for per-test lcov / JaCoCo files.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Import llvm-cov JSON exports already collected under this dir
        /// (files named cov-<bin>-<test>.json) instead of running cargo.
        #[arg(long)]
        from_dir: Option<PathBuf>,
        /// Test binaries to run in isolation (e.g. coverage_hydrate,
        /// properties_hydrate). Defaults to the machinery test set.
        #[arg(long, value_delimiter = ',')]
        bins: Vec<String>,
        /// Collect even when tracked files differ from HEAD. In that case,
        /// warn and label the HEAD-stamped hits +unverified.
        #[arg(long)]
        allow_dirty: bool,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Import a normalized per-test coverage export into the evidence store.
    Import {
        /// Path to the export JSONL file or lcov directory.
        export: PathBuf,
        /// Input format.
        #[arg(long, default_value = "jsonl", value_parser = ["jsonl", "lcov-dir", "jacoco-dir"])]
        format: String,
        /// Evidence tool name (required for lcov-dir).
        #[arg(long)]
        tool: Option<String>,
        /// Identity for one isolated per-test LCOV report with empty TN (never a combined report).
        #[arg(long)]
        test_id: Option<String>,
        /// Explicit workspace prefix to strip from LCOV SF paths, e.g. my_workspace.
        #[arg(long)]
        workspace_prefix: Option<String>,
        /// Permit a dirty host tree for LCOV and JaCoCo directories. A dirty
        /// import marks hits +unverified. Manifest hashes must still match.
        #[arg(long)]
        allow_dirty: bool,
        /// Import without a manifest, marking evidence unverified.
        #[arg(long)]
        no_manifest: bool,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Select tests relevant to the current change (SPEC §7 / A6).
    ///
    /// Union of tests hitting changed regions (dynamic coverage store) and
    /// tests statically reaching changed functions (graph tested_by /
    /// test_reaches edges, joined through bin_reaches for tests that run a
    /// Cargo binary, when the graph is fresh). Each entry is labeled
    /// by evidence kind and carries its justifying regions.
    Select {
        /// Select by a specific change id (defaults to head:<short-sha>).
        #[arg(long)]
        change: Option<String>,
        /// Project root (defaults to current directory).
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit JSON instead of a human-readable table.
        #[arg(long)]
        json: bool,
    },
}
