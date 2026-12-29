//! JMESPath multi-select objects read the first of several repeated keys and
//! keep scanning until every requested field has been found, or the object ends.

use jshift::{
    Error, IndexedDocument, MissingPolicy, ProjectPlan, ProjectStyle, project, project_indexed,
    project_jmespath,
};

const STYLES: [ProjectStyle; 3] = [
    ProjectStyle::Compact,
    ProjectStyle::Pretty { indent: 2 },
    ProjectStyle::PreserveSource,
];

fn parsed(r: Result<Vec<u8>, Error>) -> Result<serde_json::Value, String> {
    match r {
        Ok(v) => Ok(serde_json::from_slice(&v).unwrap()),
        Err(Error::PathNotFound) => Err("PathNotFound".to_string()),
        Err(e) => panic!("unexpected error: {e:?}"),
    }
}

/// Check plain, structurally indexed and object-indexed projection in every style.
fn check(json: &str, expr: &str, missing: MissingPolicy, expected: Option<&str>) {
    let want = match expected {
        Some(e) => Ok(serde_json::from_str::<serde_json::Value>(e).unwrap()),
        None => Err("PathNotFound".to_string()),
    };
    let objects = IndexedDocument::build_full(json.as_bytes(), &[], &[""]).unwrap();
    let mut structural = IndexedDocument::empty(json.as_bytes());
    structural.index_structural().unwrap();
    for style in STYLES {
        let plan = ProjectPlan::from_jmespath(expr)
            .unwrap()
            .style(style)
            .missing_policy(missing);
        let results = [
            ("plain", project(json.as_bytes(), &plan)),
            ("structural", project_indexed(&structural, &plan)),
            ("objects", project_indexed(&objects, &plan)),
        ];
        for (how, result) in results {
            assert_eq!(
                parsed(result),
                want,
                "{how}: {json} with {expr}, {style:?}, {missing:?}"
            );
        }
    }
}

#[test]
fn repeated_keys_do_not_hide_later_fields() {
    for missing in [MissingPolicy::Skip, MissingPolicy::Error] {
        check(
            r#"{"a":1,"a":2,"b":3,"c":4}"#,
            "{x:a,y:b,z:c}",
            missing,
            Some(r#"{"x":1,"y":3,"z":4}"#),
        );
        check(
            r#"{"a":1,"a":2,"a":3,"b":4}"#,
            "{x:a,again:a,y:b}",
            missing,
            Some(r#"{"x":1,"again":1,"y":4}"#),
        );
        check(
            r#"{"a":null,"a":2,"b":[3],"c":{"d":4}}"#,
            "{x:a,y:b,z:c}",
            missing,
            Some(r#"{"x":null,"y":[3],"z":{"d":4}}"#),
        );
    }
}

#[test]
fn first_value_wins_in_every_order() {
    check(
        r#"{"a":1,"b":2,"a":3,"b":4,"c":5}"#,
        "{x:a,y:b,z:c}",
        MissingPolicy::Error,
        Some(r#"{"x":1,"y":2,"z":5}"#),
    );
    check(
        r#"{"a":1,"a":2}"#,
        "{x:a}",
        MissingPolicy::Error,
        Some(r#"{"x":1}"#),
    );
    // The last field is missing, so the scan reads the whole object.
    check(
        r#"{"a":1,"a":2}"#,
        "{x:a,y:b}",
        MissingPolicy::Skip,
        Some(r#"{"x":1,"y":null}"#),
    );
    check(r#"{"a":1,"a":2}"#, "{x:a,y:b}", MissingPolicy::Error, None);
    check(
        "{}",
        "{x:a,y:b}",
        MissingPolicy::Skip,
        Some(r#"{"x":null,"y":null}"#),
    );
}

#[test]
fn escaped_and_plain_keys_keep_their_precedence() {
    // The first escaped key is a fallback; the first plain key replaces it.
    check(
        r#"{"\u0061":1,"\u0061":2,"a":3,"a":4,"\u0061":5,"b":6}"#,
        "{x:a,y:b,z:c}",
        MissingPolicy::Skip,
        Some(r#"{"x":3,"y":6,"z":null}"#),
    );
    check(
        r#"{"\u0061":1,"\u0061":2,"b":3,"c":4}"#,
        "{x:a,y:b,z:c}",
        MissingPolicy::Error,
        Some(r#"{"x":1,"y":3,"z":4}"#),
    );
    check(
        r#"{"a":1,"\u0061":2,"a":3,"b":4,"c":5}"#,
        "{x:a,y:b,z:c}",
        MissingPolicy::Error,
        Some(r#"{"x":1,"y":4,"z":5}"#),
    );
    // Quoted names whose wire spelling itself contains a backslash.
    check(
        r#"{"a\"q":1,"a\"q":2,"":3,"":4,"b":5}"#,
        r#"{x:"a\"q",y:"",z:b}"#,
        MissingPolicy::Error,
        Some(r#"{"x":1,"y":3,"z":5}"#),
    );
}

#[test]
fn nested_objects_and_array_elements_use_the_same_rule() {
    let json = br#"{"o":{"a":1,"a":2,"b":3},"items":[
        {"a":1,"a":2,"b":3},
        {"b":4,"a":5,"a":6},
        {},
        {"a":[],"a":7,"b":8}
    ]}"#;
    let run = |expr: &str| String::from_utf8(project_jmespath(json, expr).unwrap()).unwrap();
    assert_eq!(run("o.{x:a,y:b}"), r#"{"x":1,"y":3}"#);
    assert_eq!(
        run("items[*].{x:a,y:b}"),
        r#"[{"x":1,"y":3},{"x":5,"y":4},{"x":null,"y":null},{"x":[],"y":8}]"#
    );
    let doc = IndexedDocument::build_full(json, &["items"], &["", "o"]).unwrap();
    let plan = ProjectPlan::from_jmespath("items[*].{x:a,y:b}").unwrap();
    assert_eq!(
        project_indexed(&doc, &plan).unwrap(),
        run("items[*].{x:a,y:b}").into_bytes()
    );
}

#[test]
fn multi_select_agrees_with_single_field_access() {
    // Every sequence of up to four members chosen from these spellings.
    let keys = ["a", "a", r"\u0061", "b", "other", r"\u0062"];
    for len in 0..=4u32 {
        let count = keys.len().pow(len);
        for mut code in 0..count {
            let mut members = Vec::new();
            for i in 0..len {
                members.push(format!("\"{}\":{}", keys[code % keys.len()], i));
                code /= keys.len();
            }
            let json = format!("{{{}}}", members.join(","));
            let get = |expr: &str| {
                String::from_utf8(project_jmespath(json.as_bytes(), expr).unwrap()).unwrap()
            };
            let want = format!(r#"{{"a":{},"b":{},"c":{}}}"#, get("a"), get("b"), get("c"));
            assert_eq!(get("{a:a,b:b,c:c}"), want, "{json}");
            assert_eq!(
                get("{a:a,b:b}"),
                format!(r#"{{"a":{},"b":{}}}"#, get("a"), get("b")),
                "{json}"
            );
        }
    }
}
