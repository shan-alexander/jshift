//! Block-at-a-time container skipping in safe Rust.
//!
//! The byte-by-byte scanner in [`crate::scan`] stops at every quote, backslash
//! and bracket. This one classifies 64 bytes at once into bit masks (one bit
//! per byte), works out which bytes are inside strings, and usually only has to
//! count brackets. The compiler vectorises the classification loop; there are
//! no intrinsics, no `unsafe` and no target-specific code.
//!
//! It only answers "where does this container end". Anything it cannot close is
//! left to the scalar scanner, which produces the error.

const BLOCK: usize = 64;
const LOW_BITS: u64 = u64::from_le_bytes([1; 8]);
/// Multiplying by this moves bit 0 of byte `j` to bit `56 + j`.
const GATHER: u64 = 0x0102_0408_1020_4080;

#[derive(Clone, Copy)]
struct Masks {
    quote: u64,
    backslash: u64,
    open: u64,
    close: u64,
}

#[inline(always)]
fn classify(block: &[u8; BLOCK]) -> Masks {
    let mut class = [0u8; BLOCK];
    for (out, &c) in class.iter_mut().zip(block) {
        // `[` and `{` differ only in bit 5, as do `]` and `}`.
        let folded = c | 0x20;
        *out = u8::from(c == b'"')
            | (u8::from(c == b'\\') << 1)
            | (u8::from(folded == b'{') << 2)
            | (u8::from(folded == b'}') << 3);
    }
    let mut m = Masks {
        quote: 0,
        backslash: 0,
        open: 0,
        close: 0,
    };
    for (i, word) in class.chunks_exact(8).enumerate() {
        let w = u64::from_le_bytes(word.try_into().unwrap_or_default());
        let gather = |bit: u32| (((w >> bit) & LOW_BITS).wrapping_mul(GATHER) >> 56) << (8 * i);
        m.quote |= gather(0);
        m.backslash |= gather(1);
        m.open |= gather(2);
        m.close |= gather(3);
    }
    m
}

/// Bit `i` of the result is the parity of bits `0..=i` of `x`.
#[inline(always)]
fn prefix_xor(mut x: u64) -> u64 {
    x ^= x << 1;
    x ^= x << 2;
    x ^= x << 4;
    x ^= x << 8;
    x ^= x << 16;
    x ^= x << 32;
    x
}

/// Find the end (exclusive) of a container, given a position `from` that is
/// inside it, outside any string and not escaped, and the nesting `depth` there.
///
/// Like the scalar scanner, a backslash escapes the next byte wherever it is,
/// and `{}` and `[]` are not told apart. Returns `None` if the input ends first.
pub(crate) fn close_from(json: &[u8], from: usize, mut depth: usize) -> Option<usize> {
    let mut at = from;
    // All ones while the previous block ended inside a string.
    let mut in_string = 0u64;
    // Set when the previous block ended with an unescaped backslash.
    let mut carry = 0u64;
    let mut tail = [0u8; BLOCK];
    while at < json.len() {
        let block: &[u8; BLOCK] = match json[at..].first_chunk() {
            Some(block) => block,
            None => {
                let rest = &json[at..];
                tail[..rest.len()].copy_from_slice(rest);
                &tail
            }
        };
        let mut m = classify(block);

        if m.backslash | carry != 0 {
            let mut escaped = carry;
            carry = 0;
            let mut pending = m.backslash & !escaped;
            while pending != 0 {
                let slash = pending & pending.wrapping_neg();
                let next = slash << 1;
                escaped |= next;
                carry |= slash >> 63;
                pending &= !(slash | next);
            }
            m.quote &= !escaped;
            m.open &= !escaped;
            m.close &= !escaped;
        }

        let strings = prefix_xor(m.quote) ^ in_string;
        in_string = (strings >> 63).wrapping_neg();
        let open = m.open & !strings;
        let close = m.close & !strings;

        let closing = close.count_ones() as usize;
        if closing < depth {
            // The container cannot end in this block.
            depth = depth + open.count_ones() as usize - closing;
        } else {
            let mut brackets = open | close;
            while brackets != 0 {
                let bit = brackets.trailing_zeros();
                if (open >> bit) & 1 == 1 {
                    depth += 1;
                } else {
                    depth -= 1;
                    if depth == 0 {
                        return Some(at + bit as usize + 1);
                    }
                }
                brackets &= brackets - 1;
            }
        }
        at += BLOCK;
    }
    None
}
