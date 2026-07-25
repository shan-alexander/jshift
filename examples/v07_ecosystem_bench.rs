//! v0.7 ecosystem + enums vs serde_json.
//!
//! ```sh
//! cargo run --release --example v07_ecosystem_bench --features "derive,serde"
//! ```
//!
//! Fairness notes:
//! - **Unit / object enums**: jshift external-tag scanners vs `serde_json` derive.
//! - **Sparse card via AsJshiftView**: path decode through RawValue bridge vs full
//!   `serde` struct (and vs full `Value`) on a fat object.
//! - **Schema emit**: closed card / enum encode vs `serde_json::to_vec`.
//! - Axum extractors are I/O-bound; not micro-benched here (see unit tests).

use std::time::Instant;

use jshift::{
    read_external, read_external_object, read_external_unit, write_external_object,
    write_external_unit, AsJshiftView, FromJsonSlice, JsonView, ObjectBuilder, ToJsonBytes,
};

const WARMUP: usize = 5;

fn mean_ns(iters: usize, mut body: impl FnMut()) -> f64 {
    for _ in 0..WARMUP {
        body();
    }
    let t0 = Instant::now();
    for _ in 0..iters {
        body();
    }
    t0.elapsed().as_secs_f64() * 1e9 / iters as f64
}

fn fmt_time(ns: f64) -> String {
    if ns < 1_000.0 {
        format!("{ns:.0} ns")
    } else if ns < 1_000_000.0 {
        format!("{:.1} µs", ns / 1_000.0)
    } else {
        format!("{:.2} ms", ns / 1_000_000.0)
    }
}

fn ratio(serde_ns: f64, j_ns: f64) -> String {
    if j_ns <= 0.0 {
        "∞".into()
    } else {
        format!("{:.1}×", serde_ns / j_ns)
    }
}

fn row(name: &str, j: f64, s: f64) {
    println!(
        "  {:<48}  jshift {:>12}   serde {:>12}   serde/jshift {:>8}",
        name,
        fmt_time(j),
        fmt_time(s),
        ratio(s, j)
    );
}

// ── jshift types ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, JsonView)]
enum Status {
    Ready,
    #[json(rename = "in_progress")]
    Running,
    Done,
}

#[derive(Debug, Clone, PartialEq, JsonView)]
enum Event {
    Click {
        #[json(path = "x")]
        x: u64,
        #[json(path = "y")]
        y: u64,
    },
    Id(u64),
    Note(String),
}

#[derive(Debug, Clone, PartialEq, JsonView)]
struct SparseCard {
    #[json(path = "id")]
    id: u64,
    #[json(path = "title")]
    title: String,
}

// ── serde mirrors ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
enum SerStatus {
    Ready,
    #[serde(rename = "in_progress")]
    Running,
    Done,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
enum SerEvent {
    Click { x: u64, y: u64 },
    Id(u64),
    Note(String),
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
struct SerSparseCard {
    id: u64,
    title: String,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
struct SerFatCard {
    id: u64,
    title: String,
    description: String,
    tags: Vec<String>,
    meta: SerMeta,
    noise: bool,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
struct SerMeta {
    rank: u64,
    sku: String,
}

fn fat_object(i: u64) -> Vec<u8> {
    ObjectBuilder::with_capacity(256)
        .field("id", &i)
        .field("title", &format!("item_{i}"))
        .field("description", &"x".repeat(64))
        .array_field("tags", |a| {
            a.item("a").item("b").item("c").item("d").item("e")
        })
        .object_field("meta", |m| {
            m.field("rank", &(i % 100)).field("sku", &format!("SKU{i}"))
        })
        .field("noise", &true)
        .finish()
}

fn main() {
    println!("jshift v0.7 ecosystem + enums vs serde_json\n");

    // ── Unit enum ───────────────────────────────────────────────────────────
    let unit_json = br#""in_progress""#;
    let unit_str = std::str::from_utf8(unit_json).unwrap();
    let j = mean_ns(200_000, || {
        let _ = Status::read_from(unit_json).unwrap();
    });
    let s = mean_ns(200_000, || {
        let _ = serde_json::from_slice::<SerStatus>(unit_json).unwrap();
    });
    row("unit enum decode (\"in_progress\")", j, s);

    let j = mean_ns(200_000, || {
        let _ = read_external_unit(unit_json, |n| match n {
            "Ready" => Some(0u8),
            "in_progress" => Some(1),
            "Done" => Some(2),
            _ => None,
        })
        .unwrap();
    });
    row("unit enum free-fn decode", j, s);

    let status = Status::Running;
    let ser_status = SerStatus::Running;
    let j = mean_ns(200_000, || {
        let _ = status.to_schema_bytes().unwrap();
    });
    let s = mean_ns(200_000, || {
        let _ = serde_json::to_vec(&ser_status).unwrap();
    });
    row("unit enum encode", j, s);

    // ── Object / newtype enum ───────────────────────────────────────────────
    let click_json = br#"{"Click":{"x":12,"y":34,"noise":true}}"#;
    let j = mean_ns(100_000, || {
        let _ = Event::read_from(click_json).unwrap();
    });
    let s = mean_ns(100_000, || {
        let _ = serde_json::from_slice::<SerEvent>(click_json).unwrap();
    });
    row("struct-variant enum decode (+noise)", j, s);

    let id_json = br#"{"Id":42}"#;
    let j = mean_ns(200_000, || {
        let _ = Event::read_from(id_json).unwrap();
    });
    let s = mean_ns(200_000, || {
        let _ = serde_json::from_slice::<SerEvent>(id_json).unwrap();
    });
    row("newtype enum decode {\"Id\":42}", j, s);

    let j = mean_ns(200_000, || {
        let _ = read_external_object(id_json, |name, payload| match name {
            "Id" => Ok(u64::from_json_slice(payload).unwrap()),
            _ => Err(jshift::Error::PathNotFound),
        })
        .unwrap();
    });
    row("newtype free-fn decode", j, s);

    let ev = Event::Click { x: 12, y: 34 };
    let ser_ev = SerEvent::Click { x: 12, y: 34 };
    let j = mean_ns(100_000, || {
        let _ = ev.to_schema_bytes().unwrap();
    });
    let s = mean_ns(100_000, || {
        let _ = serde_json::to_vec(&ser_ev).unwrap();
    });
    row("struct-variant enum encode", j, s);

    // mixed unit|object
    let mixed_u = br#""None""#;
    let mixed_o = br#"{"Value":9}"#;
    let j = mean_ns(100_000, || {
        let _ = read_external(
            mixed_u,
            |n| if n == "None" { Some(0u8) } else { None },
            |_, _| Ok(1u8),
        )
        .unwrap();
        let _ = read_external(
            mixed_o,
            |_| None,
            |name, payload| {
                if name == "Value" {
                    Ok(u64::from_json_slice(payload).unwrap() as u8)
                } else {
                    Err(jshift::Error::PathNotFound)
                }
            },
        )
        .unwrap();
    });
    // serde mixed would need an enum; approximate with two separate deserializes of same shapes
    let s = mean_ns(100_000, || {
        let _: SerStatus = serde_json::from_slice(br#""Ready""#).unwrap();
        let _: SerEvent = serde_json::from_slice(br#"{"Id":9}"#).unwrap();
    });
    row("mixed unit|object dispatch (pair)", j, s);

    // ── Sparse card on fat object ───────────────────────────────────────────
    let fat = fat_object(7);
    let j = mean_ns(50_000, || {
        let _ = SparseCard::read_from(&fat).unwrap();
    });
    let s_sparse = mean_ns(50_000, || {
        let _ = serde_json::from_slice::<SerSparseCard>(&fat).unwrap();
    });
    let s_fat = mean_ns(50_000, || {
        let _ = serde_json::from_slice::<SerFatCard>(&fat).unwrap();
    });
    let s_value = mean_ns(50_000, || {
        let v: serde_json::Value = serde_json::from_slice(&fat).unwrap();
        let _ = (v["id"].as_u64().unwrap(), v["title"].as_str().unwrap());
    });
    row("sparse Card on fat obj (id+title)", j, s_sparse);
    row("  …vs full SerFatCard deserialize", j, s_fat);
    row("  …vs Value + index", j, s_value);

    // AsJshiftView (serde bridge) — pays RawValue box then jshift paths
    let fat_str = std::str::from_utf8(&fat).unwrap();
    let j_bridge = mean_ns(50_000, || {
        let v: AsJshiftView<SparseCard> = serde_json::from_str(fat_str).unwrap();
        let _ = v.id;
    });
    row("AsJshiftView sparse via from_str", j_bridge, s_sparse);

    let card = SparseCard {
        id: 7,
        title: "item_7".into(),
    };
    let ser_card = SerSparseCard {
        id: 7,
        title: "item_7".into(),
    };
    let j = mean_ns(100_000, || {
        let _ = card.to_schema_bytes().unwrap();
    });
    let s = mean_ns(100_000, || {
        let _ = serde_json::to_vec(&ser_card).unwrap();
    });
    row("schema emit SparseCard (2 fields)", j, s);

    let j = mean_ns(100_000, || {
        let owned = AsJshiftView(SparseCard {
            id: card.id,
            title: card.title.clone(),
        });
        let _ = serde_json::to_vec(&owned).unwrap();
    });
    let s = mean_ns(100_000, || {
        let _ = serde_json::to_vec(&ser_card).unwrap();
    });
    row("AsJshiftView serialize SparseCard", j, s);

    // ── Micro: write helpers ────────────────────────────────────────────────
    let j = mean_ns(500_000, || {
        let mut out = Vec::with_capacity(16);
        write_external_unit(&mut out, "Ready");
        std::hint::black_box(out);
    });
    let s = mean_ns(500_000, || {
        let _ = serde_json::to_vec(&SerStatus::Ready).unwrap();
    });
    row("write_external_unit vs serde unit", j, s);

    let j = mean_ns(200_000, || {
        let mut out = Vec::with_capacity(32);
        write_external_object(&mut out, "Id", &42u64.to_json_bytes());
        std::hint::black_box(out);
    });
    let s = mean_ns(200_000, || {
        let _ = serde_json::to_vec(&SerEvent::Id(42)).unwrap();
    });
    row("write_external_object vs serde newtype", j, s);

    println!("\nNotes:");
    println!("  • External unit/object tags are thin scanners; serde is already strong on tiny enums.");
    println!("  • jshift wins when the document is fat and you only need a sparse view or open mutate.");
    println!("  • AsJshiftView adds a RawValue boundary cost — use native JsonView when you control the stack.");
    println!("  • Axum JshiftJson ≈ body buffer + read_from (same as sparse decode once bytes are in RAM).");
    let _ = unit_str;
}
