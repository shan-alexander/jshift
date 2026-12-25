//! When is jshift the right tool? One command:
//!
//! ```text
//! cargo bench --bench grid            # everything
//! cargo bench --bench grid -- read    # only sections whose name contains "read"
//! ```
//!
//! Prints Markdown tables: reading and editing fields at the start, middle and
//! end of ~1 KB, ~100 KB and ~5 MB documents, against `serde_json`, `gjson` and
//! `sonic-rs`, plus the time to merely read every byte (the floor). Each figure
//! is the median of several batches. Every contender's output is checked against
//! a `serde_json::Value` before it is timed.

use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

use jshift::{
    IndexedDocument, PathSegment, find_value, find_value_strict, mutate_value, mutate_value_strict,
    mutate_values, parse_path, validate_document,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use sonic_rs::JsonValueTrait;

const NAMES: [&str; 5] = ["t_start", "t_q1", "t_mid", "t_q3", "t_end"];

/// A root object with five numeric fields spread between four arrays of records.
fn document(target_bytes: usize) -> Vec<u8> {
    let mut out = String::from("{");
    let per_array = target_bytes / 4;
    let mut id = 0u32;
    for (n, name) in NAMES.iter().enumerate() {
        out.push_str(&format!("\"{name}\":{}", 100_000 + n));
        if n == 4 {
            break;
        }
        out.push_str(&format!(",\"block{n}\":["));
        let start = out.len();
        loop {
            out.push_str(&format!(
                "{{\"id\":{id},\"name\":\"user_{id}\",\"note\":\"said \\\"hi\\\" at {{noon}}\",\"tags\":[\"a\",\"b\"],\"score\":9.5,\"ok\":true}}"
            ));
            id += 1;
            if out.len() - start >= per_array {
                break;
            }
            out.push(',');
        }
        out.push_str("],");
    }
    out.push('}');
    out.into_bytes()
}

/// Median nanoseconds per call of `f`.
fn time(mut f: impl FnMut()) -> f64 {
    let mut reps = 1u32;
    loop {
        let t = Instant::now();
        for _ in 0..reps {
            f();
        }
        if t.elapsed().as_micros() >= 2_000 || reps >= 1 << 22 {
            break;
        }
        reps *= 2;
    }
    let mut samples: Vec<f64> = (0..15)
        .map(|_| {
            let t = Instant::now();
            for _ in 0..reps {
                f();
            }
            t.elapsed().as_nanos() as f64 / f64::from(reps)
        })
        .collect();
    samples.sort_by(f64::total_cmp);
    samples[samples.len() / 2]
}

fn human(ns: f64) -> String {
    if ns < 1_000.0 {
        format!("{ns:.0} ns")
    } else if ns < 1_000_000.0 {
        format!("{:.1} µs", ns / 1_000.0)
    } else {
        format!("{:.2} ms", ns / 1_000_000.0)
    }
}

fn row(name: &str, cells: &[f64]) {
    let cells: Vec<String> = cells.iter().map(|&n| human(n)).collect();
    println!("| {name} | {} |", cells.join(" | "));
}

fn header(title: &str, columns: &[&str]) {
    println!("\n#### {title}\n");
    println!("| | {} |", columns.join(" | "));
    println!("|---|{}", "---:|".repeat(columns.len()));
}

#[derive(Deserialize)]
struct Start {
    t_start: u64,
}
#[derive(Deserialize)]
struct Mid {
    t_mid: u64,
}
#[derive(Deserialize)]
struct End {
    t_end: u64,
}
#[derive(Deserialize, Serialize)]
struct Five {
    t_start: u64,
    t_q1: u64,
    t_mid: u64,
    t_q3: u64,
    t_end: u64,
}

fn number(raw: &[u8]) -> u64 {
    std::str::from_utf8(raw).unwrap().parse().unwrap()
}

fn serde_one(json: &[u8], at: usize) -> u64 {
    match at {
        0 => serde_json::from_slice::<Start>(json).unwrap().t_start,
        1 => serde_json::from_slice::<Mid>(json).unwrap().t_mid,
        _ => serde_json::from_slice::<End>(json).unwrap().t_end,
    }
}

const POSITIONS: [(&str, &str, u64); 3] = [
    ("start", "t_start", 100_000),
    ("middle", "t_mid", 100_002),
    ("end", "t_end", 100_004),
];

fn read_one(label: &str, json: &[u8]) {
    header(&format!("Read one field, {label}"), &["start", "middle", "end"]);
    let text = std::str::from_utf8(json).unwrap();
    let mut rows: [(&str, Vec<f64>); 7] = [
        ("jshift `find_value`", vec![]),
        ("jshift strict (`find_value_strict`)", vec![]),
        ("gjson `get`", vec![]),
        ("sonic-rs `get_unchecked`", vec![]),
        ("sonic-rs `get` (checked)", vec![]),
        ("serde_json, one-field struct", vec![]),
        ("serde_json `Value`", vec![]),
    ];
    for (at, &(_, key, want)) in POSITIONS.iter().enumerate() {
        let path = parse_path(key);
        let reads: [&dyn Fn() -> u64; 7] = [
            &|| number(find_value(black_box(json), &path).unwrap()),
            &|| number(find_value_strict(black_box(json), &path).unwrap()),
            &|| gjson::get(black_box(text), key).u64(),
            // SAFETY: the document is generated above and is valid JSON.
            &|| unsafe { sonic_rs::get_unchecked(black_box(text), &[key]) }
                .unwrap()
                .as_u64()
                .unwrap(),
            &|| sonic_rs::get(black_box(text), &[key]).unwrap().as_u64().unwrap(),
            &|| serde_one(black_box(json), at),
            &|| {
                let v: Value = serde_json::from_slice(black_box(json)).unwrap();
                v[key].as_u64().unwrap()
            },
        ];
        for (read, row) in reads.iter().zip(rows.iter_mut()) {
            assert_eq!(read(), want, "{}", row.0);
            row.1.push(time(|| {
                black_box(read());
            }));
        }
    }
    for (name, cells) in &rows {
        row(name, cells);
    }
}

/// Replace `keys` in `doc` through a map of borrowed `RawValue`s: what a careful
/// serde user does to avoid building the parts that do not change.
fn raw_map_edit(doc: &[u8], keys: &[&str], new: &RawValue) -> Vec<u8> {
    let mut map: BTreeMap<&str, &RawValue> = serde_json::from_slice(doc).unwrap();
    for &k in keys {
        *map.get_mut(k).unwrap() = new;
    }
    serde_json::to_vec(&map).unwrap()
}

fn value_edit(doc: &[u8], keys: &[&str], new: u64) -> Vec<u8> {
    let mut v: Value = serde_json::from_slice(doc).unwrap();
    for &k in keys {
        v[k] = new.into();
    }
    serde_json::to_vec(&v).unwrap()
}

fn expected(json: &[u8], keys: &[&str], new: u64) -> Value {
    let mut v: Value = serde_json::from_slice(json).unwrap();
    for &k in keys {
        v[k] = new.into();
    }
    v
}

fn same(got: &[u8], want: &Value) {
    assert!(&serde_json::from_slice::<Value>(got).unwrap() == want, "documents differ");
}

/// Time an in-place editor, alternating between two values so that every call
/// changes the buffer (and, for unequal lengths, moves the tail).
fn time_in_place(
    json: &[u8],
    paths: &[Vec<PathSegment<'_>>],
    keys: &[&str],
    values: [u64; 2],
    edit: impl Fn(&mut Vec<u8>, &[Vec<PathSegment<'_>>], &[u8]),
) -> f64 {
    let bytes = values.map(|v| v.to_string().into_bytes());
    let mut doc = Vec::with_capacity(json.len() + 1024);
    doc.extend_from_slice(json);
    for i in [0, 1] {
        edit(&mut doc, paths, &bytes[i]);
        same(&doc, &expected(json, keys, values[i]));
    }
    let mut turn = 0;
    time(|| {
        edit(black_box(&mut doc), paths, &bytes[turn]);
        turn ^= 1;
    })
}

fn edit_one(label: &str, json: &[u8], title: &str, values: [u64; 2]) {
    header(&format!("{title}, {label}"), &["start", "middle", "end"]);
    let mut rows: [(&str, Vec<f64>); 4] = [
        ("jshift `mutate_value`", vec![]),
        ("jshift strict (`mutate_value_strict`)", vec![]),
        ("serde_json, `RawValue` map", vec![]),
        ("serde_json `Value`", vec![]),
    ];
    for &(_, key, _) in &POSITIONS {
        let keys = [key];
        let paths = [parse_path(key)];
        rows[0].1.push(time_in_place(json, &paths, &keys, values, |d, p, v| {
            mutate_value(d, &p[0], v).unwrap();
        }));
        rows[1].1.push(time_in_place(json, &paths, &keys, values, |d, p, v| {
            mutate_value_strict(d, &p[0], v).unwrap();
        }));
        let new = values[0].to_string();
        let raw: &RawValue = serde_json::from_str(&new).unwrap();
        let want = expected(json, &keys, values[0]);
        same(&raw_map_edit(json, &keys, raw), &want);
        rows[2].1.push(time(|| {
            black_box(raw_map_edit(black_box(json), &keys, raw));
        }));
        same(&value_edit(json, &keys, values[0]), &want);
        rows[3].1.push(time(|| {
            black_box(value_edit(black_box(json), &keys, values[0]));
        }));
    }
    for (name, cells) in &rows {
        row(name, cells);
    }
}

fn several(docs: &[(&str, Vec<u8>)]) {
    let columns: Vec<&str> = docs.iter().map(|d| d.0).collect();
    let paths: Vec<_> = NAMES.iter().map(|k| parse_path(k)).collect();
    let want: u64 = (100_000..100_005).sum();

    header("Read five fields spread through one document", &columns);
    let mut rows: [(&str, Vec<f64>); 6] = [
        ("jshift, five `find_value` calls", vec![]),
        ("jshift `IndexedDocument`, index root then look up", vec![]),
        ("gjson, five `get` calls", vec![]),
        ("sonic-rs, five `get_unchecked` calls", vec![]),
        ("serde_json, five-field struct", vec![]),
        ("serde_json `Value`", vec![]),
    ];
    for (_, json) in docs {
        let text = std::str::from_utf8(json).unwrap();
        let reads: [&dyn Fn() -> u64; 6] = [
            &|| {
                paths
                    .iter()
                    .map(|p| number(find_value(black_box(json), p).unwrap()))
                    .sum()
            },
            &|| {
                let mut index = IndexedDocument::build(black_box(json), &[]).unwrap();
                index.index_object(&[]).unwrap();
                paths.iter().map(|p| number(index.find(p).unwrap())).sum()
            },
            &|| NAMES.iter().map(|k| gjson::get(black_box(text), k).u64()).sum(),
            &|| {
                NAMES
                    .iter()
                    // SAFETY: the document is generated above and is valid JSON.
                    .map(|k| unsafe { sonic_rs::get_unchecked(black_box(text), &[*k]) })
                    .map(|v| v.unwrap().as_u64().unwrap())
                    .sum()
            },
            &|| {
                let f: Five = serde_json::from_slice(black_box(json)).unwrap();
                f.t_start + f.t_q1 + f.t_mid + f.t_q3 + f.t_end
            },
            &|| {
                let v: Value = serde_json::from_slice(black_box(json)).unwrap();
                NAMES.iter().map(|k| v[*k].as_u64().unwrap()).sum()
            },
        ];
        for (read, row) in reads.iter().zip(rows.iter_mut()) {
            assert_eq!(read(), want, "{}", row.0);
            row.1.push(time(|| {
                black_box(read());
            }));
        }
    }
    for (name, cells) in &rows {
        row(name, cells);
    }

    header("Edit five fields in one document (new lengths)", &columns);
    let mut rows: [(&str, Vec<f64>); 4] = [
        ("jshift, five `mutate_value` calls", vec![]),
        ("jshift, one `mutate_values` call", vec![]),
        ("serde_json, `RawValue` map", vec![]),
        ("serde_json `Value`", vec![]),
    ];
    for (_, json) in docs {
        let values = [7_777_777_777, 3];
        rows[0].1.push(time_in_place(json, &paths, &NAMES, values, |d, p, v| {
            for path in p {
                mutate_value(d, path, v).unwrap();
            }
        }));
        rows[1].1.push(time_in_place(json, &paths, &NAMES, values, |d, p, v| {
            let edits: [(&[PathSegment], &[u8]); 5] =
                std::array::from_fn(|i| (p[i].as_slice(), v));
            mutate_values(d, &edits).unwrap();
        }));
        let new = values[0].to_string();
        let raw: &RawValue = serde_json::from_str(&new).unwrap();
        let want = expected(json, &NAMES, values[0]);
        same(&raw_map_edit(json, &NAMES, raw), &want);
        rows[2].1.push(time(|| {
            black_box(raw_map_edit(black_box(json), &NAMES, raw));
        }));
        same(&value_edit(json, &NAMES, values[0]), &want);
        rows[3].1.push(time(|| {
            black_box(value_edit(black_box(json), &NAMES, values[0]));
        }));
    }
    for (name, cells) in &rows {
        row(name, cells);
    }
}

fn floor(docs: &[(&str, Vec<u8>)]) {
    let columns: Vec<&str> = docs.iter().map(|d| d.0).collect();
    header("Floor: one pass over every byte", &columns);
    let sum: Vec<f64> = docs
        .iter()
        .map(|(_, d)| {
            time(|| {
                black_box(black_box(d).iter().map(|&b| u64::from(b)).sum::<u64>());
            })
        })
        .collect();
    row("sum of bytes", &sum);
    let search: Vec<f64> = docs
        .iter()
        .map(|(_, d)| {
            time(|| {
                black_box(memchr::memchr(0x01, black_box(d)));
            })
        })
        .collect();
    row("`memchr` for an absent byte", &search);
    let valid: Vec<f64> = docs
        .iter()
        .map(|(_, d)| {
            time(|| {
                validate_document(black_box(d), &jshift::Limits::default()).unwrap();
            })
        })
        .collect();
    row("jshift `validate_document`", &valid);
}

fn output(cmd: &str, args: &[&str]) -> String {
    std::process::Command::new(cmd)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn load() -> String {
    std::fs::read_to_string("/proc/loadavg")
        .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
        .unwrap_or_else(|_| "unknown".into())
}

fn main() {
    // `cargo bench` passes `--bench`; the first other argument filters sections.
    let filter = std::env::args()
        .skip(1)
        .find(|a| !a.starts_with('-'))
        .unwrap_or_default();
    let cpu = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("model name"))
                .and_then(|l| l.split_once(": ").map(|p| p.1.to_string()))
        })
        .unwrap_or_else(|| "unknown CPU".into());
    let cores = std::thread::available_parallelism().map_or(0, |n| n.get());
    println!("date: {}", output("date", &["+%Y-%m-%d %H:%M %Z"]));
    println!("machine: {cpu}, {cores} threads; {}", output("rustc", &["-V"]));
    println!("load average at start: {}", load());
    let docs: Vec<(&str, Vec<u8>)> = vec![
        ("1 KB", document(700)),
        ("100 KB", document(100_000)),
        ("5 MB", document(5_500_000)),
    ];
    for (label, d) in &docs {
        println!("{label} document: {} bytes", d.len());
    }
    let wants = |section: &str| filter.is_empty() || section.contains(&filter);
    if wants("floor") {
        floor(&docs);
    }
    for (label, json) in &docs {
        if wants("read") {
            read_one(label, json);
        }
        if wants("edit-same") {
            edit_one(label, json, "Edit one value, same length", [654_321, 123_456]);
        }
        if wants("edit-resize") {
            edit_one(label, json, "Edit one value, different length", [7_777_777_777, 3]);
        }
    }
    if wants("several") {
        several(&docs);
    }
    println!("\nload average at end: {}", load());
}
