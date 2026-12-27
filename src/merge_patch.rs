//! RFC 7396 JSON Merge Patch — on raw buffers, no `Value` tree.
//!
//! Semantics (RFC 7396):
//! * If the patch is **not** an object → replace the target with the patch.
//! * If the patch **is** an object:
//!   * target becomes `{}` when it is not already an object;
//!   * for each key in the patch:
//!     * value `null` → **delete** that key from the target;
//!     * otherwise → recursive merge into `target[key]`.
//!
//! Differs from [`crate::merge_object_shallow`]: merge patch **deletes** on null
//! and **recurses** into nested objects.
//!
//! ```
//! use jshift::{merge_patch, JsonDoc, TypedDoc};
//!
//! let mut doc = TypedDoc::from_slice(br#"{"a":{"b":1,"c":2},"d":3}"#);
//! merge_patch(doc.as_mut_vec(), br#"{"a":{"b":9,"c":null},"e":4}"#).unwrap();
//! assert_eq!(doc.get::<u64>("a.b").unwrap(), 9);
//! assert!(!doc.contains("a.c").unwrap());
//! assert_eq!(doc.get::<u64>("d").unwrap(), 3);
//! assert_eq!(doc.get::<u64>("e").unwrap(), 4);
//! ```

use std::borrow::Cow;

use crate::error::Error;
use crate::key_eq::Decoded;
use crate::mutate::{expand_delete_whitespace, splice_many, upsert_at_path};
use crate::path::PathSegment;
use crate::scan::{
    byte_at, find_string_end, find_value_offsets, scan_backwards_whitespace, skip_value,
    skip_whitespace,
};

/// How deeply objects may nest in a merge patch: as deep as `serde_json` parses
/// and the default of [`Limits`](crate::Limits). Each level takes stack space and
/// another scan of what is inside it.
const MAX_PATCH_DEPTH: usize = 128;

/// Refuse the object at nesting level `depth` (1 for the patch itself) if too deep.
fn check_patch_depth(depth: usize) -> Result<(), Error> {
    if depth > MAX_PATCH_DEPTH {
        return Err(Error::LimitExceeded {
            kind: "depth",
            limit: MAX_PATCH_DEPTH,
            found: depth,
        });
    }
    Ok(())
}

/// Apply RFC 7396 merge patch to the document root.
///
/// On error the document is unchanged. See [`merge_patch_at`].
#[inline]
pub fn merge_patch(target: &mut Vec<u8>, patch: &[u8]) -> Result<(), Error> {
    merge_patch_at(target, &[], patch)
}

/// Apply merge patch to the value at `path` (empty path = root), creating
/// missing object parents like [`upsert_at_path`].
///
/// The whole patch is worked out before anything is written, so on error
/// `target` is unchanged. Each object the patch reaches is scanned once,
/// however many of its keys the patch names, and every byte moves at most once.
///
/// If the patch repeats a key, the last one counts, as in most JSON parsers.
/// Scalars and arrays in the patch are copied as they are, without validation.
///
/// A patch whose objects nest more than 128 levels deep is refused with
/// [`Error::LimitExceeded`]. The document itself may be deeper.
///
/// ```
/// use jshift::{merge_patch_at, parse_path};
///
/// let mut doc = br#"{"user":{"name":"ann","tmp":1}}"#.to_vec();
/// let user = parse_path("user");
/// merge_patch_at(&mut doc, &user, br#"{"tmp":null,"age":7}"#).unwrap();
/// assert_eq!(doc, br#"{"user":{"name":"ann","age":7}}"#);
///
/// // A broken patch changes nothing.
/// assert!(merge_patch_at(&mut doc, &user, br#"{"name":"bob","age":}"#).is_err());
/// assert_eq!(doc, br#"{"user":{"name":"ann","age":7}}"#);
/// ```
pub fn merge_patch_at(
    target: &mut Vec<u8>,
    path: &[PathSegment],
    patch: &[u8],
) -> Result<(), Error> {
    let start = skip_whitespace(patch, 0);
    if start >= patch.len() {
        return Err(Error::InvalidJsonSyntax {
            pos: start,
            msg: "Empty merge patch value",
        });
    }
    let patch = &patch[start..skip_value(patch, start)?];

    if patch[0] == b'{' {
        match find_value_offsets(target, path) {
            Ok((open, end)) if target.get(open) == Some(&b'{') => {
                return merge_object(target, open, end, patch, true);
            }
            Ok(_) | Err(Error::PathNotFound) => {}
            Err(e) => return Err(e),
        }
    }
    // Nothing to merge into: the patch, without its nulls, is the new value.
    let value = new_value(patch, 1)?;
    if path.is_empty() {
        target.clear();
        target.extend_from_slice(&value);
        return Ok(());
    }
    upsert_at_path(target, path, &value)
}

/// Merge the members of `patch` into the object at `open..end`. With `deep`, by the
/// rules of RFC 7396; without, each member replaces or adds a whole value.
pub(crate) fn merge_object(
    json: &mut Vec<u8>,
    open: usize,
    end: usize,
    patch: &[u8],
    deep: bool,
) -> Result<(), Error> {
    let mut plan = Plan {
        deep,
        spans: Vec::new(),
        values: Vec::new(),
    };
    plan.object(json, open, end, patch, 1)?;
    let Plan { spans, values, .. } = plan;
    splice_many(json, &spans, |i| values.get(i).map_or(&[], |v| &**v));
    Ok(())
}

/// Every change a patch makes, found before any is made.
struct Plan<'p> {
    deep: bool,
    /// `(start, end, index into values)`, in document order and not overlapping.
    /// A deletion has [`NOTHING`] for its index.
    spans: Vec<(usize, usize, usize)>,
    values: Vec<Cow<'p, [u8]>>,
}

const NOTHING: usize = usize::MAX;

/// One member of a patch object, and the member it stands for in the target.
struct Entry<'p> {
    /// Decoded.
    key: Cow<'p, str>,
    value: &'p [u8],
    /// Position in the patch.
    order: usize,
    found: Option<Member>,
    /// The target spells the key the plain way. As in a path lookup, that beats
    /// a key that only matches once its escapes are decoded.
    exact: bool,
}

/// Where a member of the target object is.
#[derive(Clone, Copy)]
struct Member {
    /// Position among the members of its object.
    index: usize,
    key_open: usize,
    value_start: usize,
    value_end: usize,
    next_comma: Option<usize>,
}

impl<'p> Plan<'p> {
    fn replace(&mut self, start: usize, end: usize, value: Cow<'p, [u8]>) {
        self.spans.push((start, end, self.values.len()));
        self.values.push(value);
    }

    /// Plan the merge of `patch`, at nesting level `depth` of the whole patch, into
    /// the object at `open..end`.
    fn object(
        &mut self,
        json: &[u8],
        open: usize,
        end: usize,
        patch: &'p [u8],
        depth: usize,
    ) -> Result<(), Error> {
        check_patch_depth(depth)?;
        let mut entries = read_patch(patch)?;
        if entries.is_empty() {
            return Ok(());
        }
        let (members, close) = locate(json, open, &mut entries)?;

        let mut hits: Vec<(Member, &'p [u8])> = entries
            .iter()
            .filter_map(|e| e.found.map(|m| (m, e.value)))
            .collect();
        hits.sort_unstable_by_key(|(m, _)| m.index);

        let mut deleted = 0;
        // Neighbours are deleted together, so that each comma goes only once.
        let mut run: Option<(Member, Member)> = None;
        for (member, value) in hits {
            if self.deep && value == b"null" {
                deleted += 1;
                run = match run {
                    Some((first, last)) if last.index + 1 == member.index => Some((first, member)),
                    Some((first, last)) => {
                        self.delete(json, first, last);
                        Some((member, member))
                    }
                    None => Some((member, member)),
                };
                continue;
            }
            if let Some((first, last)) = run.take() {
                self.delete(json, first, last);
            }
            let (start, stop) = (member.value_start, member.value_end);
            if !self.deep {
                self.replace(start, stop, Cow::Borrowed(value));
            } else if value[0] == b'{' && json[start] == b'{' {
                self.object(json, start, stop, value, depth + 1)?;
            } else {
                self.replace(start, stop, new_value(value, depth + 1)?);
            }
        }
        if let Some((first, last)) = run {
            self.delete(json, first, last);
        }

        entries.retain(|e| e.found.is_none() && !(self.deep && e.value == b"null"));
        if entries.is_empty() {
            return Ok(());
        }
        // A key that was not found means the scan went all the way to the end.
        let close = close.filter(|c| c + 1 == end).ok_or(Error::InvalidJsonSyntax {
            pos: end.saturating_sub(1),
            msg: "Mismatched container delimiters",
        })?;
        entries.sort_unstable_by_key(|e| e.order);
        let mut added = Vec::new();
        for entry in &entries {
            if deleted < members || !added.is_empty() {
                added.push(b',');
            }
            crate::convert::write_json_string(&mut added, &entry.key);
            added.push(b':');
            if self.deep {
                write_new_value(entry.value, &mut added, depth + 1)?;
            } else {
                added.extend_from_slice(entry.value);
            }
        }
        self.replace(close, close, Cow::Owned(added));
        Ok(())
    }

    /// Delete the members from `first` to `last` with one of the commas around them
    /// and the whitespace next to them, as [`delete_key`](crate::delete_key) does.
    fn delete(&mut self, json: &[u8], first: Member, last: Member) {
        let (start, end) = if first.index > 0 {
            let comma = scan_backwards_whitespace(json, first.key_open) - 1;
            (comma, last.value_end)
        } else {
            (first.key_open, last.next_comma.map_or(last.value_end, |c| c + 1))
        };
        let (start, end) = expand_delete_whitespace(json, start, end);
        self.spans.push((start, end, NOTHING));
    }
}

/// Scan the object at `open` once and note where each entry's key is. Stops early
/// when all are found. Returns the number of members seen, and the closing brace
/// if the scan reached it.
fn locate(
    json: &[u8],
    open: usize,
    entries: &mut [Entry<'_>],
) -> Result<(usize, Option<usize>), Error> {
    let mut left = entries.len();
    let mut index = 0;
    let mut pos = skip_whitespace(json, open + 1);
    while byte_at(json, pos)? != b'}' {
        let member = read_member(json, pos)?;
        if let Some((i, exact)) = entry_for(entries, &json[pos + 1..member.key_end]) {
            let entry = &mut entries[i];
            if !entry.exact && (exact || entry.found.is_none()) {
                entry.found = Some(Member {
                    index,
                    key_open: pos,
                    value_start: member.value_start,
                    value_end: member.value_end,
                    next_comma: member.comma,
                });
                entry.exact = exact;
                left -= usize::from(exact);
            }
        }
        index += 1;
        match member.comma {
            _ if left == 0 => return Ok((index, None)),
            Some(comma) => pos = skip_whitespace(json, comma + 1),
            None => {
                pos = skip_whitespace(json, member.value_end);
                break;
            }
        }
    }
    Ok((index, Some(pos)))
}

/// The entry whose key is `wire` (the bytes between the quotes), and whether it is
/// spelled the way jshift writes it.
fn entry_for(entries: &[Entry<'_>], wire: &[u8]) -> Option<(usize, bool)> {
    let find = |key: &[u8]| {
        entries
            .binary_search_by(|e| e.key.as_bytes().cmp(key))
            .ok()
    };
    if memchr::memchr(b'\\', wire).is_none() {
        return find(wire).map(|i| (i, true));
    }
    let key: Vec<u8> = Decoded::new(wire).collect();
    // Same length: there was no valid escape, so this is not a readable key.
    let i = find(&key).filter(|_| key.len() < wire.len())?;
    let plain = crate::convert::escape_json_key(&entries[i].key);
    Some((i, plain.as_bytes() == wire))
}

/// Offsets of one `"key": value` and the comma after it.
struct RawMember {
    /// The closing quote of the key.
    key_end: usize,
    value_start: usize,
    value_end: usize,
    comma: Option<usize>,
}

/// Read the member that starts at `pos`, up to the `,` or `}` after it.
fn read_member(json: &[u8], pos: usize) -> Result<RawMember, Error> {
    let syntax = |pos, msg| Err(Error::InvalidJsonSyntax { pos, msg });
    if json[pos] != b'"' {
        return syntax(pos, "Expected object key string starting with double quote");
    }
    let key_end = find_string_end(json, pos + 1)?;
    let colon = skip_whitespace(json, key_end + 1);
    if byte_at(json, colon)? != b':' {
        return syntax(colon, "Expected colon ':' key separator");
    }
    let value_start = skip_whitespace(json, colon + 1);
    let value_end = skip_value(json, value_start)?;
    let after = skip_whitespace(json, value_end);
    let comma = match byte_at(json, after)? {
        b',' => Some(after),
        b'}' => None,
        _ => return syntax(after, "Expected comma ',' or closing brace '}'"),
    };
    Ok(RawMember {
        key_end,
        value_start,
        value_end,
        comma,
    })
}

/// The members of a patch object, sorted by key, the last of any duplicates.
fn read_patch(patch: &[u8]) -> Result<Vec<Entry<'_>>, Error> {
    let open = skip_whitespace(patch, 0);
    if patch.get(open) != Some(&b'{') {
        return Err(Error::TypeMismatch {
            expected: "object",
            found: "primitive/array",
        });
    }
    let mut entries = Vec::new();
    let mut pos = skip_whitespace(patch, open + 1);
    while byte_at(patch, pos)? != b'}' {
        let member = read_member(patch, pos)?;
        entries.push(Entry {
            key: decode_key(&patch[pos..=member.key_end])?,
            value: &patch[member.value_start..member.value_end],
            order: entries.len(),
            found: None,
            exact: false,
        });
        match member.comma {
            Some(comma) => pos = skip_whitespace(patch, comma + 1),
            None => break,
        }
    }
    entries.sort_unstable_by(|a, b| a.key.cmp(&b.key).then(b.order.cmp(&a.order)));
    entries.dedup_by(|a, b| a.key == b.key);
    Ok(entries)
}

/// Decode a key given with its quotes.
fn decode_key(literal: &[u8]) -> Result<Cow<'_, str>, Error> {
    let raw = &literal[1..literal.len() - 1];
    if memchr::memchr(b'\\', raw).is_none() {
        return std::str::from_utf8(raw)
            .map(Cow::Borrowed)
            .map_err(|_| Error::TypeMismatch {
                expected: "utf-8 key",
                found: "invalid utf-8",
            });
    }
    crate::convert::from_json_string(literal)
        .map(Cow::Owned)
        .ok_or(Error::TypeMismatch {
            expected: "string key",
            found: "invalid escape",
        })
}

/// What a patch value becomes where there is no object to merge it into.
fn new_value(patch: &[u8], depth: usize) -> Result<Cow<'_, [u8]>, Error> {
    if patch[0] != b'{' {
        return Ok(Cow::Borrowed(patch));
    }
    let mut value = Vec::with_capacity(patch.len());
    write_new_value(patch, &mut value, depth)?;
    Ok(Cow::Owned(value))
}

fn write_new_value(patch: &[u8], out: &mut Vec<u8>, depth: usize) -> Result<(), Error> {
    if patch[0] != b'{' {
        out.extend_from_slice(patch);
        return Ok(());
    }
    check_patch_depth(depth)?;
    let mut entries = read_patch(patch)?;
    entries.retain(|e| e.value != b"null");
    entries.sort_unstable_by_key(|e| e.order);
    out.push(b'{');
    for (i, entry) in entries.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        crate::convert::write_json_string(out, &entry.key);
        out.push(b':');
        write_new_value(entry.value, out, depth + 1)?;
    }
    out.push(b'}');
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path::try_parse_path;
    use crate::typed_doc::{JsonDoc, TypedDoc};

    #[test]
    fn rfc7396_examples() {
        // RFC 7396 §3 examples (simplified)
        let mut t = br#"{"a":"b"}"#.to_vec();
        merge_patch(&mut t, br#"{"a":"c"}"#).unwrap();
        assert_eq!(t, br#"{"a":"c"}"#);

        let mut t = br#"{"a":"b"}"#.to_vec();
        merge_patch(&mut t, br#"{"b":"c"}"#).unwrap();
        let doc = TypedDoc::from_vec(t);
        assert_eq!(doc.get_str("a").unwrap(), "b");
        assert_eq!(doc.get_str("b").unwrap(), "c");

        let mut t = br#"{"a":"b"}"#.to_vec();
        merge_patch(&mut t, br#"{"a":null}"#).unwrap();
        assert_eq!(t, br#"{}"#);

        let mut t = br#"{"a":{"b":"c"}}"#.to_vec();
        merge_patch(&mut t, br#"{"a":{"b":"d","c":null}}"#).unwrap();
        let doc = TypedDoc::from_vec(t);
        assert_eq!(doc.get_str("a.b").unwrap(), "d");
        assert!(!doc.contains("a.c").unwrap());
    }

    #[test]
    fn replace_root_with_array() {
        let mut t = br#"{"a":1}"#.to_vec();
        merge_patch(&mut t, br#"[1,2]"#).unwrap();
        assert_eq!(t, br#"[1,2]"#);
    }

    #[test]
    fn path_string_merge() {
        let mut doc = TypedDoc::from_slice(br#"{"user":{"name":"x","age":1}}"#);
        let path = try_parse_path("user").unwrap();
        merge_patch_at(doc.as_mut_vec(), &path, br#"{"age":2,"city":"y"}"#).unwrap();
        assert_eq!(doc.get::<u64>("user.age").unwrap(), 2);
        assert_eq!(doc.get_str("user.name").unwrap(), "x");
        assert_eq!(doc.get_str("user.city").unwrap(), "y");
    }
}
