//! Comparing object keys as JSON decodes them, without allocating.
//!
//! Paths match on-wire key bytes, so `"a"` and `"\u0061"` are different keys to
//! the path scanner but the same key to a JSON parser. These helpers decode
//! escapes on the fly, one character at a time, into a four byte stack buffer.

/// Decodes the content of a JSON string (the bytes between the quotes).
///
/// Anything that is not a well formed escape is passed through unchanged.
pub(crate) struct Decoded<'a> {
    src: &'a [u8],
    buf: [u8; 4],
    at: u8,
    len: u8,
}

impl<'a> Decoded<'a> {
    pub(crate) fn new(src: &'a [u8]) -> Self {
        Self {
            src,
            buf: [0; 4],
            at: 0,
            len: 0,
        }
    }
}

/// Value of four hex digits at the start of `b`.
pub(crate) fn hex4(b: &[u8]) -> Option<u32> {
    let digits = b.get(..4)?;
    let mut v = 0u32;
    for &d in digits {
        v = v * 16 + (d as char).to_digit(16)?;
    }
    Some(v)
}

/// Decode the escape at the start of `src` (which begins with a backslash).
/// Returns the character and the number of bytes consumed.
fn escape(src: &[u8]) -> Option<(char, usize)> {
    let c = match *src.get(1)? {
        b'"' => '"',
        b'\\' => '\\',
        b'/' => '/',
        b'b' => '\u{8}',
        b'f' => '\u{c}',
        b'n' => '\n',
        b'r' => '\r',
        b't' => '\t',
        b'u' => {
            let hi = hex4(&src[2..])?;
            if (0xD800..0xDC00).contains(&hi) {
                if src.get(6..8)? != b"\\u" {
                    return None;
                }
                let lo = hex4(&src[8..])?;
                if !(0xDC00..0xE000).contains(&lo) {
                    return None;
                }
                let cp = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
                return Some((char::from_u32(cp)?, 12));
            }
            return Some((char::from_u32(hi)?, 6));
        }
        _ => return None,
    };
    Some((c, 2))
}

impl Iterator for Decoded<'_> {
    type Item = u8;

    fn next(&mut self) -> Option<u8> {
        if self.at < self.len {
            let b = self.buf[self.at as usize];
            self.at += 1;
            return Some(b);
        }
        let (&first, rest) = self.src.split_first()?;
        if first == b'\\' {
            if let Some((c, used)) = escape(self.src) {
                self.src = &self.src[used..];
                self.len = c.encode_utf8(&mut self.buf).len() as u8;
                self.at = 1;
                return Some(self.buf[0]);
            }
        }
        self.src = rest;
        Some(first)
    }
}

/// Whether an on-wire key that did **not** match `literal` byte for byte names it
/// once its escapes are decoded. Cheap to reject: every escape is longer than
/// what it stands for.
#[inline]
pub(crate) fn escaped_key_is(wire: &[u8], literal: &[u8]) -> bool {
    wire.len() > literal.len()
        && memchr::memchr(b'\\', wire).is_some()
        && literal != crate::path::MALFORMED_PATH.as_bytes()
        && key_is(wire, literal)
}

/// Whether two on-wire key spellings name the same key.
pub(crate) fn same_key(a: &[u8], b: &[u8]) -> bool {
    a == b || Decoded::new(a).eq(Decoded::new(b))
}

/// Whether the on-wire key `wire` decodes to exactly the bytes of `literal`.
pub(crate) fn key_is(wire: &[u8], literal: &[u8]) -> bool {
    Decoded::new(wire).eq(literal.iter().copied())
}
