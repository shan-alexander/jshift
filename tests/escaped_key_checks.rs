//! One key, two spellings: the index, duplicate checks and closed validation.

use jshift::{
    DuplicateKeyPolicy, Error, IndexedDocument, check_duplicate_keys, check_duplicate_keys_deep,
    parse_path, project_jmespath, validate_closed, validate_unique_keys,
};

const TWICE: &[u8] = br#"{"\u0061":1,"a":2,"b":{"x\/y":1,"x/y":2}}"#;

#[test]
fn duplicate_checks_see_one_key() {
    assert!(matches!(
        validate_unique_keys(TWICE),
        Err(Error::DuplicateKey { .. })
    ));
    let nested = br#"[{"o":{"x\/y":1,"x/y":2}}]"#;
    assert!(check_duplicate_keys_deep(nested, DuplicateKeyPolicy::Error).is_err());
    let report = check_duplicate_keys(TWICE, DuplicateKeyPolicy::Last).unwrap();
    assert!(report.has_duplicates);
    assert_eq!(report.keys.len(), 2);
    let a = report.get("a").unwrap();
    assert_eq!((a.occurrences, a.value(TWICE)), (2, &b"2"[..]));
    // Distinct keys stay distinct.
    validate_unique_keys(br#"{"\u0061":1,"b":2,"\\u0061":3}"#).unwrap();
}

#[test]
fn closed_validation_compares_decoded_keys() {
    let doc = br#"{"\u0061":1,"q\"":2}"#;
    validate_closed(doc, &["a", "q\""]).unwrap();
    match validate_closed(br#"{"a":1,"\u007a":2}"#, &["a"]) {
        Err(Error::UnknownField { path }) => assert_eq!(path, "z"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn object_index_finds_escaped_keys() {
    let index = IndexedDocument::build_full(TWICE, &[], &[""]).unwrap();
    let object = index.object_index(&[]).unwrap();
    // Byte-for-byte spelling first, as in a path walk.
    let (start, end) = object.get(b"a").unwrap();
    assert_eq!(&TWICE[start..end], b"2");
    assert_eq!(index.find(&parse_path("a")).unwrap(), b"2");
    assert!(object.get(b"c").is_none());
    let only = br#"{"\u0061":1}"#;
    let index = IndexedDocument::build_full(only, &[], &[""]).unwrap();
    assert_eq!(index.find(&parse_path("a")).unwrap(), b"1");
    // Projection does not decode keys, indexed or not.
    assert_eq!(project_jmespath(only, "a").unwrap(), b"null");
}
