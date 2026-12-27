//! Bugs found by `random_edits`, each as its smallest case.

use jshift::{
    Error, IndexedDocument, TypedDoc, append_to_array, array_len, find_value, merge_object_shallow,
    merge_patch, mutate_value, parse_path, prepend_to_array, rename_key, upsert_at_path,
    upsert_object_key,
};

#[test]
fn merge_patch_keeps_a_document_that_starts_with_whitespace() {
    // The whole document used to be replaced by `{}` before the patch went in.
    let mut json = b"\n{\"keep\":1,\"old\":2}\n".to_vec();
    merge_patch(&mut json, br#"{"old":null,"new":3}"#).unwrap();
    assert_eq!(json, b"\n{\"keep\":1,\"new\":3}\n");
}

#[test]
fn root_edits_accept_whitespace_around_the_document() {
    let mut json = b"[1,2]\n".to_vec();
    append_to_array(&mut json, &[], b"3").unwrap();
    prepend_to_array(&mut json, &[], b"0").unwrap();
    assert_eq!(json, b"[0,1,2,3]\n");
    assert_eq!(array_len(&json, &[]), Ok(4));

    let mut json = b" {\"a\":1}\n".to_vec();
    upsert_object_key(&mut json, &[], "b", b"2").unwrap();
    merge_object_shallow(&mut json, &[], br#"{"c":3}"#).unwrap();
    rename_key(&mut json, &[], "a", "z").unwrap();
    assert_eq!(json, b" {\"z\":1,\"b\":2,\"c\":3}\n");
}

#[test]
fn empty_path_is_the_value_without_outer_whitespace() {
    assert_eq!(find_value(b" \t[1, 2]\r\n", &[]).unwrap(), b"[1, 2]");
    let mut json = b"{\"a\":1}\n".to_vec();
    mutate_value(&mut json, &[], b"[]").unwrap();
    assert_eq!(json, b"[]\n");
    // No value to trim to: replaced whole, as before.
    let mut blank = b" \n".to_vec();
    mutate_value(&mut blank, &[], b"1").unwrap();
    assert_eq!(blank, b"1");
}

#[test]
fn root_array_index_accepts_outer_whitespace() {
    let mut doc = IndexedDocument::empty(b"\n[10, 20]\n");
    doc.index_array(&[]).unwrap();
    assert_eq!(doc.array_len(&[]), Some(2));
    assert_eq!(doc.find(&parse_path("[1]")).unwrap(), b"20");
}

#[test]
fn refused_upsert_leaves_the_document_alone() {
    // The missing parents used to stay behind: `{"x":1,"a":{}}`.
    for path in ["a.b[0]", "a.b.c[0].d", "a[0]"] {
        let mut json = br#"{"x":1}"#.to_vec();
        let result = upsert_at_path(&mut json, &parse_path(path), b"1");
        assert!(matches!(result, Err(Error::InvalidPath { .. })), "{path}");
        assert_eq!(json, br#"{"x":1}"#, "{path}");
    }
}

#[test]
fn upsert_creates_every_missing_parent() {
    let mut json = b"{\"x\":{\"y\":1}}\n".to_vec();
    upsert_at_path(&mut json, &parse_path("x.a.b.c"), b"[1]").unwrap();
    assert_eq!(json, b"{\"x\":{\"y\":1,\"a\":{\"b\":{\"c\":[1]}}}}\n");
}

#[test]
fn typed_doc_merges_into_a_document_ending_in_a_newline() {
    let mut doc = TypedDoc::from_slice(b"{\"a\":1}\n");
    doc.merge_shallow("", br#"{"b":2}"#).unwrap();
    assert_eq!(doc.as_mut_vec(), b"{\"a\":1,\"b\":2}\n");
}
