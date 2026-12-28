//! `project_paths` field lists find keys written with escapes by their plain
//! spelling, the same way path lookups do: a key that matches byte for byte
//! wins, otherwise the keys whose escapes decode to the name are kept.

use jshift::{
    IndexedDocument, MissingPolicy, ProjectPlan, ProjectStyle, project, project_indexed,
    project_paths,
};

fn pp(json: &str, paths: &[&str]) -> String {
    let out = project_paths(json.as_bytes(), paths)
        .unwrap_or_else(|e| panic!("project_paths({paths:?}) failed: {e:?}"));
    String::from_utf8(out).unwrap()
}

fn styled(json: &str, paths: &[&str], style: ProjectStyle) -> String {
    let plan = ProjectPlan::from_paths(paths).unwrap().style(style);
    String::from_utf8(project(json.as_bytes(), &plan).unwrap()).unwrap()
}

fn indexed(json: &str, paths: &[&str]) -> String {
    let doc = IndexedDocument::build_full(json.as_bytes(), &[], &[""]).unwrap();
    let plan = ProjectPlan::from_paths(paths).unwrap();
    String::from_utf8(project_indexed(&doc, &plan).unwrap()).unwrap()
}

#[test]
fn keeps_escaped_key_by_plain_name() {
    let j = r#"{"\u0061": 1, "b": 2}"#;
    assert_eq!(pp(j, &["a", "b"]), r#"{"\u0061":1,"b":2}"#);
    assert_eq!(indexed(j, &["a", "b"]), r#"{"\u0061":1,"b":2}"#);
}

#[test]
fn nested_and_array_paths_find_escaped_keys() {
    assert_eq!(
        pp(r#"{"x": {"\u0062": 3}}"#, &["x.b"]),
        r#"{"x":{"\u0062":3}}"#
    );
    assert_eq!(
        pp(r#"{"\u0078": {"b": 3}}"#, &["x.b"]),
        r#"{"\u0078":{"b":3}}"#
    );
    assert_eq!(
        pp(r#"[{"\u0061": 1, "c": 2}]"#, &["[].a"]),
        r#"[{"\u0061":1}]"#
    );
    assert_eq!(
        indexed(r#"{"\u0078": {"\u0062": 3}}"#, &["x.b"]),
        r#"{"\u0078":{"\u0062":3}}"#
    );
}

#[test]
fn byte_for_byte_match_wins_even_when_escaped_comes_first() {
    let j = r#"{"\u0061": 1, "b": 5, "a": 2}"#;
    assert_eq!(pp(j, &["a", "b"]), r#"{"b":5,"a":2}"#);
    assert_eq!(indexed(j, &["a", "b"]), r#"{"b":5,"a":2}"#);
    assert_eq!(
        styled(j, &["a", "b"], ProjectStyle::PreserveSource),
        r#"{"b": 5, "a": 2}"#
    );
}

#[test]
fn escaped_duplicates_are_kept_like_plain_duplicates() {
    assert_eq!(
        pp(r#"{"\u0061":1,"\u0061":2,"b":3}"#, &["a", "b"]),
        r#"{"\u0061":1,"\u0061":2,"b":3}"#
    );
}

#[test]
fn document_order_is_kept_when_escaped_key_is_held_back() {
    let j = r#"{"b":0,"\u0061":1,"c":2}"#;
    assert_eq!(pp(j, &["a", "c"]), r#"{"\u0061":1,"c":2}"#);
    assert_eq!(
        styled(j, &["a", "c"], ProjectStyle::Pretty { indent: 2 }),
        "{\n  \"\\u0061\": 1,\n  \"c\": 2\n}"
    );
}

#[test]
fn on_wire_spelling_in_the_path_still_matches() {
    assert_eq!(pp(r#"{"\u0061": 1}"#, &[r"\u0061"]), r#"{"\u0061":1}"#);
}

#[test]
fn preserve_source_and_pretty_keep_escaped_keys() {
    let j = r#"{ "\u0061" : 1 , "b" : 3 }"#;
    assert_eq!(
        styled(j, &["a", "b"], ProjectStyle::PreserveSource),
        r#"{ "\u0061" : 1 , "b" : 3 }"#
    );
    assert_eq!(
        styled(j, &["a"], ProjectStyle::Pretty { indent: 2 }),
        "{\n  \"\\u0061\": 1\n}"
    );
}

#[test]
fn missing_policy_error_accepts_escaped_key() {
    let plan = ProjectPlan::from_paths(&["a"])
        .unwrap()
        .missing_policy(MissingPolicy::Error);
    let out = project(br#"{"\u0061":1}"#, &plan).unwrap();
    assert_eq!(out, br#"{"\u0061":1}"#);
    assert!(project(br#"{"\u0063":1}"#, &plan).is_err());
}

#[test]
fn no_false_match() {
    assert_eq!(pp(r#"{"\u0063":1}"#, &["a"]), "{}");
}
