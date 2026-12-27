//! A path that cannot be parsed must not act on the parent or the whole document.

use jshift::{
    Error, IndexedDocument, Path, append_to_array, delete_key, find_value, merge_object_shallow,
    mutate_value, mutate_value_strict, mutate_values, parse_path, rename_key, upsert_at_path,
    upsert_at_path_strict, upsert_object_key,
};

const DOC: &[u8] = br#"{"a":[1,2],"o":{"k":1},"b":3}"#;
const BAD: [&str; 9] = [
    "[", "a[x]", "a[-1]", "a[0", "a[]", "o[x].k", "o.k[", "a[99999999999999999999999999]",
    "new[x]",
];

#[test]
fn nothing_is_read_or_changed() {
    for bad in BAD {
        let path = parse_path(bad);
        assert_eq!(find_value(DOC, &path), Err(Error::PathNotFound), "{bad}");
        assert_eq!(Path::parse(bad).find(DOC), Err(Error::PathNotFound), "{bad}");
        type Edit<'a> = &'a dyn Fn(&mut Vec<u8>) -> Result<(), Error>;
        let edits: [Edit; 10] = [
            &|d| mutate_value(d, &path, b"9"),
            &|d| mutate_value_strict(d, &path, b"9"),
            &|d| mutate_values(d, &[(&path, b"9")]),
            &|d| upsert_at_path(d, &path, b"9"),
            &|d| upsert_at_path_strict(d, &path, b"9"),
            &|d| upsert_object_key(d, &path, "z", b"9"),
            &|d| append_to_array(d, &path, b"9"),
            &|d| delete_key(d, &path, "k"),
            &|d| rename_key(d, &path, "k", "z"),
            &|d| merge_object_shallow(d, &path, br#"{"z":1}"#),
        ];
        for (n, edit) in edits.iter().enumerate() {
            let mut doc = DOC.to_vec();
            assert_eq!(edit(&mut doc), Err(Error::PathNotFound), "{bad} edit {n}");
            assert_eq!(doc, DOC, "{bad} edit {n}");
        }
        let mut index = IndexedDocument::build(DOC, &[]).unwrap();
        assert!(index.index_array_str(bad).is_err(), "{bad}");
        index.index_object(&[]).unwrap();
        assert_eq!(index.find(&path), Err(Error::PathNotFound), "{bad}");
    }
}

#[test]
fn valid_and_empty_paths_are_as_before() {
    assert_eq!(find_value(DOC, &parse_path("")).unwrap(), DOC);
    assert_eq!(find_value(DOC, &parse_path("..a[1].")).unwrap(), b"2");
    assert_eq!(find_value(DOC, &parse_path("o.k")).unwrap(), b"1");
}
