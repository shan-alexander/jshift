//! JMESPath compares, sorts and rewrites values by what they mean, however the
//! document happens to spell them.

use jshift::project_jmespath;

fn run(json: &str, expr: &str) -> String {
    let out =
        project_jmespath(json.as_bytes(), expr).unwrap_or_else(|e| panic!("{expr} on {json}: {e}"));
    String::from_utf8(out).expect("output is UTF-8")
}

fn check(cases: &[(&str, &str, &str)]) {
    for (json, expr, want) in cases {
        assert_eq!(run(json, expr), *want, "{expr} on {json}");
    }
}

#[test]
fn escaped_text_equals_plain_text() {
    check(&[
        (r#"{"a":"caf\u00e9"}"#, "a == 'café'", "true"),
        (r#"{"a":"caf\u00e9"}"#, "a != 'café'", "false"),
        (r#"{"a":"a\/b","b":"a/b"}"#, "a == b", "true"),
        (r#"{"a":"\ud83d\ude00","b":"😀"}"#, "a == b", "true"),
        (r#"{"a":"\u0061","b":"b"}"#, "a == b", "false"),
        (r#"{"a":"\u0061","b":"b"}"#, "a < b", "true"),
        (
            r#"{"l":[{"n":"caf\u00e9"},{"n":"café"},{"n":"tea"}]}"#,
            "l[?n == 'café']",
            r#"[{"n":"caf\u00e9"},{"n":"café"}]"#,
        ),
        // Text that looks like a number is still text.
        (r#"{"a":"1","b":1}"#, "a == b", "false"),
    ]);
}

#[test]
fn arrays_and_objects_are_equal_by_value() {
    check(&[
        (r#"{"a":[1.0, "x"],"b":[1,"\u0078"]}"#, "a == b", "true"),
        (
            r#"{"a":{"x":1,"y":[2]},"b":{ "y" : [ 2e0 ], "\u0078" : 1 }}"#,
            "a == b",
            "true",
        ),
        (r#"{"a":{"x":1,"y":2},"b":{"x":1}}"#, "a == b", "false"),
        (r#"{"a":{"x":1},"b":{"x":1,"y":2}}"#, "a == b", "false"),
        (r#"{"a":{"x":1},"b":{"y":1}}"#, "a == b", "false"),
        (r#"{"a":[1,2],"b":[2,1]}"#, "a == b", "false"),
        (r#"{"a":[1],"b":[1,2]}"#, "a == b", "false"),
        (r#"{"a":[],"b":{}}"#, "a == b", "false"),
        (r#"{"a":[[]],"b":[{}]}"#, "a == b", "false"),
        (r#"{"a":[ ],"b":[]}"#, "a == b", "true"),
        (r#"{"a":[null, true],"b":[null,true]}"#, "a == b", "true"),
        (r#"{"a":[null],"b":[false]}"#, "a == b", "false"),
        // The first of two equal keys counts, as when a path reads it.
        (r#"{"a":{"x":1,"x":2},"b":{"x": 1}}"#, "a == b", "true"),
        (r#"{"a":{"x":1,"x":2},"b":{"x": 2}}"#, "a == b", "false"),
    ]);
}

#[test]
fn deeply_nested_values_can_be_compared() {
    const DEPTH: usize = 100_000;
    for (open, close) in [("[", "]"), (r#"{"k":"#, "}")] {
        let nest = |x: &str| format!("{}{x}{}", open.repeat(DEPTH), close.repeat(DEPTH));
        let doc = format!(
            r#"{{"a":{},"b":{},"c":{}}}"#,
            nest("1"),
            nest("1.0"),
            nest("2")
        );
        assert_eq!(run(&doc, "a == b"), "true");
        assert_eq!(run(&doc, "a == c"), "false");
    }
}

#[test]
fn large_integers_keep_their_digits() {
    check(&[
        (
            r#"{"a":9007199254740993,"b":9007199254740992}"#,
            "a == b",
            "false",
        ),
        (
            r#"{"a":9007199254740993,"b":9007199254740992}"#,
            "a > b",
            "true",
        ),
        (
            r#"{"a":-9007199254740993,"b":-9007199254740992}"#,
            "a < b",
            "true",
        ),
        (
            r#"{"a":9007199254740992,"b":9007199254740992.0}"#,
            "a == b",
            "true",
        ),
        (
            r#"{"l":[9007199254740993,9007199254740992,3]}"#,
            "sort(l)",
            "[3,9007199254740992,9007199254740993]",
        ),
        (
            r#"{"l":[9007199254740993,9007199254740992]}"#,
            "max(l)",
            "9007199254740993",
        ),
        (
            r#"{"l":[9007199254740993,9007199254740992]}"#,
            "min(l)",
            "9007199254740992",
        ),
        (
            r#"{"l":[9007199254740993]}"#,
            "contains(l, `9007199254740992`)",
            "false",
        ),
    ]);
}

/// The order must be consistent, or the standard library's sort may panic.
#[test]
fn sorting_mixed_spellings_of_large_numbers_is_consistent() {
    let spellings = [
        "9007199254740993",
        "9007199254740992.0",
        "9007199254740992",
        "9.007199254740992e15",
        "9007199254740994",
        "9007199254740991",
        "1e400",
        "-1e400",
        "-9007199254740993",
        "-9007199254740992.0",
    ];
    let list: Vec<&str> = (0..500).map(|i| spellings[i * 7 % 10]).collect();
    let doc = format!(r#"{{"l":[{}]}}"#, list.join(","));
    let sorted = run(&doc, "sort(l)");
    let sorted: Vec<&str> = sorted.trim_matches(['[', ']']).split(',').collect();
    assert_eq!(sorted.len(), 500);
    for pair in sorted.windows(2) {
        let doc = format!(r#"{{"a":{},"b":{}}}"#, pair[0], pair[1]);
        assert_eq!(run(&doc, "a <= b"), "true", "{doc}");
    }
}

#[test]
fn sorting_uses_the_text_not_its_spelling() {
    check(&[
        (
            r#"{"l":["\u0062","a","c"]}"#,
            "sort(l)",
            r#"["a","\u0062","c"]"#,
        ),
        (r#"{"l":["b","\u0061"]}"#, "min(l)", r#""a""#),
        (r#"{"l":["\ud83d\ude00","a"]}"#, "max(l)", r#""😀""#),
        (
            r#"{"l":[{"k":"\u0062"},{"k":"a"}]}"#,
            "sort_by(l, &k)",
            r#"[{"k":"a"},{"k":"\u0062"}]"#,
        ),
        (
            r#"{"l":[{"k":"b"},{"k":"\u0061"}]}"#,
            "min_by(l, &k)",
            r#"{"k":"\u0061"}"#,
        ),
        (
            r#"{"l":[{"k":"b"},{"k":"\u0063"}]}"#,
            "max_by(l, &k)",
            r#"{"k":"\u0063"}"#,
        ),
        // Equal keys keep their order.
        (
            r#"{"l":[{"k":"b"},{"k":"\u0061","i":1},{"k":"a","i":2}]}"#,
            "sort_by(l, &k)[*].i",
            "[1,2]",
        ),
    ]);
}

#[test]
fn sort_by_still_refuses_keys_that_cannot_be_ordered() {
    for list in [
        r#"[{"k":1},{"k":"a"}]"#,
        r#"[{"k":1},{"k":2},{"k":true}]"#,
        r#"[{"k":null}]"#,
    ] {
        let doc = format!(r#"{{"l":{list}}}"#);
        assert!(
            project_jmespath(doc.as_bytes(), "sort_by(l, &k)").is_err(),
            "{list}"
        );
    }
    assert_eq!(
        run(r#"{"l":[{"k":true}]}"#, "sort_by(l, &k)"),
        r#"[{"k":true}]"#
    );
}

#[test]
fn grouping_puts_equal_keys_together() {
    check(&[
        (
            r#"{"l":[{"k":"é"},{"k":"x"},{"k":"\u00e9"}]}"#,
            "group_by(l, &k)",
            r#"[[{"k":"é"},{"k":"\u00e9"}],[{"k":"x"}]]"#,
        ),
        (
            r#"{"l":[{"k":1},{"k":"1"},{"k":1.0},{"k":-0},{"k":0}]}"#,
            "group_by(l, &k)",
            r#"[[{"k":1},{"k":1.0}],[{"k":"1"}],[{"k":-0},{"k":0}]]"#,
        ),
        (
            r#"{"l":[{"k":9007199254740993},{"k":9007199254740992},{"k":9007199254740992.0}]}"#,
            "group_by(l, &k)",
            r#"[[{"k":9007199254740993}],[{"k":9007199254740992},{"k":9007199254740992.0}]]"#,
        ),
    ]);
}

#[test]
fn contains_finds_equal_values() {
    check(&[
        (r#"{"l":["\u0061"]}"#, "contains(l, 'a')", "true"),
        (r#"{"l":[1.0]}"#, "contains(l, `1`)", "true"),
        (
            r#"{"l":[{"a":1, "b":2}],"x":{"b":2,"a":1}}"#,
            "contains(l, x)",
            "true",
        ),
        (r#"{"s":"abc"}"#, "contains(s, '')", "true"),
        (r#"{"s":""}"#, "contains(s, '')", "true"),
        (r#"{"s":"a\u0062c"}"#, "contains(s, 'bc')", "true"),
        (r#"{"s":"abc"}"#, "contains(s, 'cb')", "false"),
    ]);
}

#[test]
fn string_functions_see_the_decoded_text() {
    check(&[
        (r#"{"s":"日本"}"#, "reverse(s)", r#""本日""#),
        (r#"{"s":"a\"b"}"#, "reverse(s)", r#""b\"a""#),
        (r#"{"s":"\ud83d\ude00x"}"#, "reverse(s)", r#""x😀""#),
        (r#"{"s":"\ud83d\ude00"}"#, "length(s)", "1"),
        (r#"{"s":"\ud83d\ude00!"}"#, "starts_with(s, '😀')", "true"),
        (r#"{"s":"!\ud83d\ude00"}"#, "ends_with(s, '😀')", "true"),
        (r#"{"l":["\ud83d\ude00","a"]}"#, "join('-', l)", r#""😀-a""#),
        (r#"{"s":"\u0034\u0032"}"#, "to_number(s)", "42"),
    ]);
}
