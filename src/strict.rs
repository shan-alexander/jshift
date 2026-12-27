//! Opt-in strict reads and edits.
//!
//! The default path functions ([`find_value`](crate::find_value),
//! [`mutate_value`](crate::mutate_value) and friends) look only at the bytes
//! they need. That makes them fast, and it means they accept documents that are
//! not JSON and act on the **first** of two members with the same key, while
//! parsers such as `serde_json` use the last. The functions here close both
//! gaps at the price of reading the whole document on every call:
//!
//! * the document is validated against RFC 8259 first;
//! * an object on the path that names the wanted key twice is refused;
//! * replacement values must be one valid JSON value;
//! * a failed call leaves the buffer exactly as it was.
//!
//! Validation is one pass and does not allocate per value. It is stricter than
//! the grammar alone in two places, matching `serde_json`: a byte order mark and
//! an unpaired surrogate escape (`"\ud800"`) are rejected. Unlike
//! `serde_json::Value` it accepts numbers too large for `f64`, such as `1e400`.

use crate::convert::escape_json_key;
use crate::error::Error;
use crate::key_eq::{escaped_key_is, hex4, key_is, same_key};
use crate::limits::Limits;
use crate::path::PathSegment;
use crate::scan::{find_string_end, find_value_offsets, skip_value, skip_whitespace};

const ONES: u64 = u64::from_le_bytes([1; 8]);
const HIGHS: u64 = u64::from_le_bytes([0x80; 8]);

fn syntax(pos: usize, msg: &'static str) -> Error {
    Error::InvalidJsonSyntax { pos, msg }
}

/// One bit per open container (set for objects). The first 128 levels live on
/// the stack; only deeper documents touch the heap.
#[derive(Default)]
pub(crate) struct Nesting {
    inline: [u64; 2],
    spill: Vec<u64>,
    pub(crate) len: usize,
}

impl Nesting {
    fn word(&mut self, i: usize) -> &mut u64 {
        if i < 2 {
            return &mut self.inline[i];
        }
        if self.spill.len() <= i - 2 {
            self.spill.resize(i - 1, 0);
        }
        &mut self.spill[i - 2]
    }

    pub(crate) fn push(&mut self, is_object: bool) {
        let (i, bit) = (self.len / 64, 1u64 << (self.len % 64));
        let w = self.word(i);
        *w = if is_object { *w | bit } else { *w & !bit };
        self.len += 1;
    }

    pub(crate) fn top_is_object(&mut self) -> bool {
        let at = self.len - 1;
        *self.word(at / 64) & (1u64 << (at % 64)) != 0
    }
}

/// Validate the string whose opening quote is at `open`; returns the position
/// after the closing quote.
fn string(json: &[u8], open: usize) -> Result<usize, Error> {
    let mut i = open + 1;
    let mut high = 0u64;
    loop {
        // Eight bytes at a time: stop at a quote, backslash or control byte.
        // The lowest flagged byte of each test is exact.
        while let Some(chunk) = json.get(i..i + 8) {
            let w = u64::from_le_bytes(chunk.try_into().unwrap_or_default());
            let quote = w ^ (ONES * u64::from(b'"'));
            let slash = w ^ (ONES * u64::from(b'\\'));
            let stop = (quote.wrapping_sub(ONES) & !quote
                | slash.wrapping_sub(ONES) & !slash
                | w.wrapping_sub(ONES * 0x20) & !w)
                & HIGHS;
            high |= w & HIGHS;
            if stop != 0 {
                i += stop.trailing_zeros() as usize / 8;
                break;
            }
            i += 8;
        }
        let Some(&b) = json.get(i) else {
            return Err(syntax(open, "Unclosed string literal"));
        };
        match b {
            b'"' => {
                if high != 0 && std::str::from_utf8(&json[open + 1..i]).is_err() {
                    return Err(syntax(open, "String is not valid UTF-8"));
                }
                return Ok(i + 1);
            }
            b'\\' => i = escape(json, i)?,
            0..=0x1F => return Err(syntax(i, "Unescaped control character in string")),
            _ => {
                high |= u64::from(b & 0x80);
                i += 1;
            }
        }
    }
}

/// Validate the escape at `at`; returns the position after it.
fn escape(json: &[u8], at: usize) -> Result<usize, Error> {
    let bad = || syntax(at, "Invalid escape sequence");
    match json.get(at + 1) {
        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => Ok(at + 2),
        Some(b'u') => {
            let unit = hex4(&json[at + 2..]).ok_or_else(bad)?;
            match unit {
                0xD800..=0xDBFF => {
                    let low = json
                        .get(at + 6..at + 8)
                        .filter(|p| *p == b"\\u")
                        .and_then(|_| hex4(&json[at + 8..]));
                    match low {
                        Some(0xDC00..=0xDFFF) => Ok(at + 12),
                        _ => Err(syntax(at, "Unpaired surrogate escape")),
                    }
                }
                0xDC00..=0xDFFF => Err(syntax(at, "Unpaired surrogate escape")),
                _ => Ok(at + 6),
            }
        }
        _ => Err(bad()),
    }
}

/// Consume one or more digits.
fn digits(json: &[u8], mut i: usize) -> Result<usize, Error> {
    let start = i;
    while json.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if i == start {
        return Err(syntax(i, "Expected digit"));
    }
    Ok(i)
}

fn number(json: &[u8], mut i: usize) -> Result<usize, Error> {
    if json.get(i) == Some(&b'-') {
        i += 1;
    }
    i = if json.get(i) == Some(&b'0') {
        i + 1
    } else {
        digits(json, i)?
    };
    if json.get(i) == Some(&b'.') {
        i = digits(json, i + 1)?;
    }
    if matches!(json.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(json.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        i = digits(json, i)?;
    }
    Ok(i)
}

/// Whether all of `text` is one JSON number.
pub(crate) fn is_number(text: &[u8]) -> bool {
    number(text, 0) == Ok(text.len())
}

/// Consume `"key" :` and the whitespace after it.
fn key_and_colon(json: &[u8], pos: usize) -> Result<usize, Error> {
    if json.get(pos) != Some(&b'"') {
        return Err(syntax(pos, "Expected object key"));
    }
    let pos = skip_whitespace(json, string(json, pos)?);
    if json.get(pos) != Some(&b':') {
        return Err(syntax(pos, "Expected colon ':' key separator"));
    }
    Ok(skip_whitespace(json, pos + 1))
}

fn validate(json: &[u8], max_depth: usize) -> Result<(), Error> {
    let mut open = Nesting::default();
    let mut pos = skip_whitespace(json, 0);
    loop {
        // A value starts here.
        if open.len > max_depth {
            return Err(Error::LimitExceeded {
                kind: "depth",
                limit: max_depth,
                found: open.len,
            });
        }
        match json.get(pos) {
            Some(&b @ (b'{' | b'[')) => {
                let is_object = b == b'{';
                pos = skip_whitespace(json, pos + 1);
                if json.get(pos) == Some(if is_object { &b'}' } else { &b']' }) {
                    pos += 1;
                } else {
                    open.push(is_object);
                    if is_object {
                        pos = key_and_colon(json, pos)?;
                    }
                    continue;
                }
            }
            Some(b'"') => pos = string(json, pos)?,
            Some(b'-' | b'0'..=b'9') => pos = number(json, pos)?,
            Some(_) if json[pos..].starts_with(b"true") => pos += 4,
            Some(_) if json[pos..].starts_with(b"null") => pos += 4,
            Some(_) if json[pos..].starts_with(b"false") => pos += 5,
            Some(_) => return Err(syntax(pos, "Expected JSON value")),
            None => return Err(syntax(pos, "Unexpected EOF")),
        }
        // Close every container this value completes.
        loop {
            pos = skip_whitespace(json, pos);
            if open.len == 0 {
                if pos < json.len() {
                    return Err(syntax(pos, "Trailing junk after JSON value"));
                }
                return Ok(());
            }
            let is_object = open.top_is_object();
            match json.get(pos) {
                Some(b',') => {
                    pos = skip_whitespace(json, pos + 1);
                    if is_object {
                        pos = key_and_colon(json, pos)?;
                    }
                    break;
                }
                Some(b'}') if is_object => {}
                Some(b']') if !is_object => {}
                _ => return Err(syntax(pos, "Expected ',' or a closing bracket")),
            }
            pos += 1;
            open.len -= 1;
        }
    }
}

/// Check that `json` is exactly one RFC 8259 value within `limits`.
///
/// `limits.max_depth` counts as in [`check_depth`](crate::check_depth): the root
/// is at depth 0. Validation is one pass and does not allocate per value.
///
/// Like `serde_json`, and unlike the bare grammar, it rejects a byte order mark
/// and an unpaired surrogate escape (`"\ud800"`). Unlike `serde_json::Value` it
/// accepts numbers too large for `f64`, such as `1e400`. Duplicate keys are
/// valid JSON and pass; the strict reads and edits refuse them on their path.
///
/// ```
/// use jshift::{validate_document, Limits};
///
/// let limits = Limits::default();
/// assert!(validate_document(br#"{"a":[1,true,null]}"#, &limits).is_ok());
/// assert!(validate_document(br#"{"a":nope}"#, &limits).is_err());
/// assert!(validate_document(br#"{"a":1"#, &limits).is_err());
/// assert!(validate_document(br#"{"a":1} x"#, &limits).is_err());
/// assert!(validate_document(br#"[01]"#, &limits).is_err());
/// ```
pub fn validate_document(json: &[u8], limits: &Limits) -> Result<(), Error> {
    if json.len() > limits.max_bytes {
        return Err(Error::LimitExceeded {
            kind: "bytes",
            limit: limits.max_bytes,
            found: json.len(),
        });
    }
    validate(json, limits.max_depth)
}

/// Depth limit used by the strict reads and edits (no size limit).
fn max_depth() -> usize {
    Limits::default().max_depth
}

/// Which key of an object is wanted.
#[derive(Clone, Copy)]
enum Wanted<'a> {
    /// A path segment, in on-wire (escaped) spelling.
    Segment(&'a str),
    /// A logical key, as taken by [`crate::delete_key`].
    Literal(&'a str),
}

impl Wanted<'_> {
    fn names(self, wire: &[u8]) -> bool {
        match self {
            Wanted::Segment(s) => same_key(wire, s.as_bytes()),
            Wanted::Literal(s) => key_is(wire, s.as_bytes()),
        }
    }
}

/// Find the member of the object at `open` named `wanted`, refusing a second
/// one. `json` has already been validated.
fn unique_member(json: &[u8], open: usize, wanted: Wanted<'_>) -> Result<Option<usize>, Error> {
    let mut pos = skip_whitespace(json, open + 1);
    let mut found: Option<(usize, usize)> = None;
    while json.get(pos) == Some(&b'"') {
        let key_end = find_string_end(json, pos + 1)?;
        let key = &json[pos + 1..key_end];
        let value = skip_whitespace(json, skip_whitespace(json, key_end + 1) + 1);
        if wanted.names(key) {
            if let Some((first_pos, _)) = found {
                return Err(Error::DuplicateKey {
                    key: String::from_utf8_lossy(key).into_owned(),
                    first_pos,
                    pos,
                });
            }
            // Only spellings the default functions would also pick.
            let reachable = match wanted {
                Wanted::Segment(s) => key == s.as_bytes() || escaped_key_is(key, s.as_bytes()),
                Wanted::Literal(s) => {
                    key == escape_json_key(s).as_bytes() || escaped_key_is(key, s.as_bytes())
                }
            };
            if !reachable {
                return Err(Error::InvalidPath {
                    msg: "key is spelled with different escapes on the wire",
                });
            }
            found = Some((pos, value));
        }
        pos = skip_whitespace(json, skip_value(json, value)?);
        if json.get(pos) == Some(&b',') {
            pos = skip_whitespace(json, pos + 1);
        }
    }
    Ok(found.map(|(_, value)| value))
}

/// Follow `path` through a validated document, refusing duplicate keys.
///
/// Returns where the value starts, or the index of the first segment that does
/// not resolve.
fn resolve(json: &[u8], path: &[PathSegment]) -> Result<Result<usize, usize>, Error> {
    let mut at = skip_whitespace(json, 0);
    for (depth, segment) in path.iter().enumerate() {
        let next = match *segment {
            PathSegment::Key(k) if json.get(at) == Some(&b'{') => {
                unique_member(json, at, Wanted::Segment(k))?
            }
            PathSegment::Index(n) if json.get(at) == Some(&b'[') => {
                let mut pos = skip_whitespace(json, at + 1);
                let mut left = n;
                while left > 0 && json.get(pos) != Some(&b']') {
                    pos = skip_whitespace(json, skip_value(json, pos)?);
                    if json.get(pos) == Some(&b',') {
                        pos = skip_whitespace(json, pos + 1);
                    }
                    left -= 1;
                }
                (json.get(pos) != Some(&b']')).then_some(pos)
            }
            _ => None,
        };
        match next {
            Some(pos) => at = pos,
            None => return Ok(Err(depth)),
        }
    }
    Ok(Ok(at))
}

/// Like [`find_value`](crate::find_value), on a document that is checked first.
///
/// Fails if the document is not valid JSON (to a depth of 128) or an object on
/// the path names the wanted key twice.
///
/// ```
/// use jshift::{find_value_strict, parse_path, Error};
///
/// let path = parse_path("a");
/// assert_eq!(find_value_strict(br#"{"a":1}"#, &path).unwrap(), b"1");
/// let twice = find_value_strict(br#"{"a":1,"a":2}"#, &path);
/// assert!(matches!(twice, Err(Error::DuplicateKey { .. })));
/// assert!(find_value_strict(br#"{"a":1,"#, &path).is_err());
/// ```
pub fn find_value_strict<'a>(json: &'a [u8], path: &[PathSegment]) -> Result<&'a [u8], Error> {
    validate(json, max_depth())?;
    let (start, end) = match resolve(json, path)? {
        // `resolve` has found the value; no need to walk to it again.
        Ok(at) if !path.is_empty() => (at, skip_value(json, at)?),
        // A path that does not resolve gets the same error as `find_value`.
        _ => find_value_offsets(json, path)?,
    };
    Ok(&json[start..end])
}

/// Like [`mutate_value`](crate::mutate_value), but strict: the
/// document and `new_value` must be valid (see [`validate_document`],
/// depth 128), and no object on the path may name the wanted key twice. It reads
/// the whole document on every call. On error `json` is unchanged.
///
/// ```
/// use jshift::{mutate_value_strict, parse_path};
///
/// let mut doc = br#"{"a":1}"#.to_vec();
/// assert!(mutate_value_strict(&mut doc, &parse_path("a"), b"nope").is_err());
/// assert_eq!(doc, br#"{"a":1}"#);
/// mutate_value_strict(&mut doc, &parse_path("a"), b"[2]").unwrap();
/// assert_eq!(doc, br#"{"a":[2]}"#);
/// ```
pub fn mutate_value_strict(
    json: &mut Vec<u8>,
    path: &[PathSegment],
    new_value: &[u8],
) -> Result<(), Error> {
    validate(new_value, max_depth().saturating_sub(path.len()))?;
    validate(json, max_depth())?;
    let _ = resolve(json, path)?;
    crate::mutate::mutate_value(json, path, new_value)
}

/// Like [`upsert_at_path`](crate::upsert_at_path), but strict. On error `json`
/// is unchanged, including when a later segment could not be created.
///
/// Missing keys that contain a backslash are refused, because the default
/// upsert would escape them a second time.
///
/// ```
/// use jshift::{parse_path, upsert_at_path_strict};
///
/// let mut doc = br#"{}"#.to_vec();
/// // An array cannot be created, so nothing is, not even `a`.
/// assert!(upsert_at_path_strict(&mut doc, &parse_path("a.b[0]"), b"1").is_err());
/// assert_eq!(doc, b"{}");
/// upsert_at_path_strict(&mut doc, &parse_path("a.b"), b"1").unwrap();
/// assert_eq!(doc, br#"{"a":{"b":1}}"#);
/// ```
pub fn upsert_at_path_strict(
    json: &mut Vec<u8>,
    path: &[PathSegment],
    new_value: &[u8],
) -> Result<(), Error> {
    validate(new_value, max_depth().saturating_sub(path.len()))?;
    validate(json, max_depth())?;
    if let Err(missing) = resolve(json, path)? {
        let rest = &path[missing..];
        if rest.len() > 1 && rest.iter().any(|s| matches!(s, PathSegment::Index(_))) {
            return Err(Error::InvalidPath {
                msg: "upsert cannot create arrays or array elements on the way",
            });
        }
        if rest
            .iter()
            .any(|s| matches!(s, PathSegment::Key(k) if k.contains('\\')))
        {
            return Err(Error::InvalidPath {
                msg: "cannot create a key containing a backslash",
            });
        }
    }
    crate::mutate::upsert_at_path(json, path, new_value)
}

/// Like [`delete_key`](crate::delete_key), but strict: `path` names an object and
/// `key` is an unescaped key, which must appear in it exactly once. On error
/// `json` is unchanged.
///
/// ```
/// use jshift::{delete_key_strict, Error};
///
/// let mut doc = br#"{"a":1,"a":2}"#.to_vec();
/// let twice = delete_key_strict(&mut doc, &[], "a");
/// assert!(matches!(twice, Err(Error::DuplicateKey { .. })));
/// assert_eq!(doc, br#"{"a":1,"a":2}"#);
/// ```
pub fn delete_key_strict(
    json: &mut Vec<u8>,
    path: &[PathSegment],
    key: &str,
) -> Result<(), Error> {
    validate(json, max_depth())?;
    if let Ok(object) = resolve(json, path)? {
        if json.get(object) == Some(&b'{') {
            unique_member(json, object, Wanted::Literal(key))?;
        }
    }
    crate::mutate::delete_key(json, path, key)
}
