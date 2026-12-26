//! Random valid documents and random edits, checked against the same edit made on
//! a `serde_json::Value`.
//!
//! Every edit must give valid JSON with the expected contents, or fail and leave
//! the buffer byte for byte as it was. Seeds are fixed, so a failure repeats; the
//! message names the seed and shows the document.
//!
//! Documents have unique keys, random whitespace, randomly escaped strings, and
//! strings and containers long enough to cross the 64-byte block scanner.

use jshift::{
    Limits, PathSegment, append_to_array, array_len, delete_index, delete_key, find_value,
    from_json_string, insert_array_element, merge_object_shallow, merge_patch_at, mutate_value,
    mutate_values, prepend_to_array, rename_key, upsert_at_path, upsert_object_key,
    validate_document,
};
use serde_json::{Map, Value};

const SEEDS: u64 = 4_000;
const EDITS_PER_DOCUMENT: usize = 6;

/// xorshift64*: enough for test data, and no dependency.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        ((self.next() >> 32) as usize) % n
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }
}

const KEYS: &[&str] = &[
    "a",
    "b",
    "id",
    "name",
    "",
    " ",
    "a.b",
    "0",
    "a b",
    "é",
    "日本",
    "😀",
    "q\"q",
    "tab\tkey",
    "nl\n",
    "sl/ash",
    "back\\",
    "\\\\",
    "{",
    "]",
    ",",
    ":",
    "\u{1}",
    "\u{7f}",
    "null",
    "a_key_that_is_longer_than_one_sixty_four_byte_block_of_the_scanner_________",
];

const PIECES: &[&str] = &[
    "x",
    "word ",
    "\"",
    "\\",
    "\\\\",
    "\n",
    "\t",
    "\u{0}",
    "\u{1f}",
    "{",
    "}",
    "[",
    "]",
    ",",
    ":",
    "/",
    "é",
    "😀",
    "\u{2028}",
    "u0041",
    "                              ",
];

const NUMBERS: &[&str] = &[
    "0",
    "-0.0",
    "1",
    "-7",
    "42",
    "1.5",
    "-2.25",
    "1e3",
    "1E-2",
    "18446744073709551615",
    "-9223372036854775808",
];

fn text(rng: &mut Rng) -> String {
    let pieces = if rng.one_in(8) { 40 } else { 5 };
    (0..rng.below(pieces)).map(|_| rng.pick(PIECES)).collect()
}

fn value(rng: &mut Rng, depth: usize) -> Value {
    let kinds = if depth == 0 { 4 } else { 8 };
    match rng.below(kinds) {
        0 => Value::Null,
        1 => Value::Bool(rng.one_in(2)),
        2 => serde_json::from_str(rng.pick(NUMBERS)).unwrap(),
        3 => Value::String(text(rng)),
        4 | 5 => {
            let len = if rng.one_in(10) { 30 } else { rng.below(5) };
            Value::Array((0..len).map(|_| value(rng, depth - 1)).collect())
        }
        _ => Value::Object(object(rng, depth)),
    }
}

fn object(rng: &mut Rng, depth: usize) -> Map<String, Value> {
    let len = if rng.one_in(10) { 15 } else { rng.below(6) };
    (0..len)
        .map(|_| (rng.pick(KEYS).to_string(), value(rng, depth - 1)))
        .collect()
}

fn space(rng: &mut Rng, out: &mut Vec<u8>) {
    if rng.one_in(3) {
        for _ in 0..=rng.below(3) {
            out.push(b" \t\n\r"[rng.below(4)]);
        }
    }
}

fn unicode_escape(rng: &mut Rng, c: char, out: &mut Vec<u8>) {
    for unit in c.encode_utf16(&mut [0; 2]) {
        let hex = if rng.one_in(2) {
            format!("\\u{unit:04x}")
        } else {
            format!("\\u{unit:04X}")
        };
        out.extend_from_slice(hex.as_bytes());
    }
}

fn print_string(rng: &mut Rng, s: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for c in s.chars() {
        let short = match c {
            '"' => Some("\\\""),
            '\\' => Some("\\\\"),
            '\n' => Some("\\n"),
            '\t' => Some("\\t"),
            '/' => Some("\\/"),
            _ => None,
        };
        let must_escape = c < ' ' || c == '"' || c == '\\';
        if rng.one_in(12) {
            unicode_escape(rng, c, out);
        } else if let Some(short) = short.filter(|_| must_escape || rng.one_in(2)) {
            out.extend_from_slice(short.as_bytes());
        } else if must_escape {
            unicode_escape(rng, c, out);
        } else {
            out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        }
    }
    out.push(b'"');
}

/// `v` as JSON text, with whitespace anywhere it is allowed inside the value.
fn print(rng: &mut Rng, v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::String(s) => print_string(rng, s, out),
        Value::Array(items) => {
            out.push(b'[');
            space(rng, out);
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                    space(rng, out);
                }
                print(rng, item, out);
                space(rng, out);
            }
            out.push(b']');
        }
        Value::Object(members) => {
            out.push(b'{');
            space(rng, out);
            for (i, (key, item)) in members.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                    space(rng, out);
                }
                print_string(rng, key, out);
                space(rng, out);
                out.push(b':');
                space(rng, out);
                print(rng, item, out);
                space(rng, out);
            }
            out.push(b'}');
        }
        scalar => out.extend_from_slice(scalar.to_string().as_bytes()),
    }
}

fn printed(rng: &mut Rng, v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    print(rng, v, &mut out);
    out
}

#[derive(Clone, Debug, PartialEq)]
enum Step {
    Key(String),
    Index(usize),
}

fn segments(path: &[Step]) -> Vec<PathSegment<'_>> {
    path.iter()
        .map(|s| match s {
            Step::Key(k) => PathSegment::Key(k),
            Step::Index(i) => PathSegment::Index(*i),
        })
        .collect()
}

/// The path of every value in `v`, parents first.
fn all_paths(v: &Value, here: &mut Vec<Step>, out: &mut Vec<Vec<Step>>) {
    out.push(here.clone());
    match v {
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                here.push(Step::Index(i));
                all_paths(item, here, out);
                here.pop();
            }
        }
        Value::Object(members) => {
            for (key, item) in members {
                here.push(Step::Key(key.clone()));
                all_paths(item, here, out);
                here.pop();
            }
        }
        _ => {}
    }
}

fn at<'v>(v: &'v mut Value, path: &[Step]) -> &'v mut Value {
    path.iter().fold(v, |v, step| match step {
        Step::Key(k) => v.get_mut(k.as_str()).unwrap(),
        Step::Index(i) => v.get_mut(*i).unwrap(),
    })
}

/// RFC 7396, section 2.
fn model_merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let target = target.as_object_mut().unwrap();
    for (key, change) in patch {
        if change.is_null() {
            target.remove(key);
        } else {
            model_merge_patch(target.entry(key.clone()).or_insert(Value::Null), change);
        }
    }
}

/// `upsert_at_path` as documented. `None` means it must refuse.
fn model_upsert(root: &Value, path: &[Step], new: &Value) -> Option<Value> {
    let mut result = root.clone();
    let mut v = &mut result;
    for (i, step) in path.iter().enumerate() {
        let last = i + 1 == path.len();
        v = match step {
            Step::Key(k) => {
                let members = v.as_object_mut()?;
                if !members.contains_key(k) && !last && matches!(path[i + 1], Step::Index(_)) {
                    return None;
                }
                members
                    .entry(k.clone())
                    .or_insert_with(|| Value::Object(Map::new()))
            }
            Step::Index(n) => {
                let items = v.as_array_mut()?;
                if *n == items.len() && last {
                    items.push(Value::Null);
                }
                items.get_mut(*n)?
            }
        };
    }
    *v = new.clone();
    Some(result)
}

/// Makes one random edit on `json` and on `model`. Returns what was done.
fn edit(rng: &mut Rng, json: &mut Vec<u8>, model: &mut Value) -> String {
    let mut paths = Vec::new();
    all_paths(model, &mut Vec::new(), &mut paths);
    let path = paths[rng.below(paths.len())].clone();
    let segs = segments(&path);
    let new = value(rng, 2);
    let new_json = printed(rng, &new);
    let key = rng.pick(KEYS);
    let before = json.clone();
    let kind = rng.below(12);

    // `Some(expected)` when the edit must succeed, `None` when it must refuse.
    let mut expected = Some(model.clone());
    let e = expected.as_mut().unwrap();
    let (name, result) = match kind {
        0 => {
            *at(e, &path) = new.clone();
            ("mutate_value", mutate_value(json, &segs, &new_json))
        }
        1 => {
            // Leaves never contain one another, so any set of them may be edited.
            let leaves: Vec<_> = paths
                .iter()
                .filter(|p| !p.is_empty() && !at(e, p).is_array() && !at(e, p).is_object())
                .cloned()
                .collect();
            let chosen: Vec<_> = leaves.into_iter().filter(|_| rng.one_in(3)).collect();
            let mut values = Vec::new();
            for p in &chosen {
                let v = value(rng, 1);
                values.push(printed(rng, &v));
                *at(e, p) = v;
            }
            let paths: Vec<_> = chosen.iter().map(|p| segments(p)).collect();
            let edits: Vec<_> = paths
                .iter()
                .zip(&values)
                .map(|(p, v)| (p.as_slice(), v.as_slice()))
                .collect();
            ("mutate_values", mutate_values(json, &edits))
        }
        2 | 3 => {
            match at(e, &path).as_array_mut() {
                Some(items) if kind == 2 => items.push(new.clone()),
                Some(items) => items.insert(0, new.clone()),
                None => expected = None,
            }
            if kind == 2 {
                ("append_to_array", append_to_array(json, &segs, &new_json))
            } else {
                ("prepend_to_array", prepend_to_array(json, &segs, &new_json))
            }
        }
        4 => {
            let index = rng.below(5);
            match at(e, &path).as_array_mut() {
                Some(items) if index <= items.len() => items.insert(index, new.clone()),
                _ => expected = None,
            }
            (
                "insert_array_element",
                insert_array_element(json, &segs, index, &new_json),
            )
        }
        5 => {
            match at(e, &path).as_object_mut() {
                Some(members) => drop(members.insert(key.to_string(), new.clone())),
                None => expected = None,
            }
            (
                "upsert_object_key",
                upsert_object_key(json, &segs, key, &new_json),
            )
        }
        6 => {
            let mut longer = path.clone();
            for _ in 0..rng.below(4) {
                longer.push(if rng.one_in(3) {
                    Step::Index(rng.below(3))
                } else {
                    Step::Key(rng.pick(KEYS).to_string())
                });
            }
            expected = model_upsert(model, &longer, &new);
            (
                "upsert_at_path",
                upsert_at_path(json, &segments(&longer), &new_json),
            )
        }
        7 => {
            let removed = at(e, &path).as_object_mut().and_then(|m| m.remove(key));
            if removed.is_none() {
                expected = None;
            }
            ("delete_key", delete_key(json, &segs, key))
        }
        8 => {
            let index = rng.below(5);
            match at(e, &path).as_array_mut() {
                Some(items) if index < items.len() => drop(items.remove(index)),
                _ => expected = None,
            }
            ("delete_index", delete_index(json, &segs, index))
        }
        9 => {
            let to = rng.pick(KEYS);
            match at(e, &path).as_object_mut() {
                _ if key == to => {}
                Some(members) if members.contains_key(key) && !members.contains_key(to) => {
                    let moved = members.remove(key).unwrap();
                    members.insert(to.to_string(), moved);
                }
                _ => expected = None,
            }
            ("rename_key", rename_key(json, &segs, key, to))
        }
        10 => {
            let patch = Value::Object(object(rng, 2));
            match at(e, &path).as_object_mut() {
                Some(members) => members.extend(patch.as_object().unwrap().clone()),
                None => expected = None,
            }
            let patch = printed(rng, &patch);
            (
                "merge_object_shallow",
                merge_object_shallow(json, &segs, &patch),
            )
        }
        _ => {
            let patch = value(rng, 3);
            model_merge_patch(at(e, &path), &patch);
            let patch = printed(rng, &patch);
            ("merge_patch_at", merge_patch_at(json, &segs, &patch))
        }
    };

    let done = format!(
        "{name} path={path:?} key={key:?} new={}\n  before: {}\n  after:  {}",
        String::from_utf8_lossy(&new_json),
        String::from_utf8_lossy(&before),
        String::from_utf8_lossy(json),
    );
    match (expected, result) {
        (Some(expected), Ok(())) => *model = expected,
        (None, Err(_)) => assert!(*json == before, "failed edit changed the buffer: {done}"),
        (Some(_), Err(e)) => panic!("refused with {e:?}: {done}"),
        (None, Ok(())) => panic!("should have been refused: {done}"),
    }
    done
}

fn document(rng: &mut Rng) -> (Vec<u8>, Value) {
    let model = value(rng, 4);
    let mut json = Vec::new();
    space(rng, &mut json);
    print(rng, &model, &mut json);
    space(rng, &mut json);
    (json, model)
}

#[test]
fn edits_match_the_same_edit_on_a_tree() {
    for seed in 0..SEEDS {
        let rng = &mut Rng::new(seed);
        let (mut json, mut model) = document(rng);
        for _ in 0..EDITS_PER_DOCUMENT {
            let done = edit(rng, &mut json, &mut model);
            let got: Value = serde_json::from_slice(&json)
                .unwrap_or_else(|e| panic!("seed {seed}: invalid JSON ({e}) after {done}"));
            assert!(got == model, "seed {seed}: wrong contents after {done}");
            validate_document(&json, &Limits::default())
                .unwrap_or_else(|e| panic!("seed {seed}: {e:?} after {done}"));
        }
    }
}

#[test]
fn every_value_is_found_at_its_path() {
    for seed in 0..SEEDS {
        let rng = &mut Rng::new(seed);
        let (json, mut model) = document(rng);
        let mut paths = Vec::new();
        all_paths(&model, &mut Vec::new(), &mut paths);
        for path in paths {
            let segs = segments(&path);
            let expected = at(&mut model, &path);
            let context = || format!("seed {seed} {path:?} in {}", String::from_utf8_lossy(&json));
            let found = find_value(&json, &segs).unwrap_or_else(|e| panic!("{e:?} {}", context()));
            let got: Value = serde_json::from_slice(found).unwrap();
            assert!(got == *expected, "{}", context());
            match expected {
                Value::Array(items) => {
                    assert_eq!(array_len(&json, &segs), Ok(items.len()), "{}", context());
                }
                Value::String(s) => {
                    assert_eq!(from_json_string(found).as_ref(), Some(&*s), "{}", context());
                }
                _ => {}
            }
        }
    }
}

#[test]
fn a_damaged_patch_or_document_is_merged_whole_or_not_at_all() {
    let mut refused = 0;
    for seed in 0..SEEDS {
        let rng = &mut Rng::new(seed);
        let (mut json, _) = document(rng);
        let members = Value::Object(object(rng, 3));
        let mut patch = printed(rng, &members);
        // Lose one byte somewhere.
        let damaged = if rng.one_in(2) { &mut json } else { &mut patch };
        damaged.remove(rng.below(damaged.len()));
        let before = json.clone();
        let shallow = rng.one_in(2);
        let result = if shallow {
            merge_object_shallow(&mut json, &[], &patch)
        } else {
            merge_patch_at(&mut json, &[], &patch)
        };
        if result.is_err() {
            refused += 1;
            assert!(json == before, "seed {seed}: changed, though it returned {result:?}");
        }
    }
    assert!(refused > SEEDS / 10, "{refused}");
}
