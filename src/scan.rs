use memchr::{memchr, memchr2};

use crate::error::Error;
use crate::key_eq::escaped_key_is;
use crate::path::{PathSegment, is_malformed};

/// Locates a JSON value byte-slice within a raw JSON buffer by its path.
///
/// A key written with escapes (`"\u0061"`) is found by its plain spelling (`a`)
/// when no key matches byte for byte.
///
/// Returns the slice of the raw JSON value (e.g., `b"123"`, `b"\"hello\""`, or `b"{\"nested\": true}"`).
///
/// **Warning:** this does not validate the document. It can return a value from
/// truncated or malformed input, and takes the first of two members with the same
/// key, where parsers such as `serde_json` take the last. Use
/// [`find_value_strict`](crate::find_value_strict) for input you do not trust.
///
/// # Examples
/// ```
/// use jshift::{find_value, parse_path};
///
/// let json = b"{\"metadata\": {\"author\": \"farmer\"}}";
/// let val = find_value(json, &parse_path("metadata.author")).unwrap();
/// assert_eq!(val, b"\"farmer\"");
/// ```
pub fn find_value<'a>(json: &'a [u8], path: &[PathSegment]) -> Result<&'a [u8], Error> {
    let (start, end) = find_value_offsets(json, path)?;
    Ok(&json[start..end])
}

/// Locate a member of the object at `object_path` whose key content equals `key_raw`
/// (escaped form as stored between quotes). If none does, the first member whose
/// escaped key decodes to `key` is used.
///
/// Returns `(key_open_quote, value_start, value_end)`.
pub(crate) fn find_object_member_offsets(
    json: &[u8],
    object_path: &[PathSegment],
    key_raw: &[u8],
    logical: &[u8],
) -> Result<(usize, usize, usize), Error> {
    let (obj_start, obj_end) = find_value_offsets(json, object_path)?;
    if obj_start >= json.len() || json[obj_start] != b'{' {
        return Err(Error::TypeMismatch {
            expected: "object",
            found: "primitive/array",
        });
    }

    let mut pos = obj_start + 1;
    // First member that matches only once its escapes are decoded. A raw match
    // anywhere in the object still wins.
    let mut escaped = None;
    loop {
        pos = skip_whitespace(json, pos);
        if pos >= obj_end {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Unexpected EOF inside object",
            });
        }
        if json[pos] == b'}' {
            return escaped.ok_or(Error::PathNotFound);
        }
        if json[pos] != b'"' {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected object key string starting with double quote",
            });
        }

        let key_open = pos;
        let key_start = pos + 1;
        let key_end = find_string_end(json, key_start)?;
        let key = &json[key_start..key_end];

        pos = key_end + 1;
        pos = skip_whitespace(json, pos);
        if pos >= json.len() || json[pos] != b':' {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected colon ':' key separator",
            });
        }
        pos += 1;
        pos = skip_whitespace(json, pos);
        let val_start = pos;
        let val_end = skip_value(json, val_start)?;

        if key == key_raw {
            return Ok((key_open, val_start, val_end));
        }
        if escaped.is_none() && escaped_key_is(key, logical) {
            escaped = Some((key_open, val_start, val_end));
        }

        pos = skip_whitespace(json, val_end);
        if pos >= json.len() {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Unexpected EOF",
            });
        }
        if json[pos] == b',' {
            pos += 1;
        } else if json[pos] == b'}' {
            return escaped.ok_or(Error::PathNotFound);
        } else {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected comma ',' or closing brace '}'",
            });
        }
    }
}

/// One pass over the object at `open`, finding every key in `keys` (on-wire form,
/// with the same escape fallback as a path walk). Returns
/// `(value_start, value_end, key_index)` per key, or `None` if any is missing or
/// the object cannot be read.
pub(crate) fn find_members(
    json: &[u8],
    open: usize,
    keys: &[&[u8]],
) -> Option<Vec<(usize, usize, usize)>> {
    // (byte-for-byte match, first match after decoding escapes)
    type Found = (Option<(usize, usize)>, Option<(usize, usize)>);
    let mut found: Vec<Found> = vec![(None, None); keys.len()];
    let mut missing = keys.len();
    let mut pos = skip_whitespace(json, open + 1);
    while missing > 0 && json.get(pos) != Some(&b'}') {
        if json.get(pos) != Some(&b'"') {
            return None;
        }
        let key_end = find_string_end(json, pos + 1).ok()?;
        let key = &json[pos + 1..key_end];
        pos = skip_whitespace(json, key_end + 1);
        if json.get(pos) != Some(&b':') {
            return None;
        }
        let start = skip_whitespace(json, pos + 1);
        let end = skip_value(json, start).ok()?;
        for (want, (exact, escaped)) in keys.iter().zip(&mut found) {
            if exact.is_none() && key == *want {
                *exact = Some((start, end));
                missing -= 1;
            } else if escaped.is_none() && escaped_key_is(key, want) {
                *escaped = Some((start, end));
            }
        }
        pos = skip_whitespace(json, end);
        match json.get(pos) {
            Some(b',') => pos = skip_whitespace(json, pos + 1),
            Some(b'}') => {}
            _ => return None,
        }
    }
    found
        .iter()
        .enumerate()
        .map(|(i, (exact, escaped))| exact.or(*escaped).map(|(s, e)| (s, e, i)))
        .collect()
}

/// Helper that locates a JSON value byte-slice boundaries within a raw JSON buffer by its path.
/// Returns a tuple of `(start_index, end_index)`.
///
/// The empty path is the root value, without the whitespace around it: callers
/// look at the first and last byte of the span to tell what the value is.
pub(crate) fn find_value_offsets(json: &[u8], path: &[PathSegment]) -> Result<(usize, usize), Error> {
    if path.is_empty() {
        let start = skip_whitespace(json, 0);
        if start == json.len() {
            // Nothing but whitespace, so there is no value to trim to.
            return Ok((0, json.len()));
        }
        return Ok((start, scan_backwards_whitespace(json, json.len())));
    }
    if is_malformed(path) {
        return Err(Error::PathNotFound);
    }
    let pos = skip_whitespace(json, 0);
    if pos >= json.len() {
        return Err(Error::InvalidJsonSyntax {
            pos,
            msg: "Unexpected EOF",
        });
    }

    match &path[0] {
        PathSegment::Key(_) => {
            if byte_at(json, pos)? != b'{' {
                return Err(Error::InvalidJsonSyntax {
                    pos,
                    msg: "Expected opening brace '{' for object",
                });
            }
            find_in_object_offsets(json, pos + 1, path)
        }
        PathSegment::Index(_) => {
            if byte_at(json, pos)? != b'[' {
                return Err(Error::InvalidJsonSyntax {
                    pos,
                    msg: "Expected opening bracket '[' for array",
                });
            }
            find_in_array_offsets(json, pos + 1, path)
        }
    }
}

/// Resolve `path` starting from a value that begins at `val_start` (absolute offset).
///
/// Used by structural indexes to jump into an array element (or other sub-value)
/// without re-scanning siblings.
pub(crate) fn find_from_value(
    json: &[u8],
    val_start: usize,
    path: &[PathSegment],
) -> Result<(usize, usize), Error> {
    if path.is_empty() {
        let end = skip_value(json, val_start)?;
        return Ok((val_start, end));
    }
    if is_malformed(path) {
        return Err(Error::PathNotFound);
    }
    if val_start >= json.len() {
        return Err(Error::InvalidJsonSyntax {
            pos: val_start,
            msg: "Unexpected EOF",
        });
    }
    match &path[0] {
        PathSegment::Key(_) => {
            if json[val_start] != b'{' {
                return Err(Error::TypeMismatch {
                    expected: "object",
                    found: "primitive/array",
                });
            }
            find_in_object_offsets(json, val_start + 1, path)
        }
        PathSegment::Index(_) => {
            if json[val_start] != b'[' {
                return Err(Error::TypeMismatch {
                    expected: "array",
                    found: "primitive/object",
                });
            }
            find_in_array_offsets(json, val_start + 1, path)
        }
    }
}

/// Recursively or iteratively scans an object starting after the '{' or after a key-value comma.
fn find_in_object_offsets(
    json: &[u8],
    mut pos: usize,
    path: &[PathSegment],
) -> Result<(usize, usize), Error> {
    let target_key = match &path[0] {
        PathSegment::Key(key) => key.as_bytes(),
        _ => return Err(Error::PathNotFound),
    };

    // First member that matches only once its escapes are decoded. A raw match
    // anywhere in the object still wins.
    let mut escaped = None;
    loop {
        pos = skip_whitespace(json, pos);
        if pos >= json.len() {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Unexpected EOF",
            });
        }

        // Check if we hit the end of the object before finding the key
        if json[pos] == b'}' {
            break;
        }

        // We expect a string key starting with '"'
        if json[pos] != b'"' {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected object key string starting with double quote",
            });
        }

        let key_start = pos + 1;
        let key_end = find_string_end(json, key_start)?;
        let key = &json[key_start..key_end];

        pos = key_end + 1; // move past closing '"'

        // Skip whitespace and locate the ':' delimiter
        pos = skip_whitespace(json, pos);
        if pos >= json.len() || json[pos] != b':' {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected colon ':' key separator",
            });
        }
        pos += 1; // move past ':'

        pos = skip_whitespace(json, pos);
        let val_start = pos;
        if pos >= json.len() {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Unexpected EOF before value",
            });
        }

        if key == target_key {
            return descend(json, val_start, path);
        }
        if escaped.is_none() && escaped_key_is(key, target_key) {
            escaped = Some(val_start);
        }
        let val_end = skip_value(json, val_start)?;
        pos = val_end;
        pos = skip_whitespace(json, pos);
        if pos >= json.len() {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Unexpected EOF",
            });
        }

        if json[pos] == b',' {
            pos += 1; // Move past comma to scan next key-value pair
        } else if json[pos] == b'}' {
            break; // End of object
        } else {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected comma ',' or closing brace '}'",
            });
        }
    }
    match escaped {
        Some(val_start) => descend(json, val_start, path),
        None => Err(Error::PathNotFound),
    }
}

/// Continue a path walk at the value of the member that matched `path[0]`.
fn descend(json: &[u8], val_start: usize, path: &[PathSegment]) -> Result<(usize, usize), Error> {
    if path.len() == 1 {
        let val_end = skip_value(json, val_start)?;
        return Ok((val_start, val_end));
    }
    match &path[1] {
        PathSegment::Key(_) => {
            if json[val_start] == b'{' {
                return find_in_object_offsets(json, val_start + 1, &path[1..]);
            }
            Err(Error::TypeMismatch {
                expected: "object",
                found: "primitive/array",
            })
        }
        PathSegment::Index(_) => {
            if json[val_start] == b'[' {
                return find_in_array_offsets(json, val_start + 1, &path[1..]);
            }
            Err(Error::TypeMismatch {
                expected: "array",
                found: "primitive/object",
            })
        }
    }
}

/// Recursively scans an array starting after the '[' or after an element comma.
fn find_in_array_offsets(
    json: &[u8],
    mut pos: usize,
    path: &[PathSegment],
) -> Result<(usize, usize), Error> {
    let target_idx = match path[0] {
        PathSegment::Index(idx) => idx,
        _ => return Err(Error::PathNotFound),
    };

    // Skip elements to reach the target index
    for _ in 0..target_idx {
        pos = skip_whitespace(json, pos);
        if pos >= json.len() || json[pos] == b']' {
            return Err(Error::IndexOutOfBounds {
                index: target_idx,
            });
        }
        pos = skip_value(json, pos)?;
        pos = skip_whitespace(json, pos);
        if pos >= json.len() {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Unexpected EOF",
            });
        }
        if json[pos] != b',' {
            if json[pos] == b']' {
                return Err(Error::IndexOutOfBounds {
                    index: target_idx,
                });
            }
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Expected comma ',' array element separator",
            });
        }
        pos += 1; // skip comma
    }

    pos = skip_whitespace(json, pos);
    if pos >= json.len() || json[pos] == b']' {
        return Err(Error::IndexOutOfBounds {
            index: target_idx,
        });
    }

    let val_start = pos;
    if path.len() == 1 {
        let val_end = skip_value(json, val_start)?;
        return Ok((val_start, val_end));
    }

    // Descend without scanning the rest of this element when nested paths remain.
    match &path[1] {
        PathSegment::Key(_) => {
            if json[val_start] == b'{' {
                find_in_object_offsets(json, val_start + 1, &path[1..])
            } else {
                Err(Error::TypeMismatch {
                    expected: "object",
                    found: "primitive/array",
                })
            }
        }
        PathSegment::Index(_) => {
            if json[val_start] == b'[' {
                find_in_array_offsets(json, val_start + 1, &path[1..])
            } else {
                Err(Error::TypeMismatch {
                    expected: "array",
                    found: "primitive/object",
                })
            }
        }
    }
}

pub(crate) fn scan_backwards_whitespace(json: &[u8], mut pos: usize) -> usize {
    while pos > 0 {
        match json[pos - 1] {
            b' ' | b'\t' | b'\n' | b'\r' => pos -= 1,
            _ => break,
        }
    }
    pos
}

/// Skips a JSON value (primitive, string, array, or object) starting at `pos`.
/// Returns the index immediately following the value.
pub(crate) fn skip_value(json: &[u8], mut pos: usize) -> Result<usize, Error> {
    pos = skip_whitespace(json, pos);
    if pos >= json.len() {
        return Err(Error::InvalidJsonSyntax {
            pos,
            msg: "Unexpected EOF",
        });
    }

    match json[pos] {
        b'"' => skip_string(json, pos),
        b'{' | b'[' => skip_squash(json, pos),
        _ => {
            // Primitive (number, true, false, null)
            let start = pos;
            while pos < json.len() {
                match json[pos] {
                    b' ' | b'\t' | b'\n' | b'\r' | b',' | b'}' | b']' => break,
                    _ => pos += 1,
                }
            }
            if pos == start {
                return Err(Error::InvalidJsonSyntax {
                    pos: start,
                    msg: "Expected JSON value",
                });
            }
            Ok(pos)
        }
    }
}

/// True for bytes that must interrupt a bulk container/string skip.
#[inline(always)]
fn is_squash_stop(ch: u8) -> bool {
    matches!(ch, b'"' | b'\\' | b'{' | b'}' | b'[' | b']')
}

/// Skip `{...}` / `[...]` with unified nesting depth (gjson `scan_squash`).
///
/// Continuous 16-byte unrolled scan keeps the CPU in one tight loop — important when
/// skipping large arrays of short-string objects (memchr call overhead adds up).
/// Safe Rust only (`forbid(unsafe_code)`).
fn skip_squash(json: &[u8], open_pos: usize) -> Result<usize, Error> {
    squash(json, open_pos, open_pos.saturating_add(SHORT_CONTAINER))
}

/// Containers that close within this many bytes are scanned byte by byte, which
/// is quicker than setting up a block. Longer ones switch to
/// [`crate::skip_blocks`].
const SHORT_CONTAINER: usize = 128;

/// Scan a container, handing over to the block scanner once past `hand_over`.
/// With `hand_over == usize::MAX` this is the plain scanner, which the tests use
/// as the reference.
#[inline(always)]
fn squash(json: &[u8], open_pos: usize, mut hand_over: usize) -> Result<usize, Error> {
    let mut depth = 1isize;
    let mut i = open_pos + 1;
    let len = json.len();

    while depth > 0 {
        // Bulk: advance until a structural stop byte (16-byte windows).
        while i + 16 <= len {
            if is_squash_stop(json[i])
                || is_squash_stop(json[i + 1])
                || is_squash_stop(json[i + 2])
                || is_squash_stop(json[i + 3])
                || is_squash_stop(json[i + 4])
                || is_squash_stop(json[i + 5])
                || is_squash_stop(json[i + 6])
                || is_squash_stop(json[i + 7])
                || is_squash_stop(json[i + 8])
                || is_squash_stop(json[i + 9])
                || is_squash_stop(json[i + 10])
                || is_squash_stop(json[i + 11])
                || is_squash_stop(json[i + 12])
                || is_squash_stop(json[i + 13])
                || is_squash_stop(json[i + 14])
                || is_squash_stop(json[i + 15])
            {
                while !is_squash_stop(json[i]) {
                    i += 1;
                }
                break;
            }
            i += 16;
        }
        while i < len && !is_squash_stop(json[i]) {
            i += 1;
        }

        if i >= len {
            return Err(Error::InvalidJsonSyntax {
                pos: i,
                msg: "Unclosed container",
            });
        }

        // `i` is on a stop byte, so outside any string and not escaped.
        if i >= hand_over {
            if let Some(end) = crate::skip_blocks::close_from(json, i, depth.unsigned_abs()) {
                return Ok(end);
            }
            // Unterminated: finish byte by byte to report what is wrong.
            hand_over = usize::MAX;
        }

        match json[i] {
            b'"' => i = skip_string(json, i)?,
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' => {
                depth -= 1;
                i += 1;
            }
            b'\\' => {
                i += 1;
                if i < len {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    Ok(i)
}

/// Strings are compared byte by byte for this long before using `memchr2`.
const LONG_STRING: usize = 32;

/// Skip a JSON string starting at the opening `"`. Returns index after the closer.
///
/// gjson-style: unrolled scan for `"` / `\`; on `\`, skip the next byte. Correct for
/// locating the terminator in valid JSON (including `\\` and `\"`).
#[inline]
pub(crate) fn skip_string(json: &[u8], quote_pos: usize) -> Result<usize, Error> {
    let mut i = quote_pos + 1;
    let len = json.len();
    // Past this point the string is long enough for `memchr2` to pay off.
    let long = i.saturating_add(LONG_STRING);
    loop {
        while i + 8 <= len {
            if i >= long {
                i = memchr2(b'"', b'\\', &json[i..]).map_or(len, |n| i + n);
                break;
            }
            let c0 = json[i];
            if c0 == b'"' || c0 == b'\\' {
                break;
            }
            let c1 = json[i + 1];
            if c1 == b'"' || c1 == b'\\' {
                i += 1;
                break;
            }
            let c2 = json[i + 2];
            if c2 == b'"' || c2 == b'\\' {
                i += 2;
                break;
            }
            let c3 = json[i + 3];
            if c3 == b'"' || c3 == b'\\' {
                i += 3;
                break;
            }
            let c4 = json[i + 4];
            if c4 == b'"' || c4 == b'\\' {
                i += 4;
                break;
            }
            let c5 = json[i + 5];
            if c5 == b'"' || c5 == b'\\' {
                i += 5;
                break;
            }
            let c6 = json[i + 6];
            if c6 == b'"' || c6 == b'\\' {
                i += 6;
                break;
            }
            let c7 = json[i + 7];
            if c7 == b'"' || c7 == b'\\' {
                i += 7;
                break;
            }
            i += 8;
        }
        while i < len && json[i] != b'"' && json[i] != b'\\' {
            i += 1;
        }
        if i >= len {
            return Err(Error::InvalidJsonSyntax {
                pos: quote_pos,
                msg: "Unclosed string literal",
            });
        }
        if json[i] == b'"' {
            return Ok(i + 1);
        }
        // `\` + following byte
        i += 2;
        if i > len {
            return Err(Error::InvalidJsonSyntax {
                pos: quote_pos,
                msg: "Unclosed string literal",
            });
        }
    }
}

/// Finds the end of a JSON string starting *after* the opening double-quote.
/// Returns the index of the closing double-quote.
///
/// Fast path: if the slice up to the next `"` contains no `\`, accept immediately
/// (common for keys/values without escapes). Otherwise fall back to backslash-parity.
pub(crate) fn find_string_end(json: &[u8], mut pos: usize) -> Result<usize, Error> {
    while pos < json.len() {
        let Some(next_pos) = memchr(b'"', &json[pos..]) else {
            return Err(Error::InvalidJsonSyntax {
                pos,
                msg: "Unclosed string literal",
            });
        };
        let found_idx = pos + next_pos;
        // No backslash in this span ⇒ the quote cannot be escaped.
        if memchr(b'\\', &json[pos..found_idx]).is_none() {
            return Ok(found_idx);
        }
        // Escape present: classic odd/even backslash run before the quote.
        let mut backslashes = 0usize;
        let mut check = found_idx;
        while check > 0 && json[check - 1] == b'\\' {
            backslashes += 1;
            check -= 1;
        }
        if backslashes % 2 == 0 {
            return Ok(found_idx);
        }
        pos = found_idx + 1;
    }
    Err(Error::InvalidJsonSyntax {
        pos,
        msg: "Unclosed string literal",
    })
}

/// Read `json[pos]` or return a syntax error (no panic on empty / short buffers).
#[inline]
pub(crate) fn byte_at(json: &[u8], pos: usize) -> Result<u8, Error> {
    json.get(pos).copied().ok_or(Error::InvalidJsonSyntax {
        pos,
        msg: "Unexpected EOF",
    })
}

/// Skips whitespace characters starting at `pos`.
#[inline(always)]
pub(crate) fn skip_whitespace(json: &[u8], mut pos: usize) -> usize {
    while pos < json.len() {
        match json[pos] {
            b' ' | b'\t' | b'\n' | b'\r' => pos += 1,
            _ => break,
        }
    }
    pos
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The block scanner must agree with the plain one, errors included,
    /// whether it takes over at once or after the short-container probe.
    fn check(json: &[u8], open: usize) {
        let want = squash(json, open, usize::MAX);
        for hand_over in [open + 1, open + 7, open + SHORT_CONTAINER] {
            assert_eq!(
                squash(json, open, hand_over),
                want,
                "open {open} hand-over {hand_over} in {:?}",
                String::from_utf8_lossy(json)
            );
        }
    }

    fn next(state: &mut u64) -> usize {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        (*state >> 1) as usize
    }

    #[test]
    fn block_scan_matches_scalar_on_random_and_damaged_input() {
        // Fragments weighted towards what matters: quotes, runs of
        // backslashes, brackets, and filler long enough to cross blocks.
        let parts: &[&str] = &[
            "{", "}", "[", "]", "\"", "\"", "\\", "\\\\", "\\\"", ",", ":", "a", "1", " ", "é",
            "\"key\":", "\"a } ] string\"", "0123456789012345678901234567890123456789",
        ];
        let mut state = 0x5EED_0003u64;
        for _ in 0..30_000 {
            let mut json = vec![b'['];
            for _ in 0..next(&mut state) % 120 {
                json.extend_from_slice(parts[next(&mut state) % parts.len()].as_bytes());
            }
            if next(&mut state) % 2 == 0 {
                json.extend_from_slice(b"]]]");
            }
            check(&json, 0);
        }
    }

    #[test]
    fn block_scan_matches_scalar_at_every_block_offset() {
        let tricky: &[&str] = &[
            "]", "}", "\"]\"", "\"\\\"]\"]", "\"\\\\\"]", "\\]]", "[[[]]]]", "\"abc", "\\",
            "",
        ];
        for pad in 0..200 {
            for tail in tricky {
                // Padding outside and inside a string, before the interesting bytes.
                for json in [
                    format!("[{}{tail}", " ".repeat(pad)),
                    format!("[\"{}{tail}\"]", "x".repeat(pad)),
                    format!("[\"{}\\\"{tail}\",1]", "x".repeat(pad)),
                    format!("{}[{{}},{tail}", " ".repeat(pad)),
                ] {
                    let open = json.find('[').unwrap_or(0);
                    check(json.as_bytes(), open);
                }
            }
        }
    }
}
