use phronesis_rhai::{FactProviderEvent, ReservedPredicates, RhaiFactProvider};

fn edit_event() -> FactProviderEvent {
    FactProviderEvent {
        phase: "pre".to_string(),
        tool_name: "Edit".to_string(),
        file_path: "src/parser/mod.rs".to_string(),
        file_rel: "src/parser/mod.rs".to_string(),
        old_content: "fn parse() {}".to_string(),
        new_content: "fn parse() { value.unwrap(); }".to_string(),
        command: String::new(),
        output: String::new(),
        files: Vec::new(),
        imports: Vec::new(),
        dynamic_loads: Vec::new(),
    }
}

#[test]
fn provider_emits_extensible_predicate_facts() {
    let script = r#"
        if event.tool_name == "Edit" && event.file_path.starts_with("src/parser/") {
            emit_fact("parser_changed", [event.file_path]);
        }
        if event.new_content.contains("unwrap()") {
            emit_fact("unsafe_unwrap_added", [event.file_path]);
        }
    "#;

    let facts = RhaiFactProvider::new()
        .evaluate(script, &edit_event())
        .expect("provider evaluates");

    assert_eq!(facts.len(), 2);
    assert_eq!(facts[0].predicate, "parser_changed");
    assert_eq!(facts[0].args, ["src/parser/mod.rs"]);
    assert_eq!(facts[1].predicate, "unsafe_unwrap_added");
}

#[test]
fn provider_rejects_invalid_fact_shapes() {
    let provider = RhaiFactProvider::new();
    assert!(
        provider
            .evaluate(r#"emit_fact("../bad", ["x"]);"#, &edit_event())
            .is_err()
    );
    assert!(
        provider
            .evaluate(r#"emit_fact("valid", [#{ nested: true }]);"#, &edit_event())
            .is_err()
    );
}

#[test]
fn provider_can_classify_a_multi_file_change_set() {
    let provider = RhaiFactProvider::new();
    let event = FactProviderEvent {
        phase: "pre".to_string(),
        tool_name: "apply_patch".to_string(),
        files: vec!["src/lib.rs".to_string(), "tests/lib.rs".to_string()],
        ..FactProviderEvent::default()
    };
    let script = r#"
        let production = 0;
        let tests = 0;
        for path in event.files {
            if path.contains("/src/") || path.starts_with("src/") {
                production += 1;
            }
            if path.contains("/tests/") || path.starts_with("tests/") {
                tests += 1;
            }
        }
        if production > 0 { emit_fact("production_change", []); }
        if tests > 0 { emit_fact("test_change", []); }
    "#;

    let facts = provider
        .evaluate(script, &event)
        .expect("change-set provider should evaluate");

    assert_eq!(facts.len(), 2);
    assert_eq!(facts[0].predicate, "production_change");
    assert_eq!(facts[1].predicate, "test_change");
}

#[test]
fn repository_change_set_provider_marks_missing_test_path() {
    let provider = RhaiFactProvider::new();
    let script = include_str!("../../../config/phronesis/predicates/change_set.rhai");
    let source_only = FactProviderEvent {
        phase: "pre".to_string(),
        tool_name: "apply_patch".to_string(),
        files: vec!["crates/phronesis/src/network.rs".to_string()],
        ..FactProviderEvent::default()
    };
    let with_test = FactProviderEvent {
        files: vec![
            "crates/phronesis/src/network.rs".to_string(),
            "crates/phronesis/tests/rete_smoke.rs".to_string(),
        ],
        ..source_only.clone()
    };

    let source_only_facts = provider
        .evaluate(script, &source_only)
        .expect("repository provider should evaluate");
    assert!(
        source_only_facts
            .iter()
            .any(|fact| { fact.predicate == "change_set_production_without_test" })
    );

    let with_test_facts = provider
        .evaluate(script, &with_test)
        .expect("repository provider should evaluate");
    assert!(
        !with_test_facts
            .iter()
            .any(|fact| { fact.predicate == "change_set_production_without_test" })
    );
    assert!(
        with_test_facts
            .iter()
            .any(|fact| fact.predicate == "change_set_has_test")
    );
}

#[test]
fn provider_scope_is_fresh_between_evaluations() {
    let provider = RhaiFactProvider::new();
    let script = r#"emit_fact("one_per_run", [event.file_path]);"#;
    assert_eq!(provider.evaluate(script, &edit_event()).unwrap().len(), 1);
    assert_eq!(provider.evaluate(script, &edit_event()).unwrap().len(), 1);
}

#[test]
fn the_event_exposes_a_repo_relative_path_for_joining_graph_facts() {
    // Hosts send absolute paths, but the code graph keys files repo-relative.
    // Without a relative form here, a provider fact and a graph fact can never
    // join on a path — and the rule silently never fires rather than erroring.
    let event = FactProviderEvent {
        file_path: "/Users/dev/proj/src/parser/mod.rs".to_string(),
        file_rel: "src/parser/mod.rs".to_string(),
        ..edit_event()
    };
    let facts = RhaiFactProvider::new()
        .evaluate(r#"emit_fact("touched", [event.file_rel]);"#, &event)
        .expect("provider evaluates");
    assert_eq!(facts[0].args, ["src/parser/mod.rs"]);
}

fn host_reserved() -> ReservedPredicates {
    ReservedPredicates::new()
        .with_exact(["signal_pass", "rule_overridden"])
        .with_prefixes(["journey_"])
}

#[test]
fn provider_emitting_a_reserved_predicate_fails_and_drops_all_its_facts() {
    // A provider that forges a host-owned fact (here the confidence signal a
    // commit gate counts) must fail loudly — and its other, legitimate facts
    // for this event are dropped too, so a half-forged set never reaches RETE.
    let provider = RhaiFactProvider::with_reserved(host_reserved());
    let script = r#"
        emit_fact("parser_changed", [event.file_path]);
        emit_fact("signal_pass", ["unit", "tests"]);
    "#;
    let error = provider
        .evaluate(script, &edit_event())
        .expect_err("reserved predicate must be rejected");
    assert!(
        error.contains("reserved") && error.contains("signal_pass"),
        "{error}"
    );
}

#[test]
fn reserved_prefixes_cover_a_whole_host_namespace() {
    let provider = RhaiFactProvider::with_reserved(host_reserved());
    let error = provider
        .evaluate(r#"emit_fact("journey_seen", ["x", "1"]);"#, &edit_event())
        .expect_err("reserved prefix must be rejected");
    assert!(error.contains("journey_seen"), "{error}");
    // Exact names do not act as prefixes: `signal_pass_extra` is allowed.
    let facts = provider
        .evaluate(r#"emit_fact("signal_pass_extra", []);"#, &edit_event())
        .expect("a name that merely starts with a reserved exact name is allowed");
    assert_eq!(facts[0].predicate, "signal_pass_extra");
}

#[test]
fn validate_rejects_a_literal_reserved_emit_statically() {
    let provider = RhaiFactProvider::with_reserved(host_reserved());
    let error = provider
        .validate("if false { emit_fact( \"rule_overridden\", []); }")
        .expect_err("a literal reserved emit is detectable before the provider runs");
    assert!(error.contains("rule_overridden"), "{error}");
    assert!(
        provider
            .validate(r#"emit_fact("change_set_test", ["tests/a.rs"]);"#)
            .is_ok()
    );
}

#[test]
fn provider_engine_rejects_eval() {
    // `eval` of a string-returning expression would otherwise build a
    // predicate name the static check cannot see.
    let provider = RhaiFactProvider::new();
    let script = r#"emit_fact(eval("\"parser\" + \"_changed\""), []);"#;
    assert!(
        provider.validate(script).is_err(),
        "validate must reject eval"
    );
    assert!(
        provider.evaluate(script, &edit_event()).is_err(),
        "evaluate must reject eval"
    );
}

#[test]
fn provider_reads_multi_kb_content_without_tripping_limits() {
    // The event map is injected host data: a 20 KB edit must not count
    // against the provider's own 4 KiB string budget.
    let mut event = edit_event();
    event.old_content = "fn old() {}\n".repeat(1700);
    event.new_content = "fn parse() { value.unwrap(); }\n".repeat(700);
    let script = r#"
        if event.new_content.contains("unwrap()") && event.old_content.len() > 4096 {
            emit_fact("unsafe_unwrap_added", [event.file_path]);
        }
    "#;
    let facts = RhaiFactProvider::new()
        .evaluate(script, &event)
        .expect("large host data must not trip the script's own limits");
    assert_eq!(facts.len(), 1);

    // The script's own runaway is still bounded.
    assert!(
        RhaiFactProvider::new()
            .evaluate(r#"let s = event.new_content; loop { s += s; }"#, &event)
            .is_err()
    );
}

#[test]
fn provider_reads_the_import_view_of_the_event() {
    let event = FactProviderEvent {
        imports: vec!["pkg.secret".to_string()],
        dynamic_loads: vec!["module:importlib".to_string()],
        ..edit_event()
    };
    let script = r#"
        for name in event.imports { emit_fact("imports_seen", [name]); }
        for how in event.dynamic_loads { emit_fact("dynamic_seen", [how]); }
    "#;
    let facts = RhaiFactProvider::new().evaluate(script, &event).unwrap();
    let seen: Vec<(String, Vec<String>)> = facts
        .into_iter()
        .map(|fact| (fact.predicate, fact.args))
        .collect();
    assert_eq!(
        seen,
        [
            ("imports_seen".to_string(), vec!["pkg.secret".to_string()]),
            (
                "dynamic_seen".to_string(),
                vec!["module:importlib".to_string()]
            ),
        ]
    );
}
