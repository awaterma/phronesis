//! The crate's public surface, as `phronesis-mcp` consumes it.

use phronesis_syntax::parsed::ParsedFile;

#[test]
fn java_grammar_parses_through_the_shared_parsed_file() {
    let language = phronesis_syntax::java_grammar::language();
    assert!(language.node_kind_count() > 0);
    let Some(ParsedFile::Java { tree, .. }) = ParsedFile::parse_java("class A {}") else {
        panic!("java source must parse");
    };
    assert!(!tree.root_node().has_error());
}

#[test]
fn extract_dispatches_by_extension_and_diff_extract_is_exposed() {
    let code = "pub fn a() -> Result<(), String> { Ok(()) }";
    assert_eq!(
        phronesis_syntax::extract("a.rs", code).functions_returning_result_string,
        ["a"]
    );
    let facts = phronesis_syntax::diff_extract::extract("a.rs", None, code);
    assert_eq!(facts.functions_added, ["a"]);
}

#[test]
fn fact_id_keeps_punctuation_twins_distinct() {
    use phronesis_syntax::fact_id::fact_id;
    assert_ne!(fact_id("p", &["a.b"]), fact_id("p", &["a-b"]));
}
