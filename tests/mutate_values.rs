//! `mutate_values` and large resizes against one-edit-at-a-time results.

use jshift::{Error, mutate_value, mutate_values, parse_path};

fn next(state: &mut u64) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 1) as usize
}

#[test]
fn matches_sequential_edits_on_random_documents() {
    let mut state = 0x5EED_0004u64;
    let text = |n: usize| format!("\"{}\"", "x".repeat(n));
    for round in 0..4_000 {
        let count = 1 + next(&mut state) % 8;
        let members: Vec<String> = (0..count)
            .map(|i| format!("\"k{i}\": {}", text(next(&mut state) % 600)))
            .collect();
        // Siblings at the root, or one level down (both take the single pass).
        let nested = round % 2 == 0;
        let doc = if nested {
            format!("{{\"o\":{{{}}},\"z\":1}}", members.join(","))
        } else {
            format!("{{{}}}", members.join(" , "))
        };
        let mut picked: Vec<usize> = (0..count).filter(|_| next(&mut state) % 2 == 0).collect();
        if picked.is_empty() {
            picked.push(0);
        }
        // Out of document order on purpose.
        if next(&mut state) % 2 == 0 {
            picked.reverse();
        }
        let names: Vec<String> = picked
            .iter()
            .map(|i| if nested { format!("o.k{i}") } else { format!("k{i}") })
            .collect();
        let values: Vec<String> = picked
            .iter()
            .map(|_| text(next(&mut state) % 900))
            .collect();
        let paths: Vec<_> = names.iter().map(|n| parse_path(n)).collect();
        let edits: Vec<(&[jshift::PathSegment], &[u8])> = paths
            .iter()
            .zip(&values)
            .map(|(p, v)| (p.as_slice(), v.as_bytes()))
            .collect();
        let mut want = doc.clone().into_bytes();
        for (path, value) in &edits {
            mutate_value(&mut want, path, value).unwrap();
        }
        serde_json::from_slice::<serde_json::Value>(&want).unwrap();
        let mut got = doc.into_bytes();
        mutate_values(&mut got, &edits).unwrap();
        assert_eq!(got, want, "round {round}");
    }
}

#[test]
fn mixed_paths_escaped_keys_and_errors() {
    let doc = br#"{"a":[10,20],"b":{"c":1},"\u0064":4}"#;
    let (a1, bc, d, b, missing) = (
        parse_path("a[1]"),
        parse_path("b.c"),
        parse_path("d"),
        parse_path("b"),
        parse_path("nope"),
    );
    let mut buf = doc.to_vec();
    mutate_values(&mut buf, &[(&a1, b"200000"), (&bc, b"[]"), (&d, b"5")]).unwrap();
    assert_eq!(buf, br#"{"a":[10,200000],"b":{"c":[]},"\u0064":5}"#);

    for bad in [[&d, &missing], [&d, &d], [&b, &bc]] {
        let mut buf = doc.to_vec();
        let edits: [(&[jshift::PathSegment], &[u8]); 2] = [(bad[0], b"1"), (bad[1], b"2")];
        assert!(mutate_values(&mut buf, &edits).is_err());
        assert_eq!(buf, doc);
    }
    let mut buf = doc.to_vec();
    assert_eq!(
        mutate_values(&mut buf, &[(&missing, b"1")]),
        Err(Error::PathNotFound)
    );
    mutate_values(&mut buf, &[]).unwrap();
    assert_eq!(buf, doc);
}
