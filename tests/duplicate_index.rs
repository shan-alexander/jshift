//! Indexed lookups pick the same member as a path walk when a key repeats.

use jshift::{IndexedDocument, JsonDoc, MapView, TypedDoc, find_value, parse_path, project_jmespath};

const DOC: &[u8] = br#"{"a":1,"a":2,"o":{"k":"x","k":"y"}}"#;

#[test]
fn every_lookup_takes_the_first_duplicate() {
    let index = IndexedDocument::build_full(DOC, &[], &["", "o"]).unwrap();
    for path in ["a", "o.k"] {
        let want = find_value(DOC, &parse_path(path)).unwrap();
        assert_eq!(index.find(&parse_path(path)).unwrap(), want, "{path}");
    }
    let (start, end) = index.object_index(&[]).unwrap().get(b"a").unwrap();
    assert_eq!(&DOC[start..end], b"1");
    let typed = TypedDoc::from_slice(DOC);
    assert_eq!(typed.get::<u64>("a").unwrap(), 1);

    let map: MapView<u64> = MapView::from_object_bytes(br#"{"a":1,"a":2}"#).unwrap();
    assert_eq!(map.get("a").unwrap(), 1);
    assert_eq!(map.index().unwrap().get("a").unwrap(), 1);
    assert_eq!(project_jmespath(DOC, "a").unwrap(), b"1");
}
