//! Nesting deep enough to exhaust the stack of a recursive function. Tests run on
//! threads with 2 MiB of stack, and an overflow aborts the whole test program.

use jshift::{
    Error, Limits, check_depth, check_document, measure_depth, merge_patch, merge_patch_at,
    parse_path, validate_unique_keys_deep,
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
