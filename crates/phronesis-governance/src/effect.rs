//! Effect observations: what an external target durably did for one operation.
//!
//! An authorization judgment says an operation may happen. It is not evidence
//! that it did. This module holds the value types for that evidence and the
//! one fact shape rules join on:
//!
//! ```text
//! observed_effect(operation, binding, committed | rejected | no_effect | unavailable)
//! ```
//!
//! `binding` is the caller's digest of the exact operation, so a rule can
//! require that the approved, presented, and observed operation are the same
//! one by sharing the variable. The predicate is host-owned: hosts reserve
//! exactly [`OBSERVED_EFFECT_PREDICATE`] against extension and client facts
//! and assert it only from an [`EffectObserver`]. Nothing else is reserved,
//! so a project's own vocabulary beginning `effect_` (a game's
//! `effect_applied`) is untouched.
//!
//! Pure values and parsing only. Reaching the target is the host's concern.

use phr::Fact;
use serde::{Deserialize, Serialize};

/// The observation fact: `observed_effect(operation, binding, state)`.
pub const OBSERVED_EFFECT_PREDICATE: &str = "observed_effect";

/// True when `predicate` is the host-owned observation fact.
pub fn is_observation_predicate(predicate: &str) -> bool {
    predicate == OBSERVED_EFFECT_PREDICATE
}

/// Identity of one operation: its caller-chosen id and the digest that binds
/// every field of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationRef {
    /// Operation identifier, stable across retries.
    pub operation: String,
    /// Digest of the exact operation.
    pub binding: String,
}

/// What an authoritative read of the target showed for one operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectObservation {
    /// The target holds the effect; `receipt` identifies the original transition.
    Committed {
        /// Non-empty receipt recorded by the target.
        receipt: String,
    },
    /// The target definitively refused the operation.
    Rejected,
    /// The target was read and holds no record of the operation.
    NoEffect,
    /// The target could not be read. Never evidence for or against a commit.
    Unavailable {
        /// Why the read produced no answer.
        reason: String,
    },
}

impl EffectObservation {
    /// The third argument of the `observed_effect` fact.
    pub fn state(&self) -> &'static str {
        match self {
            Self::Committed { .. } => "committed",
            Self::Rejected => "rejected",
            Self::NoEffect => "no_effect",
            Self::Unavailable { .. } => "unavailable",
        }
    }

    /// The receipt, for a committed observation only.
    pub fn receipt(&self) -> Option<&str> {
        match self {
            Self::Committed { receipt } => Some(receipt),
            _ => None,
        }
    }

    /// The reason, for an unavailable observation only.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Unavailable { reason } => Some(reason),
            _ => None,
        }
    }

    fn unavailable(reason: impl Into<String>) -> Self {
        Self::Unavailable {
            reason: reason.into(),
        }
    }

    /// Parse an observer's reply: `{"outcome": "...", "receipt": "..."}`.
    ///
    /// Anything that is not a well-formed answer is [`Self::Unavailable`]:
    /// invalid JSON, an unknown outcome, or `committed` without a non-empty
    /// receipt. A reply can therefore never be read as a commit by default.
    pub fn parse_reply(reply: &str) -> Self {
        #[derive(Deserialize)]
        struct Reply {
            outcome: String,
            #[serde(default)]
            receipt: Option<String>,
        }
        let parsed: Reply = match serde_json::from_str(reply) {
            Ok(parsed) => parsed,
            Err(error) => return Self::unavailable(format!("reply is not valid JSON: {error}")),
        };
        match (parsed.outcome.as_str(), parsed.receipt) {
            ("committed", Some(receipt)) if !receipt.is_empty() => Self::Committed { receipt },
            ("committed", _) => Self::unavailable("committed reply carries no receipt"),
            ("rejected", _) => Self::Rejected,
            ("no_effect", _) => Self::NoEffect,
            (other, _) => Self::unavailable(format!("unknown outcome `{other}`")),
        }
    }
}

/// A host-supplied reader of one target's durable state.
///
/// Implementations query the target for the named operation. They do not
/// consult the executor's reply, and they report a failed read as
/// [`EffectObservation::Unavailable`] instead of guessing.
pub trait EffectObserver {
    /// Stable identifier; becomes the fact's `source` as `observer:<name>`.
    fn name(&self) -> &str;
    /// Read the target's state for `operation`.
    fn observe(&self, operation: &OperationRef) -> EffectObservation;
}

/// Id of the single `observed_effect` fact an observer holds for an operation.
/// A later observation replaces the earlier one under the same id.
pub fn observation_fact_id(observer: &str, operation: &OperationRef) -> String {
    format!(
        "observed-effect:{observer}:{}:{}",
        operation.operation, operation.binding
    )
}

/// The host fact recording `observation` of `operation` by `observer`.
pub fn observation_fact(
    observer: &str,
    operation: &OperationRef,
    observation: &EffectObservation,
    timestamp: u64,
) -> Fact {
    Fact {
        id: observation_fact_id(observer, operation),
        predicate: OBSERVED_EFFECT_PREDICATE.to_string(),
        args: vec![
            operation.operation.clone(),
            operation.binding.clone(),
            observation.state().to_string(),
        ],
        timestamp,
        source: Some(format!("observer:{observer}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn operation() -> OperationRef {
        OperationRef {
            operation: "r1".to_string(),
            binding: "b1".to_string(),
        }
    }

    #[test]
    fn well_formed_replies_parse_to_their_outcome() {
        assert_eq!(
            EffectObservation::parse_reply(r#"{"outcome":"committed","receipt":"x"}"#),
            EffectObservation::Committed {
                receipt: "x".to_string()
            }
        );
        assert_eq!(
            EffectObservation::parse_reply(r#"{"outcome":"rejected"}"#),
            EffectObservation::Rejected
        );
        assert_eq!(
            EffectObservation::parse_reply(r#"{"outcome":"no_effect","receipt":null}"#),
            EffectObservation::NoEffect
        );
    }

    #[test]
    fn anything_else_is_unavailable_and_never_committed() {
        for reply in [
            "",
            "committed",
            "[]",
            r#"{"receipt":"x"}"#,
            r#"{"outcome":"COMMITTED","receipt":"x"}"#,
            r#"{"outcome":"committed"}"#,
            r#"{"outcome":"committed","receipt":""}"#,
            r#"{"outcome":"committed","receipt":7}"#,
        ] {
            let seen = EffectObservation::parse_reply(reply);
            assert_eq!(seen.state(), "unavailable", "{reply}");
            assert!(seen.receipt().is_none(), "{reply}");
            assert!(seen.reason().is_some_and(|r| !r.is_empty()), "{reply}");
        }
    }

    #[test]
    fn the_fact_binds_operation_binding_and_state_under_one_id() {
        let committed = EffectObservation::Committed {
            receipt: "x".to_string(),
        };
        let fact = observation_fact("store", &operation(), &committed, 9);
        assert_eq!(fact.predicate, "observed_effect");
        assert_eq!(fact.args, ["r1", "b1", "committed"]);
        assert_eq!(fact.source.as_deref(), Some("observer:store"));
        assert_eq!(fact.timestamp, 9);
        let later = observation_fact("store", &operation(), &EffectObservation::Rejected, 10);
        assert_eq!(fact.id, later.id);
        assert!(is_observation_predicate(&fact.predicate));
        for own in ["effect_applied", "effect_state", "observed_effects"] {
            assert!(!is_observation_predicate(own), "{own}");
        }
    }
}
