//! Duplicate object-key policy (security / RFC grey area).
//!
//! JSON does not forbid repeated keys; parsers disagree on first-vs-last.
//! jshift path finds use **first match** by default (stable, cheap). This module
//! lets callers **resolve** or **reject** duplicates explicitly — no silent no-ops.
//!
//! Two spellings of one key (`"a"` and `"\u0061"`) are the same key here. Note
//! that [`find_value`](crate::find_value) prefers the byte-for-byte spelling,
//! which may not be the first occurrence.
//!
//! # Efficiency
//!
//! Scans borrow **on-wire key content** from the input buffer (`&[u8]` into `json`).
//! No per-key `Vec` allocation in the hot path. Accumulators store only first/last
//! key quote offsets + value spans + a count. [`Error::DuplicateKey`] allocates a
//! display `String` only when rejecting.
//!
//! | API | Behavior |
//! | --- | --- |
//! | [`check_duplicate_keys`] + [`DuplicateKeyPolicy::First`]/ [`Last`](DuplicateKeyPolicy::Last) | [`ObjectKeyReport`]: every key once, winning value span, `has_duplicates` |
//! | [`check_duplicate_keys`] + [`DuplicateKeyPolicy::Error`] | `Err(DuplicateKey)` on first repeat; `Ok(report)` if all unique |
//! | [`validate_unique_keys`] / [`validate_unique_keys_deep`] | Security shorthand (Error only; deep uses a lighter unique-only scan) |
//!
//! ```
//! use jshift::{check_duplicate_keys, validate_unique_keys, DuplicateKeyPolicy};
//!
//! let bad = br#"{"a":1,"b":2,"a":3}"#;
//!
//! // Resolve: last write wins for "a"
//! let report = check_duplicate_keys(bad, DuplicateKeyPolicy::Last).unwrap();
//! assert!(report.has_duplicates);
//! let a = report.get("a").unwrap();
//! assert_eq!(&bad[a.value_start..a.value_end], b"3");
//! assert_eq!(a.occurrences, 2);
//! assert_eq!(a.first_key_pos, 1); // opening quote of first `"a"`
//!
//! // Reject
//! assert!(validate_unique_keys(bad).is_err());
//! assert!(check_duplicate_keys(bad, DuplicateKeyPolicy::Error).is_err());
//! ```

use std::borrow::Cow;
use std::collections::HashMap;

use crate::error::Error;
use crate::key_eq::{Decoded, same_key};
use crate::path::{try_parse_path, PathSegment};
use crate::scan::{find_string_end, find_value_offsets, skip_string, skip_value, skip_whitespace};

/// The key as a parser reads it. Allocates only if it is written with escapes.
fn decoded(wire: &[u8]) -> Cow<'_, [u8]> {
    if wire.contains(&b'\\') {
        Cow::Owned(Decoded::new(wire).collect())
    } else {
        Cow::Borrowed(wire)
    }
}

/// How to treat repeated keys in a JSON object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum DuplicateKeyPolicy {
    /// Keep the **first** occurrence’s value (matches jshift path-find default).
    ///
    /// Always returns [`ObjectKeyReport`] for a well-formed object (even with
    /// duplicates). Inspect [`ObjectKeyReport::has_duplicates`].
    #[default]
    First,
    /// Keep the **last** occurrence’s value (common in some JS engines).
    ///
    /// Always returns [`ObjectKeyReport`] for a well-formed object.
    Last,
    /// Fail with [`Error::DuplicateKey`] on the second occurrence of any key.
    ///
    /// On success, the report lists each unique key once (`has_duplicates == false`).
    /// `first_pos` / `pos` on the error are **opening-quote** offsets of the key
    /// strings (not value starts).
    Error,
}

/// Result of scanning one object’s members under a win policy.
///
/// Borrows on-wire key slices from the scanned document — keep `json` alive while
/// using the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectKeyReport<'a> {
    /// One entry per distinct on-wire key, in first-seen order.
    pub keys: Vec<ResolvedObjectKey<'a>>,
    /// True if any key appeared more than once.
    pub has_duplicates: bool,
}

impl<'a> ObjectKeyReport<'a> {
    /// Look up by logical key name.
    ///
    /// Matches unescaped UTF-8 on-wire content (`"alice"` → `alice`). Escaped
    /// keys are only found if `key` equals the raw content between quotes.
    pub fn get(&self, key: &str) -> Option<&ResolvedObjectKey<'a>> {
        let kb = key.as_bytes();
        self.keys
            .iter()
            .find(|k| k.key_raw == kb)
            .or_else(|| self.keys.iter().find(|k| same_key(k.key_raw, kb)))
    }

    /// Winning value span for `key`, if present.
    pub fn value_span(&self, json: &'a [u8], key: &str) -> Option<&'a [u8]> {
        let r = self.get(key)?;
        Some(r.value(json))
    }
}

/// One logical key after applying First/Last (or unique Error success).
///
/// All offsets are absolute into the scanned document buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedObjectKey<'a> {
    /// On-wire key content **between** quotes (borrowed; may contain escapes).
    pub key_raw: &'a [u8],
    /// Inclusive start of the winning value.
    pub value_start: usize,
    /// Exclusive end of the winning value.
    pub value_end: usize,
    /// How many times this key appeared.
    pub occurrences: u32,
    /// Byte offset of the **first** key’s opening `"` quote.
    pub first_key_pos: usize,
    /// Byte offset of the **last** key’s opening `"` quote.
    pub last_key_pos: usize,
}

impl<'a> ResolvedObjectKey<'a> {
    /// Winning value bytes in `json`.
    #[inline]
    pub fn value(&self, json: &'a [u8]) -> &'a [u8] {
        &json[self.value_start..self.value_end]
    }

    /// Key as `&str` when on-wire content is unescaped UTF-8.
    #[inline]
    pub fn key_str(&self) -> Option<&'a str> {
        if self.key_raw.contains(&b'\\') {
            return None;
        }
        std::str::from_utf8(self.key_raw).ok()
    }

    /// Lossy display form of the on-wire key content.
    #[inline]
    pub fn key_display(&self) -> std::borrow::Cow<'a, str> {
        String::from_utf8_lossy(self.key_raw)
    }

    #[inline]
    pub fn is_duplicate(&self) -> bool {
        self.occurrences > 1
    }
}

/// Per-key accumulator: first/last quote offsets + value spans + count only.
#[derive(Clone, Copy)]
struct KeyAcc {
    first_key_pos: usize,
    first_vs: usize,
    first_ve: usize,
    last_key_pos: usize,
    last_vs: usize,
    last_ve: usize,
    occurrences: u32,
}

/// Scan the root object: resolve wins (First/Last) or reject (Error).
#[inline]
pub fn check_duplicate_keys<'a>(
    json: &'a [u8],
    policy: DuplicateKeyPolicy,
) -> Result<ObjectKeyReport<'a>, Error> {
    check_duplicate_keys_at(json, &[], policy)
}

/// Scan the object at `path` (empty = root).
pub fn check_duplicate_keys_at<'a>(
    json: &'a [u8],
    path: &[PathSegment],
    policy: DuplicateKeyPolicy,
) -> Result<ObjectKeyReport<'a>, Error> {
    let (start, end) = object_range(json, path)?;
    scan_object_report(json, start, end, policy)
}

/// Path string helper (`""` = root).
pub fn check_duplicate_keys_path<'a>(
    json: &'a [u8],
    path: &str,
    policy: DuplicateKeyPolicy,
) -> Result<ObjectKeyReport<'a>, Error> {
    if path.is_empty() {
        check_duplicate_keys(json, policy)
    } else {
        let segs = try_parse_path(path)?;
        check_duplicate_keys_at(json, &segs, policy)
    }
}

/// Security shorthand: reject any duplicate key at the root object.
///
/// Uses a unique-only scan (no report built on success).
#[inline]
pub fn validate_unique_keys(json: &[u8]) -> Result<(), Error> {
    let (start, end) = object_range(json, &[])?;
    scan_object_unique_only(json, start, end)
}

/// Reject duplicates on the object at `path`.
#[inline]
pub fn validate_unique_keys_at(json: &[u8], path: &[PathSegment]) -> Result<(), Error> {
    let (start, end) = object_range(json, path)?;
    scan_object_unique_only(json, start, end)
}

/// Reject duplicates on the object at path string (`""` = root).
#[inline]
pub fn validate_unique_keys_path(json: &[u8], path: &str) -> Result<(), Error> {
    if path.is_empty() {
        validate_unique_keys(json)
    } else {
        let segs = try_parse_path(path)?;
        validate_unique_keys_at(json, &segs)
    }
}

/// Reject duplicate keys in every object of the document, however deeply nested.
///
/// One pass over the document, without recursion. The error names the first
/// repeated key in document order.
///
/// ```
/// use jshift::{validate_unique_keys_deep, Error};
///
/// assert!(validate_unique_keys_deep(br#"[{"a":1},{"a":2}]"#).is_ok());
/// let err = validate_unique_keys_deep(br#"{"x":{"a":1,"a":2}}"#).unwrap_err();
/// assert_eq!(err, Error::DuplicateKey { key: "a".into(), first_pos: 6, pos: 12 });
/// ```
pub fn validate_unique_keys_deep(json: &[u8]) -> Result<(), Error> {
    let start = skip_whitespace(json, 0);
    if start >= json.len() {
        return Err(Error::TypeMismatch {
            expected: "value",
            found: "eof",
        });
    }
    scan_value_unique(json, start)
}

/// Alias: deep scan with [`DuplicateKeyPolicy::Error`] only.
///
/// First/Last deep reports are not defined; use shallow [`check_duplicate_keys`]
/// per object for win reports.
#[inline]
pub fn check_duplicate_keys_deep(json: &[u8], policy: DuplicateKeyPolicy) -> Result<(), Error> {
    match policy {
        DuplicateKeyPolicy::Error => validate_unique_keys_deep(json),
        DuplicateKeyPolicy::First | DuplicateKeyPolicy::Last => Err(Error::InvalidPath {
            msg: "check_duplicate_keys_deep only supports DuplicateKeyPolicy::Error; use check_duplicate_keys per object for First/Last reports",
        }),
    }
}

/// Resolve which value span wins for one `key_raw` (on-wire content between quotes).
///
/// Single-pass over the object; does not build a full [`ObjectKeyReport`].
/// Under [`DuplicateKeyPolicy::Error`], returns [`Error::DuplicateKey`] if the
/// key appears more than once (`first_pos` / `pos` are opening-quote offsets).
pub fn object_key_wins<'a>(
    json: &'a [u8],
    object_start: usize,
    object_end: usize,
    key_raw: &[u8],
    policy: DuplicateKeyPolicy,
) -> Result<&'a [u8], Error> {
    let mut first: Option<(usize, usize, usize)> = None; // key_pos, vs, ve
    let mut last: Option<(usize, usize, usize)> = None;
    let mut pos = skip_whitespace(json, object_start + 1);
    while pos < object_end {
        pos = skip_whitespace(json, pos);
        if pos >= object_end || json[pos] == b'}' {
            break;
        }
        if json[pos] != b'"' {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected object key string",
            });
        }
        let key_pos = pos;
        let ks = pos + 1;
        let ke = find_string_end(json, ks)?;
        let this_key = &json[ks..ke];
        pos = skip_whitespace(json, ke + 1);
        if pos >= object_end || json[pos] != b':' {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected colon after object key",
            });
        }
        pos = skip_whitespace(json, pos + 1);
        let vs = pos;
        let ve = skip_value(json, vs)?;
        if same_key(this_key, key_raw) {
            if let Some((first_kp, _, _)) = first {
                if policy == DuplicateKeyPolicy::Error {
                    return Err(Error::DuplicateKey {
                        key: String::from_utf8_lossy(key_raw).into_owned(),
                        first_pos: first_kp,
                        pos: key_pos,
                    });
                }
            } else {
                first = Some((key_pos, vs, ve));
            }
            last = Some((key_pos, vs, ve));
        }
        pos = skip_whitespace(json, ve);
        if pos < object_end && json[pos] == b',' {
            pos += 1;
        }
    }
    let win = match policy {
        DuplicateKeyPolicy::First | DuplicateKeyPolicy::Error => first,
        DuplicateKeyPolicy::Last => last.or(first),
    };
    let (_kp, vs, ve) = win.ok_or(Error::PathNotFound)?;
    Ok(&json[vs..ve])
}

fn object_range(json: &[u8], path: &[PathSegment]) -> Result<(usize, usize), Error> {
    if path.is_empty() {
        let s = skip_whitespace(json, 0);
        if s >= json.len() || json[s] != b'{' {
            return Err(Error::TypeMismatch {
                expected: "object",
                found: "non-object",
            });
        }
        let e = skip_value(json, s)?;
        Ok((s, e))
    } else {
        let (s, e) = find_value_offsets(json, path)?;
        if s >= json.len() || json[s] != b'{' {
            return Err(Error::TypeMismatch {
                expected: "object",
                found: "non-object",
            });
        }
        Ok((s, e))
    }
}

/// Full report: borrow keys, O(1) extra state per distinct key (first/last only).
fn scan_object_report<'a>(
    json: &'a [u8],
    start: usize,
    end: usize,
    policy: DuplicateKeyPolicy,
) -> Result<ObjectKeyReport<'a>, Error> {
    // First spelling of each key, in document order.
    let mut order: Vec<&'a [u8]> = Vec::new();
    let mut map: HashMap<Cow<'a, [u8]>, KeyAcc> = HashMap::new();

    let mut pos = skip_whitespace(json, start + 1);
    while pos < end {
        pos = skip_whitespace(json, pos);
        if pos >= end || json[pos] == b'}' {
            break;
        }
        if json[pos] != b'"' {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected object key string",
            });
        }
        let key_pos = pos;
        let ks = pos + 1;
        let ke = find_string_end(json, ks)?;
        let key_raw = &json[ks..ke];
        pos = skip_whitespace(json, ke + 1);
        if pos >= end || json[pos] != b':' {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected colon after object key",
            });
        }
        pos = skip_whitespace(json, pos + 1);
        let vs = pos;
        let ve = skip_value(json, vs)?;

        match map.get_mut(&decoded(key_raw)) {
            Some(acc) => {
                if policy == DuplicateKeyPolicy::Error {
                    return Err(Error::DuplicateKey {
                        key: String::from_utf8_lossy(key_raw).into_owned(),
                        first_pos: acc.first_key_pos,
                        pos: key_pos,
                    });
                }
                acc.occurrences += 1;
                acc.last_key_pos = key_pos;
                acc.last_vs = vs;
                acc.last_ve = ve;
            }
            None => {
                order.push(key_raw);
                map.insert(
                    decoded(key_raw),
                    KeyAcc {
                        first_key_pos: key_pos,
                        first_vs: vs,
                        first_ve: ve,
                        last_key_pos: key_pos,
                        last_vs: vs,
                        last_ve: ve,
                        occurrences: 1,
                    },
                );
            }
        }

        pos = skip_whitespace(json, ve);
        if pos < end && json[pos] == b',' {
            pos += 1;
        }
    }

    let mut has_duplicates = false;
    let mut keys = Vec::with_capacity(order.len());
    for key_raw in order {
        let acc = map.remove(&decoded(key_raw)).expect("key in order");
        if acc.occurrences > 1 {
            has_duplicates = true;
        }
        let (vs, ve) = match policy {
            DuplicateKeyPolicy::First | DuplicateKeyPolicy::Error => (acc.first_vs, acc.first_ve),
            DuplicateKeyPolicy::Last => (acc.last_vs, acc.last_ve),
        };
        keys.push(ResolvedObjectKey {
            key_raw,
            value_start: vs,
            value_end: ve,
            occurrences: acc.occurrences,
            first_key_pos: acc.first_key_pos,
            last_key_pos: acc.last_key_pos,
        });
    }

    Ok(ObjectKeyReport {
        keys,
        has_duplicates,
    })
}

/// Unique-only: map key_raw → first opening-quote pos. No report, no value storage.
fn scan_object_unique_only(json: &[u8], start: usize, end: usize) -> Result<(), Error> {
    let mut seen: HashMap<Cow<'_, [u8]>, usize> = HashMap::new();
    let mut pos = skip_whitespace(json, start + 1);
    while pos < end {
        pos = skip_whitespace(json, pos);
        if pos >= end || json[pos] == b'}' {
            break;
        }
        if json[pos] != b'"' {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected object key string",
            });
        }
        let key_pos = pos;
        let ks = pos + 1;
        let ke = find_string_end(json, ks)?;
        let key_raw = &json[ks..ke];
        pos = skip_whitespace(json, ke + 1);
        if pos >= end || json[pos] != b':' {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected colon after object key",
            });
        }
        pos = skip_whitespace(json, pos + 1);
        let vs = pos;
        let ve = skip_value(json, vs)?;

        if let Some(&first_pos) = seen.get(&decoded(key_raw)) {
            return Err(Error::DuplicateKey {
                key: String::from_utf8_lossy(key_raw).into_owned(),
                first_pos,
                pos: key_pos,
            });
        }
        seen.insert(decoded(key_raw), key_pos);

        pos = skip_whitespace(json, ve);
        if pos < end && json[pos] == b',' {
            pos += 1;
        }
    }
    Ok(())
}

/// Check every object in the value at `start` in one pass. Keeps its own list of
/// open containers, so no document is too deep for it.
fn scan_value_unique(json: &[u8], start: usize) -> Result<(), Error> {
    if !matches!(json.get(start), Some(b'{' | b'[')) {
        return Ok(());
    }
    let end = skip_value(json, start)?;
    // For each open container, the keys seen so far: `None` for an array.
    let mut open: Vec<Option<HashMap<Cow<'_, [u8]>, usize>>> = Vec::new();
    let mut pos = start;
    while pos < end {
        // A value, a member or the end of a container starts here.
        match open.last_mut() {
            Some(Some(_)) if json[pos] == b'}' => {
                open.pop();
                pos = after_value(json, pos + 1);
                continue;
            }
            Some(None) if json[pos] == b']' => {
                open.pop();
                pos = after_value(json, pos + 1);
                continue;
            }
            Some(Some(seen)) => {
                if json[pos] != b'"' {
                    return Err(Error::InvalidJsonSyntax {
                        pos,
                        msg: "Expected object key string",
                    });
                }
                let key_end = skip_string(json, pos)? - 1;
                let key = &json[pos + 1..key_end];
                if let Some(first_pos) = seen.insert(decoded(key), pos) {
                    return Err(Error::DuplicateKey {
                        key: String::from_utf8_lossy(key).into_owned(),
                        first_pos,
                        pos,
                    });
                }
                pos = skip_whitespace(json, key_end + 1);
                if json.get(pos) != Some(&b':') {
                    return Err(Error::InvalidJsonSyntax {
                        pos,
                        msg: "Expected colon after object key",
                    });
                }
                pos = skip_whitespace(json, pos + 1);
            }
            Some(None) | None => {}
        }
        match json.get(pos) {
            Some(b'{') => open.push(Some(HashMap::new())),
            Some(b'[') => open.push(None),
            _ => {
                pos = after_value(json, skip_value(json, pos)?);
                continue;
            }
        }
        pos = skip_whitespace(json, pos + 1);
    }
    if !open.is_empty() {
        return Err(Error::InvalidJsonSyntax {
            pos: end,
            msg: "Mismatched container delimiters",
        });
    }
    Ok(())
}

/// Skip whitespace and the comma after a value, if there is one.
fn after_value(json: &[u8], pos: usize) -> usize {
    let pos = skip_whitespace(json, pos);
    if json.get(pos) == Some(&b',') {
        return skip_whitespace(json, pos + 1);
    }
    pos
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_rejects_duplicate_key_quote_offsets() {
        // {"a":1,"b":2,"a":3}
        //  0123456789...
        // `{"a":1,"b":2,"a":3}` — first `"a"` opens at 1; second at 13
        let j = br#"{"a":1,"b":2,"a":3}"#;
        let e = check_duplicate_keys(j, DuplicateKeyPolicy::Error).unwrap_err();
        match e {
            Error::DuplicateKey {
                first_pos,
                pos,
                key,
            } => {
                assert_eq!(key, "a");
                assert_eq!(first_pos, 1);
                assert_eq!(j[first_pos], b'"');
                assert_eq!(pos, 13);
                assert_eq!(j[pos], b'"');
            }
            other => panic!("unexpected {other:?}"),
        }
        validate_unique_keys(j).unwrap_err();
    }

    #[test]
    fn first_and_last_report_wins_zero_key_alloc_path() {
        let j = br#"{"a":1,"b":2,"a":3}"#;
        let first = check_duplicate_keys(j, DuplicateKeyPolicy::First).unwrap();
        assert!(first.has_duplicates);
        assert_eq!(first.value_span(j, "a").unwrap(), b"1");
        assert_eq!(first.get("a").unwrap().occurrences, 2);
        assert_eq!(first.get("a").unwrap().first_key_pos, 1);
        assert_eq!(first.get("a").unwrap().last_key_pos, 13);
        // borrowed key_raw points into j
        let a = first.get("a").unwrap();
        assert_eq!(a.key_raw.as_ptr(), j[2..3].as_ptr());

        let last = check_duplicate_keys(j, DuplicateKeyPolicy::Last).unwrap();
        assert_eq!(last.value_span(j, "a").unwrap(), b"3");
        assert_eq!(last.get("b").unwrap().value(j), b"2");
    }

    #[test]
    fn unique_error_ok_report() {
        let j = br#"{"a":1,"b":2}"#;
        let r = check_duplicate_keys(j, DuplicateKeyPolicy::Error).unwrap();
        assert!(!r.has_duplicates);
        assert_eq!(r.keys.len(), 2);
        validate_unique_keys(j).unwrap();
    }

    #[test]
    fn deep_unique() {
        assert!(validate_unique_keys_deep(br#"{"ok":{"x":1},"bad":{"y":1,"y":2}}"#).is_err());
        validate_unique_keys_deep(br#"{"ok":{"x":1},"good":{"y":1,"z":2}}"#).unwrap();
    }

    #[test]
    fn deep_first_last_rejected() {
        assert!(matches!(
            check_duplicate_keys_deep(br#"{}"#, DuplicateKeyPolicy::First),
            Err(Error::InvalidPath { .. })
        ));
    }

    #[test]
    fn object_key_wins_single_pass() {
        let j = br#"{"a":1,"a":2}"#;
        assert_eq!(
            object_key_wins(j, 0, j.len(), b"a", DuplicateKeyPolicy::First).unwrap(),
            b"1"
        );
        assert_eq!(
            object_key_wins(j, 0, j.len(), b"a", DuplicateKeyPolicy::Last).unwrap(),
            b"2"
        );
        let e = object_key_wins(j, 0, j.len(), b"a", DuplicateKeyPolicy::Error).unwrap_err();
        match e {
            Error::DuplicateKey {
                first_pos, pos, ..
            } => {
                assert_eq!(j[first_pos], b'"');
                assert_eq!(j[pos], b'"');
                assert!(pos > first_pos);
            }
            other => panic!("{other:?}"),
        }
    }
}
