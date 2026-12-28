//! JMESPath field access finds keys written with escapes by their plain
//! spelling, the same way path lookups do: a key that matches byte for byte
//! wins, otherwise the first key whose escapes decode to the name is used.

use jshift::{IndexedDocument, ProjectPlan, project_indexed, project_jmespath};

fn jp(json: &str, expr: &str) -> String {
    let out = project_jmespath(json.as_bytes(), expr)
        .unwrap_or_else(|e| panic!("project_jmespath({expr:?}) failed: {e:?}"));
    String::from_utf8(out).unwrap()
}

/// Same expression through a document whose root object is indexed.
fn jp_indexed(json: &str, expr: &str) -> String {
    let doc = IndexedDocument::build_full(json.as_bytes(), &[], &[""]).unwrap();
    let plan = ProjectPlan::from_jmespath(expr).unwrap();
    String::from_utf8(project_indexed(&doc, &plan).unwrap()).unwrap()
}

#[test]
fn field_finds_escaped_key() {
    let j = r#"{"\u0061":1,"b":2}"#;
    assert_eq!(jp(j, "a"), "1");
    assert_eq!(jp(j, "\"a\""), "1");
    assert_eq!(jp_indexed(j, "a"), "1");
}

#[test]
fn sub_expressions_and_pipes_find_escaped_keys() {
    let j = r#"{"\u0061":{"\u0062":[1,2]}}"#;
    assert_eq!(jp(j, "a.b"), "[1,2]");
    assert_eq!(jp(j, "a.b[1]"), "2");
    assert_eq!(jp(j, "a | b"), "[1,2]");
    assert_eq!(jp_indexed(j, "a.b"), "[1,2]");
}

#[test]
fn multi_select_hash_and_list_find_escaped_keys() {
    let j = r#"{"\u0061":1,"b":2}"#;
    assert_eq!(jp(j, "{x: a, y: b}"), r#"{"x":1,"y":2}"#);
    assert_eq!(jp(j, "[a, b]"), "[1,2]");
    assert_eq!(jp_indexed(j, "{x: a, y: b}"), r#"{"x":1,"y":2}"#);
}

#[test]
fn projections_and_filters_find_escaped_keys() {
    let j = r#"{"items":[{"\u0069d":1},{"id":2},{"other":3}]}"#;
    assert_eq!(jp(j, "items[*].id"), "[1,2]");
    assert_eq!(jp(j, "items[?id == `2`].id"), "[2]");
}

#[test]
fn byte_for_byte_match_wins_over_escaped_one() {
    // The escaped spelling comes first; the plain one is still chosen.
    let j = r#"{"\u0061":1,"a":2}"#;
    assert_eq!(jp(j, "a"), "2");
    assert_eq!(jp(j, "{x: a}"), r#"{"x":2}"#);
    assert_eq!(jp_indexed(j, "a"), "2");
    assert_eq!(jp_indexed(j, "{x: a}"), r#"{"x":2}"#);
}

#[test]
fn first_escaped_match_wins() {
    let j = r#"{"\u0061":1,"\u0061":2}"#;
    assert_eq!(jp(j, "a"), "1");
    assert_eq!(jp(j, "{x: a}"), r#"{"x":1}"#);
    assert_eq!(jp_indexed(j, "a"), "1");
    assert_eq!(jp_indexed(j, "{x: a}"), r#"{"x":1}"#);
}

#[test]
fn quoted_names_with_escapes_match_either_spelling() {
    // The name is a"b. The document spells the quote as \u0022.
    let j = r#"{"a\u0022b":1}"#;
    assert_eq!(jp(j, r#""a\"b""#), "1");
    assert_eq!(jp_indexed(j, r#""a\"b""#), "1");
    // And as \" when the expression spells it as \u0022.
    let j = r#"{"a\"b":1}"#;
    assert_eq!(jp(j, r#""a\u0022b""#), "1");
}

#[test]
fn escaped_keys_that_decode_to_another_name_do_not_match() {
    let j = r#"{"\u0062":1}"#;
    assert_eq!(jp(j, "a"), "null");
    assert_eq!(jp(j, "{x: a}"), r#"{"x":null}"#);
    assert_eq!(jp_indexed(j, "a"), "null");
}
