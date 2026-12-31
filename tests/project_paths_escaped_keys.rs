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

#[test]
fn nested_escaped_keys_agree_with_jmespath_for_every_index() {
    // Input, expected project_paths output for ["x.y.z"], expected JMESPath x.y.z.
    let cases = [
        (r#"{"x":{"y":{"z":1}}}"#, r#"{"x":{"y":{"z":1}}}"#, "1"),
        (
            r#"{"\u0078":{"\u0079":{"\u007a":2}}}"#,
            r#"{"\u0078":{"\u0079":{"\u007a":2}}}"#,
            "2",
        ),
        (
            r#"{"x":{"\u0079":{"z":1},"y":{"\u007a":2,"z":3}}}"#,
            r#"{"x":{"y":{"z":3}}}"#,
            "3",
        ),
        (
            r#"{"x":{"y":{"z":3,"\u007a":2},"\u0079":{"z":1}}}"#,
            r#"{"x":{"y":{"z":3}}}"#,
            "3",
        ),
        (
            r#"{"x":{"\u0079":{"\u007a":4},"\u0079":{"z":6}}}"#,
            r#"{"x":{"\u0079":{"\u007a":4},"\u0079":{"z":6}}}"#,
            "4",
        ),
    ];
    for (json, expected, value) in cases {
        let bytes = json.as_bytes();
        let full = IndexedDocument::build_full(bytes, &[], &["", "x", "x.y"]).unwrap();
        let structural = IndexedDocument::build_structural(bytes).unwrap();
        let empty = IndexedDocument::empty(bytes);
        let paths = ProjectPlan::from_paths(&["x.y.z"]).unwrap();
        let jm = ProjectPlan::from_jmespath("x.y.z").unwrap();

        assert_eq!(pp(json, &["x.y.z"]), expected, "{json}");
        assert_eq!(
            jshift::project_jmespath(bytes, "x.y.z").unwrap(),
            value.as_bytes(),
            "{json}"
        );
        for doc in [&full, &structural, &empty] {
            assert_eq!(
                project_indexed(doc, &paths).unwrap(),
                expected.as_bytes(),
                "{json}"
            );
            assert_eq!(
                project_indexed(doc, &jm).unwrap(),
                value.as_bytes(),
                "{json}"
            );
        }
        assert_eq!(
            jshift::project_auto_indexed(bytes, &paths).unwrap(),
            expected.as_bytes(),
            "{json}"
        );
        assert_eq!(
            styled(json, &["x.y.z"], ProjectStyle::PreserveSource),
            expected,
            "{json}"
        );
        let pretty = styled(json, &["x.y.z"], ProjectStyle::Pretty { indent: 2 });
        let compact: String = pretty.split_whitespace().collect();
        assert_eq!(compact, expected, "{json}");

        let strict = paths.missing_policy(MissingPolicy::Error);
        assert_eq!(
            project(bytes, &strict).unwrap(),
            expected.as_bytes(),
            "{json}"
        );
        assert_eq!(
            project_indexed(&full, &strict).unwrap(),
            expected.as_bytes(),
            "{json}"
        );
        let missing = ProjectPlan::from_paths(&["x.y.absent"])
            .unwrap()
            .missing_policy(MissingPolicy::Error);
        assert!(
            matches!(project(bytes, &missing), Err(jshift::Error::PathNotFound)),
            "{json}"
        );
        assert!(
            matches!(
                project_indexed(&full, &missing),
                Err(jshift::Error::PathNotFound)
            ),
            "{json}"
        );
    }
}

#[test]
fn indexed_arrays_find_escaped_parent_and_child_keys() {
    let json = r#"{"\u0078":[{"\u0061":1,"b":0},{"a":2,"b":0}],"other":3}"#;
    let bytes = json.as_bytes();
    let doc = IndexedDocument::build_full(bytes, &["x"], &[""]).unwrap();
    for (path, expected) in [
        ("x[1].a", r#"{"\u0078":{"a":2}}"#),
        ("x[].a", r#"{"\u0078":[{"\u0061":1},{"a":2}]}"#),
    ] {
        let plan = ProjectPlan::from_paths(&[path]).unwrap();
        assert_eq!(pp(json, &[path]), expected, "{path}");
        assert_eq!(
            project_indexed(&doc, &plan).unwrap(),
            expected.as_bytes(),
            "{path}"
        );
    }
}

#[test]
fn missing_policy_error_counts_selected_keys_not_escaped_duplicates() {
    let styles = [
        ProjectStyle::Compact,
        ProjectStyle::PreserveSource,
        ProjectStyle::Pretty { indent: 2 },
    ];
    for style in styles {
        for (json, path) in [
            (r#"{"\u0061":1,"\u0061":2}"#, vec!["a"]),
            (r#"{"\u0061":1,"\u0061":2,"b":3}"#, vec!["a", "b"]),
            (
                r#"{"\u0061":1,"\u0041":9,"a2":0,"\u0062":2}"#,
                vec!["a", "b"],
            ),
        ] {
            let plan = ProjectPlan::from_paths(&path)
                .unwrap()
                .style(style)
                .missing_policy(MissingPolicy::Error);
            let doc = IndexedDocument::build_full(json.as_bytes(), &[], &[""]).unwrap();
            assert!(project(json.as_bytes(), &plan).is_ok(), "{json} {style:?}");
            assert!(project_indexed(&doc, &plan).is_ok(), "{json} {style:?}");
        }
        // Two spellings of a must not stand in for the missing b.
        let json = br#"{"\u0061":1,"\u0061":2}"#;
        let plan = ProjectPlan::from_paths(&["a", "b"])
            .unwrap()
            .style(style)
            .missing_policy(MissingPolicy::Error);
        let doc = IndexedDocument::build_full(json, &[], &[""]).unwrap();
        assert!(
            matches!(project(json, &plan), Err(jshift::Error::PathNotFound)),
            "{style:?}"
        );
        assert!(
            matches!(
                project_indexed(&doc, &plan),
                Err(jshift::Error::PathNotFound)
            ),
            "{style:?}"
        );
    }
}
