//! Bugs found by `random_edits`, each as its smallest case.

use jshift::{
    Error, IndexedDocument, TypedDoc, append_to_array, array_len, find_value, merge_object_shallow,
    merge_patch, merge_patch_at, mutate_value, parse_path, prepend_to_array, rename_key, upsert_at_path,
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

#[test]
fn failed_merge_leaves_the_document_alone() {
    // Each used to fail after some of the patch, or its first step, was applied.
    let cases: [(&str, &str); 6] = [
        ("[1,2]", r#"{"a" 1}"#),
        (r#"{"a":1}"#, r#"{"a":2,"b":{"c":1,"d" 2}}"#),
        (r#"{"a":1,"b":[]}"#, r#"{"a":null,"b":{"c":1,"d":}}"#),
        (r#"{"a":1,"o":{"x":1}}"#, r#"{"a":2,"o":{"x":2,"\u12":3}}"#),
        (r#"{"o":{"x":1}}"#, r#"{"o":{"x":[1}}"#),
        // The document is broken, after the first key the patch names.
        (r#"{"a":1,"b" 2}"#, r#"{"a":5,"c":3}"#),
    ];
    for (document, patch) in cases {
        let mut json = document.as_bytes().to_vec();
        assert!(merge_patch(&mut json, patch.as_bytes()).is_err(), "{document} {patch}");
        assert_eq!(json, document.as_bytes(), "{patch}");

        // The same one level down.
        let nested = format!(r#"{{"in":{document}}}"#);
        let mut json = nested.clone().into_bytes();
        let path = parse_path("in");
        assert!(merge_patch_at(&mut json, &path, patch.as_bytes()).is_err(), "{nested} {patch}");
        assert_eq!(json, nested.as_bytes(), "{patch}");
    }

    let mut json = br#"{"a":1,"b":2"#.to_vec();
    assert!(merge_patch(&mut json, br#"{"a":null,"c":3}"#).is_err());
    assert_eq!(json, br#"{"a":1,"b":2"#);

    let mut json = br#"{"a":1,"b" 2}"#.to_vec();
    assert!(merge_object_shallow(&mut json, &[], br#"{"a":5,"c":3}"#).is_err());
    assert_eq!(json, br#"{"a":1,"b" 2}"#);
}

#[test]
fn merge_deletes_neighbours_with_their_commas() {
    let cases = [
        (r#"{"b":null,"c":null}"#, r#"{"a":1,"d":4}"#),
        (r#"{"a":null,"b":null}"#, r#"{"c":3,"d":4}"#),
        (r#"{"d":null,"c":null}"#, r#"{"a":1,"b":2}"#),
        (r#"{"a":null,"c":null}"#, r#"{"b":2,"d":4}"#),
        (r#"{"a":null,"b":null,"c":null,"d":null}"#, "{}"),
        (r#"{"a":null,"b":null,"c":null,"d":null,"e":5}"#, r#"{"e":5}"#),
        (r#"{"e":5,"d":null}"#, r#"{"a":1,"b":2,"c":3,"e":5}"#),
        (r#"{"e":null,"z":{"y":null}}"#, r#"{"a":1,"b":2,"c":3,"d":4,"z":{}}"#),
    ];
    for (patch, expected) in cases {
        for spaced in [false, true] {
            let mut json = br#"{"a":1,"b":2,"c":3,"d":4}"#.to_vec();
            if spaced {
                json = b"{ \"a\": 1 ,\n \"b\": 2 ,\n \"c\": 3 ,\n \"d\": 4 }".to_vec();
            }
            merge_patch(&mut json, patch.as_bytes()).unwrap();
            json.retain(|b| !b.is_ascii_whitespace());
            assert_eq!(String::from_utf8(json).unwrap(), expected, "{patch}");
        }
    }
}

#[test]
fn merge_takes_the_last_of_a_repeated_key() {
    let mut json = br#"{"a":{"x":1}}"#.to_vec();
    merge_patch(&mut json, br#"{"a":{"b":1},"\u0061":{"c":2},"n":1,"n":null}"#).unwrap();
    assert_eq!(json, br#"{"a":{"x":1,"c":2}}"#);
}
