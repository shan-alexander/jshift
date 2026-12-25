//! Strict mode against `serde_json`: hand-written, random and damaged documents.

use jshift::{
    Error, Limits, delete_key_strict, find_value_strict, mutate_value_strict, parse_path,
    upsert_at_path_strict, validate_document,
};
use serde_json::Value;

fn ours(doc: &[u8]) -> bool {
    validate_document(doc, &Limits::default()).is_ok()
}

fn serde(doc: &[u8]) -> bool {
    serde_json::from_slice::<Value>(doc).is_ok()
}

fn show(doc: &[u8]) -> String {
    String::from_utf8_lossy(doc).into_owned()
}

#[test]
fn hand_written_cases_agree_with_serde() {
    let cases: &[&[u8]] = &[
        b"", b" ", b"{}", b"[]", b" { } ", b"0", b"-0", b"01", b"-", b"1.", b".1", b"1.0",
        b"1e", b"1e+", b"1E-2", b"+1", b"01.2.3", b"true", b"false", b"null", b"nul",
        b"nope", b"truex", b"[true false]", b"[1,]", b"[,1]", b"[1,,2]", b"{,}",
        br#"{"a":1,}"#, br#"{"a" 1}"#, br#"{"a":}"#, br#"{a:1}"#, br#"{1:1}"#,
        br#"{"a":1"#, br#"{"a":1}}"#, br#"{"a":1} {"#, br#"{"a":[1}"#, br#"[{"a":1]}"#,
        br#""abc""#, br#""abc"#, br#""\q""#, br#""\u12""#, br#""\u12G4""#, br#""\u0041""#,
        br#""\ud83d\ude00""#, br#""\ud800""#, br#""\udc00""#, br#""\ud800\u0041""#,
        br#""\/\b\f\n\r\t\"\\""#, b"\"a\nb\"", b"\"a\tb\"", b"\"\x00\"", b"\"\x7f\"",
        "\"h\u{e9}llo \u{1F600} long enough to cross a chunk\"".as_bytes(),
        b"\"\xff\"", b"\"abcdefgh\xc3\"", b"\"\xed\xa0\x80\"", b"\xef\xbb\xbf{}",
        b"{}\x0c", b"\x0b{}", br#"{"a":1,"a":2}"#,
    ];
    for &doc in cases {
        assert_eq!(ours(doc), serde(doc), "disagree on {:?}", show(doc));
    }
}

#[test]
fn documented_differences_from_serde() {
    // Valid by the grammar; serde_json::Value cannot hold the number.
    assert!(ours(b"1e400"));
    assert!(!serde(b"1e400"));
    // serde_json stops at its own recursion limit (127 nested containers);
    // `Limits` counts the root as depth 0 and is configurable.
    let nested = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n)).into_bytes();
    assert!(serde(&nested(127)) && ours(&nested(127)));
    assert!(!serde(&nested(128)) && ours(&nested(128)));
    assert!(ours(&nested(129)));
    assert!(matches!(
        validate_document(&nested(130), &Limits::default()),
        Err(Error::LimitExceeded { kind: "depth", .. })
    ));
    // Very deep input with no limit neither overflows the stack nor lies.
    let deep = nested(1_000_000);
    assert!(validate_document(&deep, &Limits::unlimited()).is_ok());
    assert!(validate_document(&deep[1..], &Limits::unlimited()).is_err());
    // Mixed nesting across the inline and spilled parts of the stack.
    let mixed = format!("{}1{}", "[{\"k\":".repeat(150), "}]".repeat(150));
    assert!(validate_document(mixed.as_bytes(), &Limits::unlimited()).is_ok());
    let wrong = mixed.replacen("}]", "]}", 1);
    assert!(validate_document(wrong.as_bytes(), &Limits::unlimited()).is_err());
}

/// xorshift64*: small, seeded, no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }
}

fn space(r: &mut Rng, out: &mut String) {
    if r.below(5) == 0 {
        out.push_str(r.pick(&[" ", "  ", "\n", "\t", "\r\n"]));
    }
}

fn text(r: &mut Rng, out: &mut String) {
    out.push('"');
    for _ in 0..r.below(14) {
        out.push_str(r.pick(&[
            "a", "b", "key", " ", "{", "}", "[", "]", ",", ":", "\\\"", "\\\\", "\\n",
            "\\u0061", "\\ud83d\\ude00", "é", "漢", "0123456789",
        ]));
    }
    out.push('"');
}

fn value(r: &mut Rng, depth: usize, out: &mut String) {
    space(r, out);
    match r.below(if depth > 3 { 4 } else { 6 }) {
        0 => out.push_str(r.pick(&["true", "false", "null"])),
        1 => out.push_str(r.pick(&["0", "-1", "12.5", "3e7", "-0.25E-3", "1234567890123"])),
        2 | 3 => text(r, out),
        4 => {
            out.push('[');
            for i in 0..r.below(5) {
                if i > 0 {
                    out.push(',');
                }
                value(r, depth + 1, out);
            }
            space(r, out);
            out.push(']');
        }
        _ => {
            out.push('{');
            for i in 0..r.below(5) {
                if i > 0 {
                    out.push(',');
                }
                space(r, out);
                text(r, out);
                space(r, out);
                out.push(':');
                value(r, depth + 1, out);
            }
            space(r, out);
            out.push('}');
        }
    }
    space(r, out);
}

fn damage(r: &mut Rng, doc: &mut Vec<u8>) {
    const BYTES: &[u8] = b"{}[],:\"\\ 0123456789.eE+-tfnu\x00\x1f\x80\xc3\xff";
    for _ in 0..1 + r.below(3) {
        if doc.is_empty() {
            return;
        }
        let at = r.below(doc.len());
        let b = BYTES[r.below(BYTES.len())];
        match r.below(4) {
            0 => doc[at] = b,
            1 => doc.insert(at, b),
            2 => {
                doc.remove(at);
            }
            _ => doc.truncate(at),
        }
    }
}

#[test]
fn random_and_damaged_documents_agree_with_serde() {
    let mut r = Rng(0x5EED_0001);
    let (mut good, mut bad) = (0u32, 0u32);
    for _ in 0..40_000 {
        let mut s = String::new();
        value(&mut r, 0, &mut s);
        let mut doc = s.into_bytes();
        assert!(ours(&doc) && serde(&doc), "generated: {:?}", show(&doc));
        damage(&mut r, &mut doc);
        // Damage can produce `1234567E890123`: valid, but not an `f64`.
        let parsed = serde_json::from_slice::<Value>(&doc);
        if parsed.as_ref().is_err_and(|e| e.to_string().starts_with("number out of range")) {
            continue;
        }
        let want = parsed.is_ok();
        assert_eq!(ours(&doc), want, "disagree on {:?}", show(&doc));
        if want { good += 1 } else { bad += 1 }
    }
    assert!(good > 1_000 && bad > 1_000, "good {good} bad {bad}");
}

#[test]
fn strict_edits_refuse_and_leave_the_buffer_alone() {
    type Edit = fn(&mut Vec<u8>) -> Result<(), Error>;
    let cases: &[(&str, Edit)] = &[
        (r#"{"a":1"#, |d| mutate_value_strict(d, &parse_path("a"), b"2")),
        (r#"{"a":1}x"#, |d| mutate_value_strict(d, &parse_path("a"), b"2")),
        (r#"{"a":1,"b":nope}"#, |d| mutate_value_strict(d, &parse_path("a"), b"2")),
        (r#"{"a":1}"#, |d| mutate_value_strict(d, &parse_path("a"), b"2,3")),
        (r#"{"a":1}"#, |d| mutate_value_strict(d, &parse_path("a"), b"01")),
        (r#"{"a":1,"a":2}"#, |d| mutate_value_strict(d, &parse_path("a"), b"3")),
        (r#"{"a":1,"\u0061":2}"#, |d| mutate_value_strict(d, &parse_path("a"), b"3")),
        (r#"{"o":{"a":1},"o":{}}"#, |d| mutate_value_strict(d, &parse_path("o.a"), b"3")),
        (r#"[{"a":1,"a":2}]"#, |d| mutate_value_strict(d, &parse_path("[0].a"), b"3")),
        (r#"{"a":1,"a":2}"#, |d| upsert_at_path_strict(d, &parse_path("a"), b"3")),
        (r#"{"x":{}}"#, |d| upsert_at_path_strict(d, &parse_path("x.y[0]"), b"3")),
        (r#"{"x":{}}"#, |d| upsert_at_path_strict(d, &parse_path("n.m[2].z"), b"3")),
        (r#"{"a":1,"a":2}"#, |d| delete_key_strict(d, &[], "a")),
        (r#"{"a":1,"b":2}x"#, |d| delete_key_strict(d, &[], "a")),
    ];
    for (doc, edit) in cases {
        let mut buf = doc.as_bytes().to_vec();
        assert!(edit(&mut buf).is_err(), "accepted: {doc}");
        assert_eq!(buf, doc.as_bytes(), "changed: {doc}");
    }
    // Duplicates away from the edited path are not this call's business.
    let mut buf = br#"{"a":1,"z":{"q":1,"q":2}}"#.to_vec();
    mutate_value_strict(&mut buf, &parse_path("a"), b"2").unwrap();
    assert_eq!(find_value_strict(&buf, &parse_path("a")).unwrap(), b"2");
}

#[test]
fn strict_edits_on_random_objects_match_serde() {
    let mut r = Rng(0x5EED_0002);
    let keys = ["a", "b", "c", "d"];
    for _ in 0..20_000 {
        let mut doc = String::from("{");
        for i in 0..r.below(5) {
            if i > 0 {
                doc.push(',');
            }
            doc.push_str(&format!("\"{}\":", r.pick(&keys)));
            value(&mut r, 2, &mut doc);
        }
        doc.push('}');
        let key = r.pick(&keys);
        let times = doc.matches(&format!("\"{key}\":")).count();
        let before: Value = serde_json::from_str(&doc).unwrap();
        // Nested objects may reuse the key name; only top-level count matters.
        let top = before.get(key).is_some();
        let mut new = String::new();
        value(&mut r, 2, &mut new);
        let path = parse_path(key);
        let op = r.below(3);
        let mut buf = doc.clone().into_bytes();
        let result = match op {
            0 => mutate_value_strict(&mut buf, &path, new.as_bytes()),
            1 => upsert_at_path_strict(&mut buf, &path, new.as_bytes()),
            _ => delete_key_strict(&mut buf, &[], key),
        };
        match result {
            Ok(()) => {
                let mut want = before.clone();
                let map = want.as_object_mut().unwrap();
                if op == 2 {
                    map.remove(key);
                } else {
                    map.insert(key.into(), serde_json::from_str(&new).unwrap());
                }
                let got: Value = serde_json::from_slice(&buf)
                    .unwrap_or_else(|e| panic!("{e}: {doc} -> {}", show(&buf)));
                assert_eq!(got, want, "op {op} key {key} on {doc}");
            }
            Err(e) => {
                assert_eq!(buf, doc.as_bytes(), "changed on error {e}: {doc}");
                let duplicate = matches!(e, Error::DuplicateKey { .. }) && times > 1;
                assert!(duplicate || (!top && op != 1), "op {op} {key} on {doc}: {e}");
            }
        }
    }
}
