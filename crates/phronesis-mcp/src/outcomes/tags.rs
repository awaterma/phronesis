//! The `outcome:*` journal tag vocabulary.
//!
//! Kept apart from derivation so the journey journal (compaction retention)
//! and `outcomes::derive` (signal derivation) both read one parser without
//! depending on each other.

/// A neutral derived entry: same `(predicate, args)` shape the old
/// `LedgerEntry` carried, recovered from a journal record's outcome tags.
/// Order in the returned vec is append-order — `signals_from` relies on
/// "latest of each kind wins" iterating in reverse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedEntry {
    pub predicate: String,
    pub args: Vec<String>,
}

/// One `outcome:*` journal tag, parsed. This is the **single** outcome-tag
/// vocabulary: `entries_from` (derivation), `signal_key` (compaction
/// retention) and `is_grounded_outcome_tag` all read it, so the three cannot
/// drift apart. `outcome:compile_unknown` (Task 4 decision) and any tag this
/// enum does not name parse to `None`: an unknown run produced no evidence,
/// so it neither grounds a signal nor clobbers an earlier grounded result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutcomeTag<'a> {
    Build { passed: bool },
    Test { passed: bool },
    Proof { property: &'a str, passed: bool },
    ProofRun { status: &'static str },
    BugCaught { id: &'a str },
}

impl<'a> OutcomeTag<'a> {
    pub(crate) fn parse(tag: &'a str) -> Option<Self> {
        match tag {
            "outcome:compile_ok" => Some(Self::Build { passed: true }),
            "outcome:compile_error" => Some(Self::Build { passed: false }),
            "outcome:test_pass" => Some(Self::Test { passed: true }),
            "outcome:test_fail" => Some(Self::Test { passed: false }),
            "outcome:proof_run_fail" => Some(Self::ProofRun { status: "failed" }),
            "outcome:proof_run_inconclusive" => Some(Self::ProofRun {
                status: "inconclusive",
            }),
            _ => {
                if let Some(property) = tag.strip_prefix("outcome:proof_pass:") {
                    Some(Self::Proof {
                        property,
                        passed: true,
                    })
                } else if let Some(property) = tag.strip_prefix("outcome:proof_fail:") {
                    Some(Self::Proof {
                        property,
                        passed: false,
                    })
                } else {
                    tag.strip_prefix("outcome:bug_caught:")
                        .map(|id| Self::BugCaught { id })
                }
            }
        }
    }

    /// The `(predicate, args)` shape `signals_from` consumes.
    pub(crate) fn entry(self, subject: &str) -> DerivedEntry {
        let (predicate, args): (&str, Vec<&str>) = match self {
            Self::Build { passed } => ("build_outcome", vec![if passed { "pass" } else { "fail" }]),
            // synthetic counts: passed, failed, total — the shape signals_from reads.
            Self::Test { passed: true } => ("test_outcome", vec!["1", "0", "1"]),
            Self::Test { passed: false } => ("test_outcome", vec!["0", "1", "1"]),
            Self::Proof { property, passed } => (
                "proof_outcome",
                vec![property, if passed { "passed" } else { "failed" }],
            ),
            Self::ProofRun { status } => ("proof_run_outcome", vec![status]),
            Self::BugCaught { id } => ("bug_check_outcome", vec![id, "fixed"]),
        };
        DerivedEntry {
            predicate: predicate.to_string(),
            args: std::iter::once(subject)
                .chain(args)
                .map(str::to_string)
                .collect(),
        }
    }

    /// The latest-wins slot this tag's entry occupies in `signals_from`.
    pub(crate) fn key(self) -> SignalKey<'a> {
        match self {
            Self::Build { .. } => SignalKey::Build,
            Self::Test { .. } => SignalKey::Test,
            Self::Proof { property, .. } => SignalKey::Proof(property),
            Self::ProofRun { .. } => SignalKey::ProofRun,
            Self::BugCaught { id } => SignalKey::Bug(id),
        }
    }
}

/// A slot `signals_from` reads "latest wins" from: the latest build, the
/// latest test run, the latest result per proof property, the latest
/// run-level proof marker, and the latest check per bug id. The signals a
/// subject's entries yield are a function of the latest carrier of each key
/// (and, for proof, of the relative order of each property's latest result
/// and the latest run marker) — so retaining exactly those records, in
/// order, preserves every signal. Journal compaction relies on this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SignalKey<'a> {
    Build,
    Test,
    Proof(&'a str),
    ProofRun,
    Bug(&'a str),
}

/// The latest-wins slot `tag` feeds in derivation, or `None` when the tag
/// carries no grounded signal (non-outcome tags, `outcome:compile_unknown`,
/// unrecognized `outcome:*` tags).
pub fn signal_key(tag: &str) -> Option<SignalKey<'_>> {
    OutcomeTag::parse(tag).map(OutcomeTag::key)
}
