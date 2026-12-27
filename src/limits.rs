//! Depth / size limits — DoS-oriented guards (roadmap correctness track).
//!
//! Optional checks for untrusted payloads. Default APIs remain unlimited;
//! call [`check_document`] / [`check_depth`] when you need a hard ceiling.
//!
//! ```
//! use jshift::{check_document, Limits, Error};
//!
//! let deep = br#"[[[1]]]"#;
//! assert!(check_document(deep, &Limits { max_depth: 10, max_bytes: 1024 }).is_ok());
//! assert!(matches!(
//!     check_document(deep, &Limits { max_depth: 1, max_bytes: 1024 }),
//!     Err(Error::LimitExceeded { .. })
//! ));
//! ```

use crate::error::Error;
use crate::scan::{skip_string, skip_value, skip_whitespace};
use crate::strict::Nesting;

/// Limits applied by [`check_document`] / [`check_depth`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Maximum container nesting depth (`[` / `{`).
    pub max_depth: usize,
    /// Maximum input length in bytes.
    pub max_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_depth: 128,
            max_bytes: 64 * 1024 * 1024, // 64 MiB
        }
    }
}

impl Limits {
    /// Strict-ish defaults for untrusted network JSON.
    pub fn strict() -> Self {
        Self {
            max_depth: 32,
            max_bytes: 1024 * 1024, // 1 MiB
        }
    }

    pub fn unlimited() -> Self {
        Self {
            max_depth: usize::MAX,
            max_bytes: usize::MAX,
        }
    }
}

/// Reject oversized buffers and excessive nesting (single structural pass).
pub fn check_document(json: &[u8], limits: &Limits) -> Result<(), Error> {
    if json.len() > limits.max_bytes {
        return Err(Error::LimitExceeded {
            kind: "bytes",
            limit: limits.max_bytes,
            found: json.len(),
        });
    }
    check_depth(json, limits.max_depth)
}

/// Measure max nesting depth of the root value; error if `> max_depth`.
///
/// Uses no recursion, so a hostile document cannot exhaust the stack, whatever
/// `max_depth` is.
pub fn check_depth(json: &[u8], max_depth: usize) -> Result<(), Error> {
    let start = skip_whitespace(json, 0);
    if start >= json.len() {
        return Err(Error::InvalidJsonSyntax {
            pos: start,
            msg: "Empty document",
        });
    }
    let mut peak = 0usize;
    walk_depth(json, start, max_depth, &mut peak)
}

/// Report peak nesting depth without failing (still errors on syntax).
///
/// ```
/// use jshift::measure_depth;
///
/// assert_eq!(measure_depth(br#"{"a":[1,{"b":2}]}"#).unwrap(), 3);
/// // Any depth is safe to measure.
/// let deep = "[".repeat(200_000) + &"]".repeat(200_000);
/// assert_eq!(measure_depth(deep.as_bytes()).unwrap(), 199_999);
/// ```
pub fn measure_depth(json: &[u8]) -> Result<usize, Error> {
    let start = skip_whitespace(json, 0);
    if start >= json.len() {
        return Ok(0);
    }
    let mut peak = 0usize;
    walk_depth(json, start, usize::MAX, &mut peak)?;
    Ok(peak)
}

/// Walk the value at `pos` and note its deepest level in `peak`. Keeps its own
/// list of open containers, so no document is too deep for it.
fn walk_depth(
    json: &[u8],
    mut pos: usize,
    max_depth: usize,
    peak: &mut usize,
) -> Result<(), Error> {
    let syntax = |pos, msg| Err(Error::InvalidJsonSyntax { pos, msg });
    let mut open = Nesting::default();
    // Whether the innermost open container is an object; the top of `open`.
    let mut in_object = false;
    loop {
        // A value starts here.
        pos = skip_whitespace(json, pos);
        let Some(&first) = json.get(pos) else {
            return syntax(pos, "Unexpected EOF");
        };
        if first == b'{' || first == b'[' {
            pos = skip_whitespace(json, pos + 1);
            // The closing bracket is two past the opening one in ASCII.
            if json.get(pos) == Some(&(first + 2)) {
                pos += 1;
            } else {
                in_object = first == b'{';
                open.push(in_object);
                // Every other value is no deeper than its container's first.
                if open.len > *peak {
                    if open.len > max_depth {
                        return Err(Error::LimitExceeded {
                            kind: "depth",
                            limit: max_depth,
                            found: open.len,
                        });
                    }
                    *peak = open.len;
                }
                if in_object {
                    pos = skip_key(json, pos)?;
                }
                continue;
            }
        } else {
            pos = skip_value(json, pos)?;
        }
        // Close every container this value completes.
        loop {
            if open.len == 0 {
                return Ok(());
            }
            pos = skip_whitespace(json, pos);
            let next = json.get(pos).copied();
            if next == Some(b',') {
                pos += 1;
                if in_object {
                    pos = skip_key(json, skip_whitespace(json, pos))?;
                }
                break;
            }
            if next != Some(if in_object { b'}' } else { b']' }) {
                return syntax(
                    pos,
                    match (next, in_object) {
                        (Some(_), true) => "Expected comma or '}'",
                        (Some(_), false) => "Expected comma or ']'",
                        (None, true) => "Unclosed object",
                        (None, false) => "Unclosed array",
                    },
                );
            }
            pos += 1;
            open.len -= 1;
            in_object = open.len > 0 && open.top_is_object();
        }
    }
}

/// Skip `"key" :` at `pos`.
#[inline]
fn skip_key(json: &[u8], pos: usize) -> Result<usize, Error> {
    let syntax = |pos, msg| Err(Error::InvalidJsonSyntax { pos, msg });
    match json.get(pos) {
        Some(b'"') => {}
        Some(_) => return syntax(pos, "Expected object key"),
        None => return syntax(pos, "Unclosed object"),
    }
    let colon = skip_whitespace(json, skip_string(json, pos)?);
    if json.get(colon) != Some(&b':') {
        return syntax(colon, "Expected colon");
    }
    Ok(colon + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_and_bytes() {
        assert_eq!(measure_depth(br#"{"a":1}"#).unwrap(), 1);
        assert_eq!(measure_depth(br#"[[[1]]]"#).unwrap(), 3);
        assert!(check_document(
            br#"[[[1]]]"#,
            &Limits {
                max_depth: 2,
                max_bytes: 100
            }
        )
        .is_err());
        assert!(check_document(
            br#"{"a":1}"#,
            &Limits {
                max_depth: 10,
                max_bytes: 3
            }
        )
        .is_err());
    }
}
