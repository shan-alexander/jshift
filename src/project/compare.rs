//! Comparing JSON values by what they mean, not by how they are written.
//!
//! JMESPath works on values: `"caf\u00e9"` and `"café"` are the same string, `1` and
//! `1.0` the same number. The projection code holds spans of JSON text, so every
//! comparison, sort and search goes through here.
//!
//! A malformed escape stands for itself, as in [`crate::key_eq`]. If an object
//! repeats a key, the first one counts, as in the rest of the crate.

use std::borrow::Cow;
use std::cmp::Ordering;

use crate::key_eq::Decoded;
use crate::scan::{skip_string, skip_whitespace};
use crate::strict::is_number;

/// From here on (2^53), `f64` no longer holds every integer.
const EXACT_LIMIT: f64 = 9_007_199_254_740_992.0;

/// The content of a JSON string (without its quotes) as UTF-8 text.
pub(super) fn text(content: &[u8]) -> Cow<'_, [u8]> {
    if memchr::memchr(b'\\', content).is_none() {
        Cow::Borrowed(content)
    } else {
        Cow::Owned(Decoded::new(content).collect())
    }
}

/// The bytes between the quotes, if `v` is a string.
pub(super) fn string_content(v: &[u8]) -> Option<&[u8]> {
    v.strip_prefix(b"\"")?.strip_suffix(b"\"")
}

/// Read a JSON number. One too large for `f64` compares as infinity.
pub(super) fn parse_f64(v: &[u8]) -> Option<f64> {
    if !is_number(v) {
        return None;
    }
    std::str::from_utf8(v).ok()?.parse().ok()
}

fn is_integer(number: &[u8]) -> bool {
    !number.iter().any(|b| matches!(b, b'.' | b'e' | b'E'))
}

/// The digits of a number past [`EXACT_LIMIT`]: as written if it is an integer, else
/// those of its `f64`. One rule for both keeps the order below consistent.
fn exact_digits(n: f64, wire: &[u8]) -> Cow<'_, [u8]> {
    if is_integer(wire) {
        Cow::Borrowed(wire)
    } else {
        Cow::Owned(format!("{n:.0}").into_bytes())
    }
}

/// Order of two integers of any size, from their digits.
fn cmp_integers(a: &[u8], b: &[u8]) -> Ordering {
    match (a.strip_prefix(b"-"), b.strip_prefix(b"-")) {
        (Some(a), Some(b)) => (b.len(), b).cmp(&(a.len(), a)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => (a.len(), a).cmp(&(b.len(), b)),
    }
}

/// A value that can be ordered: JMESPath orders numbers and strings only.
pub(super) enum SortKey<'a> {
    /// The value, and the digits it was read from.
    Number(f64, &'a [u8]),
    /// Decoded text. UTF-8 bytes sort in code point order.
    Text(Cow<'a, [u8]>),
}

impl<'a> SortKey<'a> {
    /// `None` for anything but a number or a string. `v` has no outer whitespace.
    pub(super) fn new(v: &'a [u8]) -> Option<Self> {
        match string_content(v) {
            Some(content) => Some(Self::Text(text(content))),
            None => parse_f64(v).map(|n| Self::Number(n, v)),
        }
    }

    /// `None` when one is a number and the other a string.
    pub(super) fn compare(&self, other: &Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Number(a, wire_a), Self::Number(b, wire_b)) => {
                let order = a.partial_cmp(b)?;
                // Neighbouring large integers round to the same f64.
                if order == Ordering::Equal && a.abs() >= EXACT_LIMIT {
                    return Some(cmp_integers(
                        &exact_digits(*a, wire_a),
                        &exact_digits(*b, wire_b),
                    ));
                }
                Some(order)
            }
            (Self::Text(a), Self::Text(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }

    /// The digits of an integer that `f64` may not hold exactly.
    pub(super) fn large_integer(&self) -> Option<&'a [u8]> {
        match self {
            Self::Number(n, wire) if n.abs() >= EXACT_LIMIT && is_integer(wire) => Some(wire),
            _ => None,
        }
    }
}

/// A spelling that is the same for equal strings and for equal numbers, to
/// group by. Other values are returned as written.
pub(super) fn group_key(v: &[u8]) -> Vec<u8> {
    match SortKey::new(v) {
        // The leading quote keeps text apart from numbers.
        Some(SortKey::Text(t)) => [b"\"", &*t].concat(),
        Some(SortKey::Number(n, wire)) if n.abs() >= EXACT_LIMIT => {
            exact_digits(n, wire).into_owned()
        }
        // Adding zero turns -0 into 0.
        Some(SortKey::Number(n, _)) => (n + 0.0).to_string().into_bytes(),
        _ => v.to_vec(),
    }
}

/// Whether two values other than arrays and objects are equal.
fn scalars_equal(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return true;
    }
    match (string_content(a), string_content(b)) {
        (Some(a), Some(b)) => {
            (memchr::memchr(b'\\', a).is_some() || memchr::memchr(b'\\', b).is_some())
                && Decoded::new(a).eq(Decoded::new(b))
        }
        (None, None) => match (SortKey::new(a), SortKey::new(b)) {
            (Some(a), Some(b)) => a.compare(&b) == Some(Ordering::Equal),
            _ => false,
        },
        _ => false,
    }
}

fn is_container(v: &[u8]) -> bool {
    matches!(v.first(), Some(b'[' | b'{'))
}

/// Whether two JSON values without outer whitespace are equal. Arrays are equal
/// element by element, objects whatever the order of their keys.
///
/// Reads each value once and does not recurse, so depth costs no stack.
pub(super) fn json_equal(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return true;
    }
    if !is_container(a) || !is_container(b) {
        return !is_container(a) && !is_container(b) && scalars_equal(a, b);
    }
    if a[0] != b[0] {
        return false;
    }
    match (Tree::read(a), Tree::read(b)) {
        (Some(a), Some(b)) => trees_equal(&a, &b),
        _ => false,
    }
}

/// Every value and object key of a document, in document order.
struct Tree<'a> {
    json: &'a [u8],
    nodes: Vec<Node>,
}

struct Node {
    start: usize,
    end: usize,
    /// Index of the first node that is not inside this one.
    next: usize,
}

impl<'a> Tree<'a> {
    /// `None` if brackets do not match up or an object is not made of pairs.
    fn read(json: &'a [u8]) -> Option<Self> {
        let mut nodes: Vec<Node> = Vec::new();
        // Open containers, and how many values each has directly inside.
        let mut open: Vec<(usize, usize)> = Vec::new();
        let mut at = 0;
        loop {
            at = skip_whitespace(json, at);
            let start = at;
            let byte = *json.get(at)?;
            match byte {
                b',' | b':' => {
                    at += 1;
                    continue;
                }
                b']' | b'}' => {
                    at += 1;
                    let (node, inside) = open.pop()?;
                    let opened_by = json[nodes[node].start];
                    // The closing bracket is two after the opening one in ASCII.
                    if opened_by + 2 != byte || (byte == b'}' && inside % 2 != 0) {
                        return None;
                    }
                    nodes[node].end = at;
                    nodes[node].next = nodes.len();
                    if open.is_empty() {
                        return Some(Self { json, nodes });
                    }
                    continue;
                }
                b'"' => at = skip_string(json, at).ok()?,
                b'[' | b'{' => at += 1,
                _ => {
                    while at < json.len()
                        && !matches!(
                            json[at],
                            b',' | b':' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r'
                        )
                    {
                        at += 1;
                    }
                }
            }
            if let Some((node, inside)) = open.last_mut() {
                let is_key = json[nodes[*node].start] == b'{' && *inside % 2 == 0;
                if is_key && byte != b'"' {
                    return None;
                }
                *inside += 1;
            }
            let node = nodes.len();
            nodes.push(Node {
                start,
                end: at,
                next: node + 1,
            });
            if matches!(byte, b'[' | b'{') {
                open.push((node, 0));
            }
        }
    }

    fn value(&self, node: usize) -> &'a [u8] {
        &self.json[self.nodes[node].start..self.nodes[node].end]
    }

    /// The nodes directly inside `node`.
    fn inside(&self, node: usize) -> impl Iterator<Item = usize> + '_ {
        let end = self.nodes[node].next;
        std::iter::successors(Some(node + 1), |&at| self.nodes.get(at).map(|n| n.next))
            .take_while(move |&at| at < end)
    }

    /// Fills `out` with an object's keys and value nodes, sorted by key.
    fn members(&self, object: usize, out: &mut Vec<(Cow<'a, [u8]>, usize)>) {
        out.clear();
        let mut inside = self.inside(object);
        while let (Some(key), Some(value)) = (inside.next(), inside.next()) {
            let key = self.value(key);
            out.push((text(string_content(key).unwrap_or(key)), value));
        }
        // Stable, so the first of several equal keys stays in front and is kept.
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out.dedup_by(|later, first| later.0 == first.0);
    }
}

fn trees_equal(a: &Tree<'_>, b: &Tree<'_>) -> bool {
    // Pairs of containers of the same kind that are still to be compared.
    let mut todo = vec![(0, 0)];
    let (mut members_a, mut members_b) = (Vec::new(), Vec::new());
    while let Some((in_a, in_b)) = todo.pop() {
        let mut same = |x: usize, y: usize| {
            let (va, vb) = (a.value(x), b.value(y));
            if is_container(va) && is_container(vb) {
                todo.push((x, y));
                va[0] == vb[0]
            } else {
                scalars_equal(va, vb)
            }
        };
        if a.value(in_a)[0] == b'[' {
            let (mut xs, mut ys) = (a.inside(in_a), b.inside(in_b));
            loop {
                match (xs.next(), ys.next()) {
                    (None, None) => break,
                    (Some(x), Some(y)) if same(x, y) => {}
                    _ => return false,
                }
            }
        } else {
            a.members(in_a, &mut members_a);
            b.members(in_b, &mut members_b);
            if members_a.len() != members_b.len()
                || !members_a
                    .iter()
                    .zip(&members_b)
                    .all(|(x, y)| x.0 == y.0 && same(x.1, y.1))
            {
                return false;
            }
        }
    }
    true
}
