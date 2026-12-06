//! `add_rule_matching_existing` matches the facts already in working memory.
//!
//! `add_rule` wires a rule for facts asserted from then on; facts that
//! predate it do not activate it, and hosts rely on that. A host that adds a
//! rule late and wants it to see what is already there — rules loaded after a
//! snapshot is restored, a rule removed and added again on reload — asks for
//! it with `add_rule_matching_existing`.

use phronesis::{Action, Condition, Fact, ReteNetwork, Rule};

fn condition(predicate: &str, args: &[&str]) -> Condition {
    Condition {
        predicate: predicate.to_string(),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        script: None,
    }
}

fn rule(id: &str, conditions: Vec<Condition>, param: &str) -> Rule {
    Rule {
        id: id.to_string(),
        priority: 10,
        conditions,
        actions: vec![Action {
            action_type: "seen".to_string(),
            params: vec![param.to_string()],
            ..Default::default()
        }],
    }
}

fn fact(id: &str, predicate: &str, args: &[&str]) -> Fact {
    Fact {
        id: id.to_string(),
        predicate: predicate.to_string(),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        timestamp: 0,
        source: None,
    }
}

async fn fired(network: &ReteNetwork) -> Vec<Vec<String>> {
    network.update_agenda().await.expect("update_agenda");
    let mut params: Vec<Vec<String>> = network
        .execute_all_agenda_items()
        .expect("execute")
        .into_iter()
        .map(|action| action.params)
        .collect();
    params.sort();
    params
}

#[tokio::test]
async fn single_condition_rule_matches_a_fact_asserted_before_it() {
    let network = ReteNetwork::new();
    network
        .assert_fact(fact("f1", "greet", &["alice"]))
        .await
        .expect("assert");
    network
        .add_rule_matching_existing(rule("greet", vec![condition("greet", &["?who"])], "?who"))
        .await
        .expect("add_rule");
    assert_eq!(fired(&network).await, vec![vec!["alice".to_string()]]);
}

#[tokio::test]
async fn join_rule_matches_facts_asserted_before_it() {
    let network = ReteNetwork::new();
    for (id, predicate, args) in [
        ("a1", "approved", ["op-1", "d-1"]),
        ("p1", "presented", ["op-1", "d-1"]),
        ("p2", "presented", ["op-2", "d-9"]),
    ] {
        network
            .assert_fact(fact(id, predicate, &args))
            .await
            .expect("assert");
    }
    let join = vec![
        condition("approved", &["?op", "?digest"]),
        condition("presented", &["?op", "?digest"]),
    ];
    network
        .add_rule_matching_existing(rule("bound", join, "?op"))
        .await
        .expect("add_rule");
    assert_eq!(fired(&network).await, vec![vec!["op-1".to_string()]]);
}

#[tokio::test]
async fn a_rule_removed_and_added_again_matches_the_facts_still_present() {
    let network = ReteNetwork::new();
    let join = || {
        vec![
            condition("approved", &["?op", "?digest"]),
            condition("presented", &["?op", "?digest"]),
        ]
    };
    network
        .add_rule(rule("bound", join(), "?op"))
        .await
        .expect("add_rule");
    network
        .assert_fact(fact("a1", "approved", &["op-1", "d-1"]))
        .await
        .expect("assert");
    network
        .assert_fact(fact("p1", "presented", &["op-1", "d-1"]))
        .await
        .expect("assert");
    network.remove_rule("bound").expect("remove_rule");
    network
        .add_rule_matching_existing(rule("bound", join(), "?op"))
        .await
        .expect("add_rule again");
    assert_eq!(fired(&network).await, vec![vec!["op-1".to_string()]]);
}

#[tokio::test]
async fn a_fact_asserted_after_a_late_rule_is_not_counted_twice() {
    let network = ReteNetwork::new();
    network
        .assert_fact(fact("f1", "greet", &["alice"]))
        .await
        .expect("assert");
    network
        .add_rule_matching_existing(rule("greet", vec![condition("greet", &["?who"])], "?who"))
        .await
        .expect("add_rule");
    network
        .assert_fact(fact("f2", "greet", &["bob"]))
        .await
        .expect("assert");
    assert_eq!(
        fired(&network).await,
        vec![vec!["alice".to_string()], vec!["bob".to_string()]]
    );
}

#[tokio::test]
async fn three_condition_rule_matches_facts_asserted_before_it() {
    let network = ReteNetwork::new();
    for (id, predicate) in [("fp", "p"), ("fq", "q"), ("fr", "r")] {
        network
            .assert_fact(fact(id, predicate, &["a"]))
            .await
            .expect("assert");
    }
    let chain = vec![
        condition("p", &["?x"]),
        condition("q", &["?x"]),
        condition("r", &["?x"]),
    ];
    network
        .add_rule_matching_existing(rule("chain", chain, "?x"))
        .await
        .expect("add_rule");
    assert_eq!(fired(&network).await, vec![vec!["a".to_string()]]);
}

#[tokio::test]
async fn existing_matches_are_on_the_agenda_as_soon_as_the_rule_is_added() {
    let network = ReteNetwork::new();
    network
        .assert_fact(fact("f1", "greet", &["alice"]))
        .await
        .expect("assert");
    network
        .add_rule_matching_existing(rule("greet", vec![condition("greet", &["?who"])], "?who"))
        .await
        .expect("add_rule");
    let agenda = network.agenda_snapshot().expect("agenda");
    assert_eq!(agenda.len(), 1, "agenda {agenda:?}");
}

#[tokio::test]
async fn plain_add_rule_still_ignores_facts_asserted_before_it() {
    let network = ReteNetwork::new();
    network
        .assert_fact(fact("f1", "greet", &["alice"]))
        .await
        .expect("assert");
    network
        .add_rule(rule("greet", vec![condition("greet", &["?who"])], "?who"))
        .await
        .expect("add_rule");
    assert!(fired(&network).await.is_empty());
}

#[tokio::test]
async fn an_earlier_plain_rule_is_not_activated_by_a_later_matching_one() {
    let network = ReteNetwork::new();
    network
        .assert_fact(fact("f1", "greet", &["alice"]))
        .await
        .expect("assert");
    network
        .add_rule(rule(
            "plain",
            vec![condition("greet", &["?who"])],
            "plain ?who",
        ))
        .await
        .expect("add_rule");
    network
        .add_rule_matching_existing(rule(
            "late",
            vec![condition("other", &["?who"])],
            "late ?who",
        ))
        .await
        .expect("add_rule");
    assert!(fired(&network).await.is_empty());
}

#[tokio::test]
async fn inside_a_batch_existing_matches_reach_the_agenda_when_it_closes() {
    let network = ReteNetwork::new();
    network
        .assert_fact(fact("f1", "greet", &["alice"]))
        .await
        .expect("assert");
    let batch = network.begin_batch().expect("begin_batch");
    network
        .add_rule_matching_existing(rule("greet", vec![condition("greet", &["?who"])], "?who"))
        .await
        .expect("add_rule");
    assert!(network.agenda_snapshot().expect("agenda").is_empty());
    batch.close().expect("close");
    assert_eq!(network.agenda_snapshot().expect("agenda").len(), 1);
}

#[tokio::test]
async fn a_pattern_shared_with_an_earlier_plain_rule_keeps_that_rules_view() {
    // The documented limit: the shared state is not refilled, so neither the
    // earlier plain rule nor the late one sees the fact that predates both.
    let network = ReteNetwork::new();
    network
        .assert_fact(fact("f1", "greet", &["alice"]))
        .await
        .expect("assert");
    network
        .add_rule(rule(
            "plain",
            vec![condition("greet", &["?who"])],
            "plain ?who",
        ))
        .await
        .expect("add_rule");
    network
        .add_rule_matching_existing(rule(
            "late",
            vec![condition("greet", &["?who"])],
            "late ?who",
        ))
        .await
        .expect("add_rule");
    assert!(fired(&network).await.is_empty());
}
