//! What the typed conversions read and write is valid JSON, checked against
//! `serde_json` on fixed cases and on random text and bit patterns.

use jshift::{
    FromJsonSlice, JsonDoc, ToJsonBytes, TypedDoc, find_value, from_json_string, mutate_value,
    parse_path, project_jmespath,
};

/// xorshift64*: enough for test data, and no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn text(&mut self, alphabet: &[u8], max_len: usize) -> String {
        let len = 1 + (self.next() >> 32) as usize % max_len;
        (0..len)
            .map(|_| alphabet[(self.next() >> 32) as usize % alphabet.len()] as char)
            .collect()
    }
}

#[test]
fn infinity_and_nan_are_written_as_null() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(bad.to_json_bytes(), b"null");
        assert_eq!((bad as f32).to_json_bytes(), b"null");
        assert_eq!(Some(bad).to_json_bytes(), b"null");

        // `{"n":NaN}` used to be left behind, which no JSON parser reads.
        let mut json = br#"{"n":1.5,"after":true}"#.to_vec();
        mutate_value(&mut json, &parse_path("n"), &bad.to_json_bytes()).unwrap();
        assert_eq!(json, br#"{"n":null,"after":true}"#);
        let n = find_value(&json, &parse_path("n")).unwrap();
        assert_eq!(Option::<f64>::from_json_slice(n), Some(None));
    }
    assert_eq!(
        vec![1.0, f64::INFINITY, -0.25].to_json_bytes(),
        b"[1,null,-0.25]"
    );
}

#[test]
fn numbers_json_does_not_have_are_refused() {
    for text in [
        "+5", "-+5", "007", "-07", "00", ".5", "-.5", "5.", "5.e3", "inf", "-inf", "Infinity",
        "infinity", "NaN", "nan", "", "-", "1e", "1e+", " 5", "5 ", "1_000", "0x10",
    ] {
        let slice = text.as_bytes();
        assert_eq!(f64::from_json_slice(slice), None, "{text:?} as f64");
        assert_eq!(f32::from_json_slice(slice), None, "{text:?} as f32");
        assert_eq!(i64::from_json_slice(slice), None, "{text:?} as i64");
        assert_eq!(u8::from_json_slice(slice), None, "{text:?} as u8");
    }
    // The document scanner lets such a token through, so the typed read has to stop it.
    let doc = TypedDoc::from_slice(br#"{"n":+5}"#);
    assert!(doc.get::<u64>("n").is_err());
}

#[test]
fn numbers_too_large_for_the_type_are_refused() {
    assert_eq!(f64::from_json_slice(b"1e400"), None);
    assert_eq!(f64::from_json_slice(b"-1e400"), None);
    assert_eq!(f32::from_json_slice(b"1e39"), None);
    assert_eq!(f64::from_json_slice(b"1e39"), Some(1e39));
    assert_eq!(f64::from_json_slice(b"1e-400"), Some(0.0));
    assert_eq!(u8::from_json_slice(b"256"), None);
}

#[test]
fn ordinary_numbers_still_read() {
    assert_eq!(u64::from_json_slice(b"0"), Some(0));
    assert_eq!(i64::from_json_slice(b"-0"), Some(0));
    assert_eq!(i8::from_json_slice(b"-128"), Some(-128));
    assert_eq!(
        u64::from_json_slice(b"18446744073709551615"),
        Some(u64::MAX)
    );
    for (text, n) in [
        ("0", 0.0),
        ("0.5", 0.5),
        ("-10", -10.0),
        ("1E+2", 100.0),
        ("0e9", 0.0),
    ] {
        assert_eq!(f64::from_json_slice(text.as_bytes()), Some(n), "{text}");
        assert_eq!(
            f32::from_json_slice(text.as_bytes()),
            Some(n as f32),
            "{text}"
        );
    }
}

#[test]
fn random_number_text_is_read_when_serde_json_reads_it() {
    let mut rng = Rng(1);
    let mut valid = 0;
    for _ in 0..400_000 {
        let text = rng.text(b"0012579..--+eE", 8);
        let ours = f64::from_json_slice(text.as_bytes());
        let theirs = serde_json::from_str::<f64>(&text).ok();
        assert_eq!(ours.is_some(), theirs.is_some(), "{text:?} as f64");
        if let Some(n) = ours {
            valid += 1;
            assert_eq!(Ok(n), text.parse(), "{text:?}");
        }
        assert_eq!(
            u16::from_json_slice(text.as_bytes()),
            serde_json::from_str::<u16>(&text).ok(),
            "{text:?} as u16"
        );
        // serde_json reads `-0` as a float; here it stays the integer 0.
        if text != "-0" {
            assert_eq!(
                i32::from_json_slice(text.as_bytes()),
                serde_json::from_str::<i32>(&text).ok(),
                "{text:?} as i32"
            );
        }
    }
    assert!(valid > 10_000, "only {valid} of the texts were numbers");
}

#[test]
fn random_floats_are_written_so_they_read_back() {
    let mut rng = Rng(2);
    for _ in 0..100_000 {
        let bits = rng.next();
        let n = f64::from_bits(bits);
        let json = n.to_json_bytes();
        serde_json::from_slice::<serde_json::Value>(&json).unwrap();
        let back = Option::<f64>::from_json_slice(&json).unwrap();
        assert_eq!(back.map(f64::to_bits), n.is_finite().then_some(bits));

        let bits = (bits >> 32) as u32;
        let n = f32::from_bits(bits);
        let json = n.to_json_bytes();
        serde_json::from_slice::<serde_json::Value>(&json).unwrap();
        let back = Option::<f32>::from_json_slice(&json).unwrap();
        assert_eq!(back.map(f32::to_bits), n.is_finite().then_some(bits));
    }
}

#[test]
fn projected_numbers_are_valid_json() {
    let json = br#"{"text":["inf","+5","007","1.5","NaN"],"big":[1e308,1e308],"huge":[3,1e400,2]}"#;
    let project = |expr: &str| String::from_utf8(project_jmespath(json, expr).unwrap()).unwrap();
    for i in [0, 1, 2, 4] {
        assert_eq!(
            project(&format!("to_number(text[{i}])")),
            "null",
            "text[{i}]"
        );
    }
    assert_eq!(project("to_number(text[3])"), "1.5");
    // An overflowing result used to come out as `inf`.
    assert_eq!(project("sum(big)"), "null");
    assert_eq!(project("max(huge)"), "null");
    // Too large to compute with, but still a number: it sorts last.
    assert_eq!(project("sort(huge)"), "[2,3,1e400]");
}

#[test]
fn unicode_escapes_need_four_hex_digits() {
    assert_eq!(from_json_string(br#""\u0041""#).as_deref(), Some("A"));
    assert_eq!(from_json_string(br#""\u+041""#), None);
    assert_eq!(
        from_json_string(br#""\ud83d\ude00""#).as_deref(),
        Some("😀")
    );
    assert_eq!(from_json_string(br#""\ud83d\u+e00""#), None);

    let mut rng = Rng(3);
    let mut valid = 0;
    for _ in 0..400_000 {
        // Escapes in pairs, so that surrogate pairs come up.
        let text = format!(
            "\"\\u{}\\u{}\"",
            rng.text(b"00dD8cCeF+", 5),
            rng.text(b"00dD8cCeF+", 5)
        );
        let ours = from_json_string(text.as_bytes());
        valid += usize::from(ours.is_some());
        assert_eq!(ours, serde_json::from_str(&text).ok(), "{text}");
    }
    assert!(valid > 1_000, "only {valid} of the texts were strings");
}
