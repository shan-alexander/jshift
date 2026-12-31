//! Arrays read by typed conversion follow JSON array syntax.

use jshift::{FromJsonSlice, JsonDoc, ToJsonBytes, TypedDoc};

fn text(input: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(input)
}

#[test]
fn trailing_commas_are_refused() {
    let cases: &[&[u8]] = &[b"[1,]", b"[1,2,]", b"[1, ]", b"[1 ,\n\t\r]", b"[null,]"];
    for input in cases {
        assert_eq!(
            Vec::<Option<i64>>::from_json_slice(input),
            None,
            "{:?}",
            text(input)
        );
        assert_eq!(
            Vec::<String>::from_json_slice(input),
            None,
            "{:?}",
            text(input)
        );
    }
    assert_eq!(Vec::<Vec<i64>>::from_json_slice(b"[[1,], [2]]"), None);
    assert_eq!(Vec::<Vec<i64>>::from_json_slice(b"[[1], [2,]]"), None);
    assert_eq!(Vec::<Vec<i64>>::from_json_slice(b"[[1], [2],]"), None);
    assert_eq!(Option::<Vec<bool>>::from_json_slice(b"[true,]"), None);
}

#[test]
fn bytes_after_the_closing_bracket_are_refused() {
    let suffixes: &[&[u8]] = &[
        b"x",
        b"[2]",
        b"]",
        b",",
        b"}",
        b" [2]",
        b"\nnull",
        b"\0",
        b"\xff",
        b"\x0b",
        b"\x0c",
        "\u{a0}".as_bytes(),
    ];
    for array in [&b"[]"[..], b"[1]", b"[1, 2]"] {
        for suffix in suffixes {
            let mut input = array.to_vec();
            input.extend_from_slice(suffix);
            assert_eq!(
                Vec::<i64>::from_json_slice(&input),
                None,
                "{:?}",
                text(&input)
            );
            assert_eq!(
                Option::<Vec<i64>>::from_json_slice(&input),
                None,
                "{:?}",
                text(&input)
            );
        }
    }
}

#[test]
fn typed_documents_refuse_arrays_with_trailing_data() {
    let trailing_comma = TypedDoc::from_slice(br#"{"items":[1,2,]}"#);
    assert!(trailing_comma.get::<Vec<i64>>("items").is_err());

    let trailing_data = TypedDoc::from_slice(b"[1,2] [3]");
    assert!(trailing_data.get::<Vec<i64>>("").is_err());

    let valid = TypedDoc::from_slice(b" {\"items\": [1, 2]} ");
    assert_eq!(valid.get::<Vec<i64>>("items").unwrap(), vec![1, 2]);
    let root = TypedDoc::from_slice(b"[1, 2]\n");
    assert_eq!(root.get::<Vec<i64>>("").unwrap(), vec![1, 2]);
}

#[test]
fn valid_arrays_and_surrounding_json_whitespace_are_read() {
    assert_eq!(Vec::<i64>::from_json_slice(b"[]"), Some(vec![]));
    assert_eq!(Vec::<i64>::from_json_slice(b" \t[\r\n ]\n"), Some(vec![]));
    assert_eq!(
        Vec::<i64>::from_json_slice(b" \t\r\n[ -1 , 0,2 ] \r\n\t"),
        Some(vec![-1, 0, 2])
    );
    assert_eq!(
        Vec::<Vec<i64>>::from_json_slice(b"[[], [1], [2, 3], []]"),
        Some(vec![vec![], vec![1], vec![2, 3], vec![]])
    );
    assert_eq!(
        Vec::<Option<Vec<i64>>>::from_json_slice(b"[null, [], [1]]"),
        Some(vec![None, Some(vec![]), Some(vec![1])])
    );

    let strings = vec![
        String::new(),
        ",".to_string(),
        "]".to_string(),
        "[".to_string(),
        "\\".to_string(),
        "quote\"".to_string(),
        " ,] trailing".to_string(),
        "é".to_string(),
    ];
    assert_eq!(
        Vec::<String>::from_json_slice(&strings.to_json_bytes()),
        Some(strings)
    );
}

#[test]
fn missing_separators_empty_elements_and_truncated_arrays_are_refused() {
    let cases: &[&[u8]] = &[
        b"",
        b" ",
        b"[",
        b"]",
        b"[1",
        b"[1,",
        b"[1, ",
        b"[1,2",
        b"[,]",
        b"[,1]",
        b"[1,,2]",
        b"[1,,]",
        b"[1 2]",
        b"[1}",
        b"[1;2]",
        b"[1:2]",
        b"[}]",
        b"[\x0b1]",
        b"[1,\x0c2]",
        "[\u{a0}1]".as_bytes(),
    ];
    for input in cases {
        assert_eq!(
            Vec::<i64>::from_json_slice(input),
            None,
            "{:?}",
            text(input)
        );
    }

    let nested = br#"[[1,2],[],[3]]"#;
    for end in 0..nested.len() {
        assert_eq!(
            Vec::<Vec<i64>>::from_json_slice(&nested[..end]),
            None,
            "{:?}",
            text(&nested[..end])
        );
    }
    assert!(Vec::<Vec<i64>>::from_json_slice(nested).is_some());

    for input in [
        br#"["a" "b"]"#.as_slice(),
        br#"["a""b"]"#.as_slice(),
        br#"["a"#.as_slice(),
        br#"["a\"]"#.as_slice(),
        br#"["\"]"#.as_slice(),
    ] {
        assert_eq!(
            Vec::<String>::from_json_slice(input),
            None,
            "{:?}",
            text(input)
        );
    }
    assert_eq!(Vec::<Vec<i64>>::from_json_slice(b"[[1}]]"), None);
    assert_eq!(Vec::<bool>::from_json_slice(b"[true false]"), None);
    assert_eq!(Vec::<bool>::from_json_slice(b"[truefalse]"), None);
}

#[test]
fn short_array_inputs_agree_with_serde_json_on_acceptance() {
    // Every sequence of up to four tokens inside brackets.
    const TOKENS: &[&str] = &["1", ",", " ", "[", "]", "x", "\n"];
    fn check(input: &str) {
        let ours = Vec::<i64>::from_json_slice(input.as_bytes());
        let reference = serde_json::from_str::<Vec<i64>>(input).ok();
        assert_eq!(ours, reference, "{input:?}");
    }
    fn visit(current: &mut String, remaining: usize) {
        check(&format!("[{current}]"));
        check(&format!("[{current}"));
        check(&format!("[1]{current}"));
        if remaining == 0 {
            return;
        }
        for token in TOKENS {
            current.push_str(token);
            visit(current, remaining - 1);
            current.truncate(current.len() - token.len());
        }
    }
    visit(&mut String::new(), 4);
}
