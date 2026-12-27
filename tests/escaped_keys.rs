//! Keys written with escapes are found by their plain spelling.

use jshift::{
    Error, IndexedDocument, delete_key, find_value, mutate_value,
    mutate_value_strict, parse_path, rename_key, upsert_at_path, upsert_object_key,
};

const DOC: &[u8] = br#"{"o":{"\u0061":1,"b":2},"\u006c":[{"x\/y":3}]}"#;

fn path(s: &str) -> Vec<jshift::PathSegment<'_>> {
    parse_path(s)
}

#[test]
fn find_and_mutate() {
    assert_eq!(find_value(DOC, &path("o.a")).unwrap(), b"1");
    assert_eq!(find_value(DOC, &path("l[0].x/y")).unwrap(), b"3");
    // The on-wire spelling still works.
    assert_eq!(find_value(DOC, &path(r"o.\u0061")).unwrap(), b"1");
    let mut doc = DOC.to_vec();
    mutate_value(&mut doc, &path("o.a"), b"9").unwrap();
    assert_eq!(find_value(&doc, &path("o.a")).unwrap(), b"9");
    mutate_value_strict(&mut doc, &path("o.a"), b"8").unwrap();
    assert_eq!(find_value(&doc, &path("o.a")).unwrap(), b"8");
}

#[test]
fn upsert_delete_and_rename_do_not_add_a_second_member() {
    let start = br#"{"\u0061":1,"b":2}"#;
    let want = br#"{"\u0061":7,"b":2}"#;
    let mut doc = start.to_vec();
    upsert_at_path(&mut doc, &path("a"), b"7").unwrap();
    assert_eq!(doc, want);
    let mut doc = start.to_vec();
    upsert_object_key(&mut doc, &[], "a", b"7").unwrap();
    assert_eq!(doc, want);
    let mut doc = start.to_vec();
    delete_key(&mut doc, &[], "a").unwrap();
    assert_eq!(doc, br#"{"b":2}"#);
    let mut doc = start.to_vec();
    assert!(rename_key(&mut doc, &[], "b", "a").is_err());
    assert_eq!(doc, start);
    rename_key(&mut doc, &[], "a", "c").unwrap();
    assert_eq!(doc, br#"{"c":1,"b":2}"#);
}

#[test]
fn a_byte_for_byte_match_still_wins() {
    // Before escaped keys were understood, `a` meant the second member here.
    let doc = br#"{"\u0061":1,"a":2}"#;
    assert_eq!(find_value(doc, &path("a")).unwrap(), b"2");
    let mut buf = doc.to_vec();
    delete_key(&mut buf, &[], "a").unwrap();
    assert_eq!(buf, br#"{"\u0061":1}"#);
    // Two escaped spellings: the first one.
    let doc = br#"{"\u0061":1,"\u0061":2}"#;
    assert_eq!(find_value(doc, &path("a")).unwrap(), b"1");
}

#[test]
fn misses_and_errors_are_unchanged() {
    assert_eq!(find_value(DOC, &path("o.c")), Err(Error::PathNotFound));
    // A broken object is still an error, not a fallback hit.
    assert!(matches!(
        find_value(br#"{"\u0061":1,"#, &path("a")),
        Err(Error::InvalidJsonSyntax { .. })
    ));
}

#[test]
fn indexed_lookup_agrees() {
    let mut index = IndexedDocument::build_structural(DOC).unwrap();
    index.index_object(&path("o")).unwrap();
    assert_eq!(index.find(&path("o.a")).unwrap(), b"1");
    assert_eq!(index.find(&path("o.b")).unwrap(), b"2");
    assert_eq!(index.find(&path("o.c")), Err(Error::PathNotFound));
}
