//! With `MissingPolicy::Error`, repeated keys satisfy only the selected key
//! they match. A duplicate must not hide another selected key that is missing.

use jshift::{
    Error, IndexedDocument, MissingPolicy, ProjectPlan, ProjectStyle, project, project_indexed,
};

const STYLES: [ProjectStyle; 3] = [
    ProjectStyle::Compact,
    ProjectStyle::PreserveSource,
    ProjectStyle::Pretty { indent: 2 },
];

fn check(json: &str, paths: &[&str], expected_missing: bool) {
    let bytes = json.as_bytes();
    let full = if bytes.starts_with(b"[") {
        IndexedDocument::build_full(bytes, &[""], &[]).unwrap()
    } else {
        IndexedDocument::build_full(bytes, &[], &[""]).unwrap()
    };
    let structural = IndexedDocument::build_structural(bytes).unwrap();
    for style in STYLES {
        let plan = ProjectPlan::from_paths(paths)
            .unwrap()
            .style(style)
            .missing_policy(MissingPolicy::Error);
        let results = [
            ("plain", project(bytes, &plan)),
            ("full index", project_indexed(&full, &plan)),
            ("structural index", project_indexed(&structural, &plan)),
        ];
        for (mode, result) in results {
            if expected_missing {
                assert!(
                    matches!(result, Err(Error::PathNotFound)),
                    "{mode}: {json} {paths:?} {style:?} -> {result:?}"
                );
            } else {
                assert!(
                    result.is_ok(),
                    "{mode}: {json} {paths:?} {style:?} -> {result:?}"
                );
            }
        }
    }
}

#[test]
fn repeated_exact_keys_do_not_hide_a_missing_key() {
    check(r#"{"a":1,"a":2}"#, &["a", "b"], true);
    check(r#"{"a":1,"a":2}"#, &["b", "a"], true);
    check(r#"{"a":1,"b":2,"a":3,"b":4}"#, &["a", "b", "c", "d"], true);
    check(r#"{"a":{"x":1},"a":[2],"z":3}"#, &["a", "b"], true);
    check(r#"{"\u0061":1,"\u0061":2}"#, &[r"\u0061", "b"], true);
}

#[test]
fn mixed_escaped_and_exact_duplicates_do_not_hide_a_missing_key() {
    check(
        r#"{"a":1,"\u0061":2,"\u0061":3}"#,
        &["a", r"\u0061", "b"],
        true,
    );
    check(r#"{"a":1,"a":2,"\u0061":3}"#, &["a", "b"], true);
    check(r#"{"a":1,"\u0061":2,"\u0061":3}"#, &["a", "b"], true);
    check(r#"{"\u0061":1,"a":2,"a":3}"#, &["a", "b"], true);
    check(r#"{"\u0061":1,"\u0061":2,"b":3}"#, &["a", "b", "c"], true);
    check(
        r#"{"a":1,"a":2,"\u0062":3,"\u0062":4}"#,
        &["a", "b", "c", "d"],
        true,
    );
}

#[test]
fn nested_objects_and_arrays_report_missing_keys() {
    check(r#"{"x":{"a":1,"a":2}}"#, &["x.a", "x.b"], true);
    check(r#"[{"a":1,"b":2},{"a":3,"a":4}]"#, &["[].a", "[].b"], true);
    check(
        r#"{"x":[{"\u0061":1,"a":2,"a":3}]}"#,
        &["x[].a", "x[].b"],
        true,
    );
}

#[test]
fn duplicates_still_succeed_when_every_selected_key_is_present() {
    check(r#"{"a":1,"a":2,"b":3}"#, &["a", "b"], false);
    check(r#"{"a":1,"a":2}"#, &["a"], false);
    check(r#"{"a":1,"b":2}"#, &["a", "a", "b"], false);
    check(r#"{"a":1,"\u0061":2,"\u0061":3}"#, &["a", r"\u0061"], false);
    check(r#"{"\u0061":1,"a":2,"\u0061":3}"#, &["a"], false);
    check(r#"{"\u0061":1,"\u0061":2,"b":3,"b":4}"#, &["a", "b"], false);
    check(r#"{"a":1}"#, &["a"], false);
    check("{}", &[], false);
    check("{}", &["a"], true);
    check(r#"{"x":{"a":1,"a":2,"b":3}}"#, &["x.a", "x.b"], false);
}

#[test]
fn successful_duplicate_output_is_unchanged() {
    for style in [ProjectStyle::Compact, ProjectStyle::Pretty { indent: 2 }] {
        for (json, paths, expected) in [
            // With one selected key, the scan stops at its first occurrence.
            (r#"{"a":1,"a":2}"#, vec!["a"], r#"{"a":1}"#),
            (
                r#"{"a":1,"a":2,"b":3}"#,
                vec!["a", "b"],
                r#"{"a":1,"a":2,"b":3}"#,
            ),
        ] {
            let doc = IndexedDocument::build_full(json.as_bytes(), &[], &[""]).unwrap();
            let plan = ProjectPlan::from_paths(&paths)
                .unwrap()
                .style(style)
                .missing_policy(MissingPolicy::Error);
            for out in [
                project(json.as_bytes(), &plan).unwrap(),
                project_indexed(&doc, &plan).unwrap(),
            ] {
                let compact: String = String::from_utf8(out).unwrap().split_whitespace().collect();
                assert_eq!(compact, expected, "{json} {style:?}");
            }
        }
    }

    let json = br#"{"a":1,"a":2}"#;
    let doc = IndexedDocument::build_full(json, &[], &[""]).unwrap();
    let skip = ProjectPlan::from_paths(&["a", "b"]).unwrap();
    assert_eq!(project(json, &skip).unwrap(), json);
    assert_eq!(project_indexed(&doc, &skip).unwrap(), json);
}
