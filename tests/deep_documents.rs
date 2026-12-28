//! Nesting deep enough to exhaust the stack of a recursive function. Tests run on
//! threads with 2 MiB of stack, and an overflow aborts the whole test program.

use jshift::{
    Error, IndexedDocument, Limits, PathSegment, check_depth, check_document, find_value,
    measure_depth, merge_patch, merge_patch_at, mutate_value, parse_jmespath_expr, parse_path,
    project_jmespath, select_from_project_path, validate_unique_keys_deep,
};

const DEEP: usize = 200_000;

fn objects(levels: usize, leaf: &str) -> Vec<u8> {
    ["{\"a\":".repeat(levels), leaf.into(), "}".repeat(levels)]
        .concat()
        .into_bytes()
}

fn arrays(levels: usize) -> Vec<u8> {
    ["[".repeat(levels), "1".into(), "]".repeat(levels)]
        .concat()
        .into_bytes()
}

fn too_deep(limit: usize) -> Error {
    Error::LimitExceeded {
        kind: "depth",
        limit,
        found: limit + 1,
    }
}

#[test]
fn depth_checks_take_any_depth() {
    for doc in [arrays(DEEP), objects(DEEP, "1")] {
        assert_eq!(measure_depth(&doc), Ok(DEEP));
        assert_eq!(check_depth(&doc, DEEP), Ok(()));
        assert_eq!(check_depth(&doc, DEEP - 1), Err(too_deep(DEEP - 1)));
        assert_eq!(check_document(&doc, &Limits::unlimited()), Ok(()));
        assert_eq!(check_document(&doc, &Limits::default()), Err(too_deep(128)));
        // Never closed.
        assert!(measure_depth(&doc[..doc.len() / 2]).is_err());
    }
}

#[test]
fn depth_counts_open_containers() {
    for (doc, depth) in [
        ("1", 0),
        ("[]", 0),
        (" [ ] ", 0),
        ("[1]", 1),
        ("[[],{}]", 1),
        (r#"{"a":[1,{"b":[2]}],"c":3}"#, 4),
        (r#"[ [1 , 2] , { "a" : [ ] } , "[[[" ]"#, 2),
    ] {
        assert_eq!(measure_depth(doc.as_bytes()), Ok(depth), "{doc}");
    }
    for doc in [
        "[",
        "[1",
        "[1,",
        "[1,]",
        "[1 2]",
        "[1}",
        "{",
        "{\"a\"",
        "{\"a\":",
        "{\"a\":1",
        "{\"a\":1,",
        "{\"a\":1,}",
        "{\"a\" 1}",
        "{1:2}",
        "{\"a\":1]",
        "[[1]",
    ] {
        assert!(measure_depth(doc.as_bytes()).is_err(), "{doc}");
    }
}

#[test]
fn duplicate_check_takes_any_depth() {
    assert_eq!(validate_unique_keys_deep(&arrays(DEEP)), Ok(()));
    assert_eq!(validate_unique_keys_deep(&objects(DEEP, "1")), Ok(()));
    let innermost = objects(DEEP, r#"{"k":1,"k":2}"#);
    let first_pos = DEEP * 5 + 1;
    assert_eq!(
        validate_unique_keys_deep(&innermost),
        Err(Error::DuplicateKey {
            key: "k".into(),
            first_pos,
            pos: first_pos + 6,
        })
    );
}

#[test]
fn duplicate_check_keeps_objects_apart() {
    for doc in [
        r#"{"a":{"a":{"a":1}},"b":[{"a":1},{"a":2}],"c":{}}"#,
        r#" [ { "a" : 1 } , [ ] , { "a" : [ { "a" : 2 } ] } ] "#,
        "3",
    ] {
        assert_eq!(validate_unique_keys_deep(doc.as_bytes()), Ok(()), "{doc}");
    }
    for doc in ["[1}", r#"{"a":1]"#, r#"[{"a":1]}"#, r#"[{"a":[1}]"#] {
        assert!(validate_unique_keys_deep(doc.as_bytes()).is_err(), "{doc}");
    }
    // The repeat comes after a nested container has been opened and closed.
    for doc in [
        r#"{"a":{"b":1},"a":2}"#,
        r#"[1,{"a":[{"x":1}],"b":2,"\u0061":3}]"#,
        r#"{"o":[[],{"a":{},"a":[]}]}"#,
    ] {
        let found = validate_unique_keys_deep(doc.as_bytes());
        assert!(matches!(found, Err(Error::DuplicateKey { .. })), "{doc}");
    }
}

/// Enough to overflow a recursive merge; each level is scanned again, so less than [`DEEP`].
const DEEP_PATCH: usize = 20_000;

#[test]
fn a_merge_patch_that_is_too_deep_changes_nothing() {
    let at = parse_path("x.y");
    for levels in [129, DEEP_PATCH] {
        for before in [objects(DEEP_PATCH, "1"), objects(1, "1"), b"{}".to_vec()] {
            let mut doc = before.clone();
            let patch = objects(levels, "2");
            assert_eq!(merge_patch(&mut doc, &patch), Err(too_deep(128)));
            assert!(doc == before);
            assert_eq!(merge_patch_at(&mut doc, &at, &patch), Err(too_deep(128)));
            assert!(doc == before);
        }
    }
}

#[test]
fn a_merge_patch_at_the_limit_applies() {
    let patch = objects(128, "2");
    for before in [&b"{}"[..], b"[]", &objects(128, "1"), &objects(5, "1")] {
        let mut doc = before.to_vec();
        merge_patch(&mut doc, &patch).unwrap();
        assert!(doc == patch);
    }
    // Only the patch's own objects count: not the document, nor arrays it copies.
    let mut doc = objects(DEEP_PATCH, "1");
    merge_patch(&mut doc, br#"{"b":1}"#).unwrap();
    assert!(doc.ends_with(br#"},"b":1}"#));
    let mut doc = b"{}".to_vec();
    merge_patch(
        &mut doc,
        &objects(1, std::str::from_utf8(&arrays(DEEP_PATCH)).unwrap()),
    )
    .unwrap();
    assert_eq!(measure_depth(&doc), Ok(DEEP_PATCH + 1));
}

#[test]
fn path_find_and_mutate_take_any_depth() {
    let levels = DEEP_PATCH;

    // Deep objects: find, mutate, and indexed lookup.
    let mut obj_doc = objects(levels, "1");
    let obj_path = vec![PathSegment::Key("a"); levels];
    assert_eq!(find_value(&obj_doc, &obj_path), Ok(&b"1"[..]));
    let idx = IndexedDocument::empty(&obj_doc);
    assert_eq!(idx.find(&obj_path), Ok(&b"1"[..]));
    mutate_value(&mut obj_doc, &obj_path, b"42").unwrap();
    assert_eq!(find_value(&obj_doc, &obj_path), Ok(&b"42"[..]));

    // Type mismatch and missing key at the bottom of a deep path.
    let mut too_deep_key = obj_path.clone();
    too_deep_key.push(PathSegment::Key("b"));
    assert_eq!(
        find_value(&obj_doc, &too_deep_key),
        Err(Error::TypeMismatch {
            expected: "object",
            found: "primitive/array",
        })
    );
    let mut wrong_leaf = vec![PathSegment::Key("a"); levels - 1];
    wrong_leaf.push(PathSegment::Key("b"));
    assert_eq!(find_value(&obj_doc, &wrong_leaf), Err(Error::PathNotFound));

    // Deep arrays: find and mutate.
    let mut arr_doc = arrays(levels);
    let arr_path = vec![PathSegment::Index(0); levels];
    assert_eq!(find_value(&arr_doc, &arr_path), Ok(&b"1"[..]));
    mutate_value(&mut arr_doc, &arr_path, b"99").unwrap();
    assert_eq!(find_value(&arr_doc, &arr_path), Ok(&b"99"[..]));
}

#[test]
fn jmespath_rejects_excessive_nesting() {
    let n = DEEP_PATCH;
    let cases = [
        format!("{}a{}", "(".repeat(n), ")".repeat(n)),
        format!("{}a", "!".repeat(n)),
        format!("{}a", "&".repeat(n)),
        format!("{}a{}", "[".repeat(n), "]".repeat(n)),
        format!("{}a{}", "{a:".repeat(n), "}".repeat(n)),
        format!("{}a{}", "f(".repeat(n), ")".repeat(n)),
        format!("{}a{}", "[?".repeat(n), "]".repeat(n)),
        format!("a{}", ".a".repeat(n)),
        format!("a{}", "[0]".repeat(n)),
        format!("a{}", "[]".repeat(n)),
        format!("a{}", " | a".repeat(n)),
        format!("a{}", " || a".repeat(n)),
        format!("a{}", " && a".repeat(n)),
    ];
    for expr in &cases {
        assert_eq!(
            parse_jmespath_expr(expr),
            Err(too_deep(128)),
            "expected LimitExceeded for len={}",
            expr.len()
        );
        assert_eq!(
            project_jmespath(br#"{"a":1}"#, expr),
            Err(too_deep(128)),
            "project_jmespath should return LimitExceeded"
        );
    }

    let deep_proj_path = format!("a{}", ".a".repeat(n));
    assert!(matches!(
        select_from_project_path(&deep_proj_path),
        Err(Error::LimitExceeded {
            kind: "depth",
            limit: 128,
            ..
        })
    ));
}

#[test]
fn jmespath_allows_at_limit_and_wide_expressions() {
    // Exact boundary: 128 levels of nesting passes, 129 fails.
    let ok_parens = format!("{}a{}", "(".repeat(128), ")".repeat(128));
    let bad_parens = format!("{}a{}", "(".repeat(129), ")".repeat(129));
    assert_eq!(project_jmespath(br#"{"a":7}"#, &ok_parens).unwrap(), b"7");
    assert_eq!(parse_jmespath_expr(&bad_parens), Err(too_deep(128)));

    let ok_dots = format!("a{}", ".a".repeat(128));
    let bad_dots = format!("a{}", ".a".repeat(129));
    assert!(parse_jmespath_expr(&ok_dots).is_ok());
    assert_eq!(parse_jmespath_expr(&bad_dots), Err(too_deep(128)));

    let ok_proj_path = format!("a{}", ".a".repeat(127));
    let bad_proj_path = format!("a{}", ".a".repeat(128));
    assert!(select_from_project_path(&ok_proj_path).is_ok());
    assert_eq!(select_from_project_path(&bad_proj_path), Err(too_deep(128)));

    // Breadth (flat lists and hashes) is not nesting depth.
    let wide_list = format!("[{}]", vec!["a"; 300].join(","));
    assert!(parse_jmespath_expr(&wide_list).is_ok());
    let wide_hash = format!(
        "{{{}}}",
        (0..300)
            .map(|i| format!("k{i}:a"))
            .collect::<Vec<_>>()
            .join(",")
    );
    assert!(parse_jmespath_expr(&wide_hash).is_ok());
}
