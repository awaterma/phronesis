//! Working-memory fact tools, including host-observed effects.

use super::EpistemeMcp;
use crate::security;
use crate::security::MAX_FACTS;
use crate::security::validate_args;
use crate::security::validate_string;
use crate::server_params::AssertFactParams;
use crate::server_params::FactIdParam;
use crate::server_params::ObserveEffectParams;
use crate::server_params::PredicateFilter;
use phr::Fact;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

impl EpistemeMcp {
    pub(super) fn validate_fact_params(
        params: &AssertFactParams,
    ) -> Result<(), security::SecurityError> {
        validate_string(&params.id, "fact.id")?;
        validate_string(&params.predicate, "fact.predicate")?;
        validate_args(&params.args, "fact.args")?;
        Ok(())
    }

    pub(super) fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    pub(super) async fn assert_fact_impl(
        &self,
        params: AssertFactParams,
    ) -> Result<CallToolResult, McpError> {
        Self::validate_fact_params(&params).map_err(|e| Self::err(e.to_string()))?;
        if phronesis_governance::effect::is_observation_predicate(&params.predicate) {
            return Err(Self::err(format!(
                "predicate `{}` is host-owned: it records what a target durably did \
                 and is asserted only by observe_effect",
                params.predicate
            )));
        }

        let network = self.network.lock().await;
        let existing = network.get_all_wmes().await.map_err(Self::err)?.len();
        if existing >= MAX_FACTS {
            return Err(Self::err(format!(
                "fact limit reached: {} (max {})",
                existing, MAX_FACTS
            )));
        }

        let fact = Fact {
            id: params.id.clone(),
            predicate: params.predicate,
            args: params.args,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            source: Some(params.source.unwrap_or_else(|| "mcp".to_string())),
        };
        network.assert_fact(fact).await.map_err(Self::err)?;
        Self::ok_text(format!("Fact '{}' asserted", params.id))
    }

    pub(super) async fn observe_effect_impl(
        &self,
        params: ObserveEffectParams,
    ) -> Result<CallToolResult, McpError> {
        use phronesis_governance::effect::{self, EffectObserver as _, OperationRef};

        for (value, field) in [
            (&params.observer, "observer"),
            (&params.operation, "operation"),
            (&params.binding, "binding"),
        ] {
            validate_string(value, field).map_err(|e| Self::err(e.to_string()))?;
            if value.is_empty() {
                return Err(Self::err(format!("{field} must not be empty")));
            }
        }
        let observer = crate::effect_observer::load(&security::project_root(), &params.observer)
            .map_err(Self::err)?;
        let operation = OperationRef {
            operation: params.operation,
            binding: params.binding,
        };
        let observation = {
            let (observer, operation) = (observer.clone(), operation.clone());
            tokio::task::spawn_blocking(move || observer.observe(&operation))
                .await
                .map_err(Self::err)?
        };
        let fact =
            effect::observation_fact(observer.name(), &operation, &observation, Self::now_secs());
        {
            let network = self.network.lock().await;
            let held = network.get_all_wmes().await.map_err(Self::err)?;
            if held.iter().any(|wme| wme.fact.id == fact.id) {
                network
                    .retract_fact(fact.id.as_str())
                    .await
                    .map_err(Self::err)?;
            } else if held.len() >= MAX_FACTS {
                return Err(Self::err(format!(
                    "fact limit reached: {} (max {})",
                    held.len(),
                    MAX_FACTS
                )));
            }
            network.assert_fact(fact).await.map_err(Self::err)?;
        }
        let state = observation.state();
        Self::log_event("observe_effect", |entry| {
            entry
                .with("observer", observer.name().to_string())
                .with("operation", operation.operation.clone())
                .with("state", state.to_string())
        });
        Self::ok_json(serde_json::json!({
            "observer": observer.name(),
            "operation": operation.operation,
            "binding": operation.binding,
            "state": state,
            "receipt": observation.receipt(),
            "reason": observation.reason(),
        }))
    }

    pub(super) async fn retract_fact_impl(
        &self,
        params: FactIdParam,
    ) -> Result<CallToolResult, McpError> {
        let network = self.network.lock().await;
        let wme = network
            .retract_fact(params.fact_id.as_str())
            .await
            .map_err(Self::err)?;
        let json = serde_json::to_string_pretty(&wme.fact).map_err(|e| Self::err(e.to_string()))?;
        Self::ok_text(format!("Retracted: {}", json))
    }

    pub(super) async fn list_facts_impl(
        &self,
        params: PredicateFilter,
    ) -> Result<CallToolResult, McpError> {
        let network = self.network.lock().await;
        let facts = select_facts(&network, &params).map_err(Self::err)?;
        Self::ok_collection("facts", facts)
    }

    pub(super) async fn get_fact_impl(
        &self,
        params: FactIdParam,
    ) -> Result<CallToolResult, McpError> {
        let network = self.network.lock().await;
        match network
            .get_fact_by_id(params.fact_id.as_str())
            .map_err(Self::err)?
        {
            Some(fact) => {
                let json =
                    serde_json::to_string_pretty(&fact).map_err(|e| Self::err(e.to_string()))?;
                Self::ok_text(json)
            }
            None => Self::ok_text(format!("Fact '{}' not found", params.fact_id)),
        }
    }
}

/// Dispatch a `list_facts` query to the engine's 0.11 fact-query API.
/// Precedence: predicate set → single predicate (+ optional positional arg
/// filters) → all facts. Pulled out as a pure function so the dispatch is
/// unit-testable without the MCP `CallToolResult` envelope.
fn select_facts(
    network: &phr::ReteNetwork,
    params: &PredicateFilter,
) -> Result<Vec<phr::Fact>, phr::ReteError> {
    if let Some(predicates) = &params.predicates {
        let refs: Vec<&str> = predicates.iter().map(String::as_str).collect();
        network.facts_matching_predicates(&refs)
    } else if let Some(predicate) = &params.predicate {
        let filters: Vec<(usize, &str)> = params
            .arg_filters
            .iter()
            .flatten()
            .map(|f| (f.index, f.value.as_str()))
            .collect();
        network.facts_matching(predicate, &filters)
    } else {
        network.facts_snapshot()
    }
}

#[cfg(test)]
mod list_facts_query_tests {
    use super::*;
    use crate::server_params::ArgFilter;

    fn fact(id: &str, predicate: &str, args: &[&str]) -> phr::Fact {
        phr::Fact {
            id: id.into(),
            predicate: predicate.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            timestamp: 0,
            source: None,
        }
    }

    #[tokio::test]
    async fn select_facts_dispatches_all_three_query_shapes() {
        let net = phr::ReteNetwork::new();
        for f in [
            fact("e1", "equipped", &["alice", "head"]),
            fact("e2", "equipped", &["bob", "head"]),
            fact("g1", "gold", &["alice", "30"]),
        ] {
            net.assert_fact(f).await.unwrap();
        }

        // no params → every fact
        let all = select_facts(
            &net,
            &PredicateFilter {
                predicate: None,
                predicates: None,
                arg_filters: None,
            },
        )
        .unwrap();
        assert_eq!(all.len(), 3);

        // single predicate + positional arg filter
        let alice_equipped = select_facts(
            &net,
            &PredicateFilter {
                predicate: Some("equipped".into()),
                predicates: None,
                arg_filters: Some(vec![ArgFilter {
                    index: 0,
                    value: "alice".into(),
                }]),
            },
        )
        .unwrap();
        assert_eq!(alice_equipped.len(), 1);
        assert_eq!(alice_equipped[0].id, "e1");

        // predicate set membership
        let set = select_facts(
            &net,
            &PredicateFilter {
                predicate: None,
                predicates: Some(vec!["equipped".into(), "gold".into()]),
                arg_filters: None,
            },
        )
        .unwrap();
        assert_eq!(set.len(), 3);
    }
}
