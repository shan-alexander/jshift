//! Flatten vs serde on a **~50 MiB** single-object document.
//!
//! ```sh
//! cargo run --release --example flatten_50mb_bench --features "derive,serde"
//! # optional: JSHIFT_FLATTEN_50MB=/path/to/file.json
//! # force regen:  JSHIFT_FLATTEN_50MB_REGEN=1
//! ```
//!
//! Fixture shape (schema keys **first**, then bulk noise — realistic “card fields
//! then payload”):
//!
//! ```json
//! {"id":7,"created_at":"...","source":"api","n0":"<~1KiB>","n1":..., ...}
//! ```
//!
//! Same workloads as `flatten_bench`, scaled for multi‑MB cost (fewer iters).

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use jshift::JsonView;

const TARGET_BYTES: usize = 50 * 1024 * 1024;
const CHUNK_FILL: usize = 1024; // per noise string
const WARMUP: usize = 2;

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
    } else if ns < 1_000_000_000.0 {
        format!("{:.2} ms", ns / 1_000_000.0)
    } else {
        format!("{:.2} s", ns / 1_000_000_000.0)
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
        "  {:<52}  jshift {:>12}   serde {:>12}   serde/jshift {:>8}",
        name,
        fmt_time(j),
        fmt_time(s),
        ratio(s, j)
    );
}

#[derive(Debug, Clone, PartialEq, JsonView)]
struct Meta {
    #[json(path = "created_at")]
    created_at: String,
    #[json(path = "source")]
    source: String,
}

#[derive(Debug, Clone, PartialEq, JsonView)]
struct Event {
    #[json(path = "id")]
    id: u64,
    #[json(flatten)]
    meta: Meta,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
struct SerMeta {
    created_at: String,
    source: String,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
struct SerEvent {
    id: u64,
    #[serde(flatten)]
    meta: SerMeta,
}

fn fixture_path() -> PathBuf {
    if let Ok(p) = std::env::var("JSHIFT_FLATTEN_50MB") {
        return PathBuf::from(p);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("benches/data/flatten_50mb.json")
}

/// Stream-write a ~50 MiB object: schema keys first, then noise strings.
fn write_fixture(path: &Path) -> std::io::Result<u64> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(path)?;
    let mut w = BufWriter::with_capacity(1024 * 1024, file);
    let header = br#"{"id":7,"created_at":"2026-07-22T00:00:00Z","source":"api""#;
    w.write_all(header)?;
    let mut written = header.len();

    // Prebuild fill payload (reused for every noise value).
    let fill = "x".repeat(CHUNK_FILL);
    let mut i = 0u32;
    while written < TARGET_BYTES {
        // ,"n123":"<1024 x's>"
        let key = format!(r#","n{i}":""#);
        w.write_all(key.as_bytes())?;
        w.write_all(fill.as_bytes())?;
        w.write_all(br#"""#)?;
        written += key.len() + fill.len() + 1;
        i += 1;
    }
    w.write_all(b"}")?;
    written += 1;
    w.flush()?;
    Ok(written as u64)
}

fn load_or_generate() -> (PathBuf, Vec<u8>) {
    let path = fixture_path();
    let regen = std::env::var("JSHIFT_FLATTEN_50MB_REGEN").ok().as_deref() == Some("1");
    let need = regen
        || !path.exists()
        || fs::metadata(&path)
            .map(|m| m.len() < (TARGET_BYTES as u64 * 9 / 10))
            .unwrap_or(true);

    if need {
        print!(
            "generating ~{} MiB fixture → {} … ",
            TARGET_BYTES / (1024 * 1024),
            path.display()
        );
        let _ = std::io::Write::flush(&mut std::io::stdout());
        let t0 = Instant::now();
        let n = write_fixture(&path).expect("write fixture");
        println!("ok ({:.1} MiB in {:.2}s)", n as f64 / (1024.0 * 1024.0), t0.elapsed().as_secs_f64());
    } else {
        let n = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        println!(
            "using existing fixture {} ({:.1} MiB)",
            path.display(),
            n as f64 / (1024.0 * 1024.0)
        );
    }

    let t0 = Instant::now();
    let bytes = fs::read(&path).expect("read fixture");
    println!(
        "loaded {:.1} MiB into RAM in {:.2}s\n",
        bytes.len() as f64 / (1024.0 * 1024.0),
        t0.elapsed().as_secs_f64()
    );
    (path, bytes)
}

fn main() {
    println!("jshift flatten vs serde(flatten) — ~50 MiB single-object document\n");

    let (_path, fat) = load_or_generate();
    let mib = fat.len() as f64 / (1024.0 * 1024.0);
    println!("document: {mib:.2} MiB  ({:.0} bytes)\n", fat.len());

    // Sanity: both decode the card fields.
    {
        let e = Event::read_from(&fat).expect("jshift decode");
        assert_eq!(e.id, 7);
        assert_eq!(e.meta.source, "api");
        let e: SerEvent = serde_json::from_slice(&fat).expect("serde decode");
        assert_eq!(e.id, 7);
        assert_eq!(e.meta.source, "api");
        println!("sanity: both stacks decode id=7 source=api\n");
    }

    // ── Decode (schema keys first → jshift stops early) ─────────────────────
    // 50 MiB: keep iters modest so the run finishes in reasonable wall time.
    let decode_iters = 30usize;
    let j = mean_ns(decode_iters, || {
        let e = Event::read_from(&fat).unwrap();
        std::hint::black_box(e.id + e.meta.source.len() as u64);
    });
    let s = mean_ns(decode_iters, || {
        let e: SerEvent = serde_json::from_slice(&fat).unwrap();
        std::hint::black_box(e.id + e.meta.source.len() as u64);
    });
    row(&format!("decode Event on {mib:.0} MiB (keys first)"), j, s);

    // ── Open mutate (in-place; buffer already owned — no per-iter clone) ────
    // Same-length "api" → "web" keeps splice cost stable and preserves noise.
    let mutate_iters = 40usize;
    let patch = Event {
        id: 7,
        meta: Meta {
            created_at: "2026-07-22T00:00:00Z".into(),
            source: "web".into(),
        },
    };
    let mut owned = fat.clone();
    // seed once so first iter isn't special
    patch.write_into(&mut owned).unwrap();
    let mut flip = false;
    let j_inplace = mean_ns(mutate_iters, || {
        // flip same-length tags so we always write (do NOT scan the 50 MiB body)
        flip = !flip;
        let src = if flip { "web" } else { "api" };
        let p = Event {
            id: 7,
            meta: Meta {
                created_at: "2026-07-22T00:00:00Z".into(),
                source: src.into(),
            },
        };
        p.write_into(&mut owned).unwrap();
        std::hint::black_box(owned.len());
    });
    // serde has no open-doc path: full parse every time (+ tiny re-encode)
    let s_round = mean_ns(mutate_iters, || {
        let mut e: SerEvent = serde_json::from_slice(&fat).unwrap();
        e.meta.source = "web".into();
        let out = serde_json::to_vec(&e).unwrap();
        std::hint::black_box(out.len());
    });
    row(
        &format!("in-place write_into on owned {mib:.0} MiB (keeps noise)"),
        j_inplace,
        s_round,
    );

    // Clone + mutate once per iter ≈ “handler received body bytes”
    let clone_iters = 6usize;
    let j_clone = mean_ns(clone_iters, || {
        let mut buf = fat.clone();
        patch.write_into(&mut buf).unwrap();
        std::hint::black_box(buf.len());
    });
    let s_clone = mean_ns(clone_iters, || {
        // serde still cannot preserve noise without holding the original buffer
        let mut e: SerEvent = serde_json::from_slice(&fat).unwrap();
        e.meta.source = "web".into();
        let out = serde_json::to_vec(&e).unwrap();
        std::hint::black_box(out.len());
    });
    row(
        &format!("clone body + mutate ({mib:.0} MiB → keep vs drop noise)"),
        j_clone,
        s_clone,
    );

    // Isolate memcpy cost of the 50 MiB clone (black_box the buffer, not just len)
    let j_memcpy = mean_ns(clone_iters, || {
        let buf = fat.clone();
        std::hint::black_box(&buf[..std::cmp::min(64, buf.len())]);
        std::hint::black_box(buf);
    });
    println!(
        "  {:<52}  memcpy {:>12}   (reference: pure Vec clone)",
        format!("clone only {mib:.0} MiB"),
        fmt_time(j_memcpy)
    );

    // ── Project thin card ───────────────────────────────────────────────────
    let proj_iters = 15usize;
    let j = mean_ns(proj_iters, || {
        let out = Event::project_json(&fat).unwrap();
        std::hint::black_box(out.len());
    });
    let s = mean_ns(proj_iters, || {
        let e: SerEvent = serde_json::from_slice(&fat).unwrap();
        let out = serde_json::to_vec(&e).unwrap();
        std::hint::black_box(out.len());
    });
    row(
        &format!("project thin Event vs serde roundtrip ({mib:.0} MiB)"),
        j,
        s,
    );

    // ── Encode-only (no large input; same as micro-bench, for ratio context) ─
    let event = Event {
        id: 7,
        meta: Meta {
            created_at: "2026-07-22T00:00:00Z".into(),
            source: "api".into(),
        },
    };
    let ser_event = SerEvent {
        id: 7,
        meta: SerMeta {
            created_at: "2026-07-22T00:00:00Z".into(),
            source: "api".into(),
        },
    };
    let j = mean_ns(50_000, || {
        let _ = event.to_schema_bytes().unwrap();
    });
    let s = mean_ns(50_000, || {
        let _ = serde_json::to_vec(&ser_event).unwrap();
    });
    row("encode Event only (not 50 MiB — card emit)", j, s);

    // Report projected sizes for honesty on mutate/project.
    let thin = Event::project_json(&fat).unwrap();
    let ser_out = {
        let e: SerEvent = serde_json::from_slice(&fat).unwrap();
        serde_json::to_vec(&e).unwrap()
    };
    println!("\nSizes:");
    println!(
        "  input document:     {:>10.2} MiB",
        fat.len() as f64 / (1024.0 * 1024.0)
    );
    println!(
        "  jshift project:     {:>10} bytes  (schema keep-list)",
        thin.len()
    );
    println!(
        "  serde to_vec card:  {:>10} bytes  (noise discarded on re-serialize)",
        ser_out.len()
    );

    println!("\nNotes:");
    println!("  • Schema keys are at the **start** of the object — jshift path finds stop after");
    println!("    reading id/created_at/source; serde tokenizes the entire ~50 MiB for flatten.");
    println!("  • In-place write_into: only splices schema fields; bulk noise never re-encoded.");
    println!("  • Clone+mutate: memcpy of 50 MiB often dominates jshift; still preserves noise.");
    println!("    serde decode+to_vec rebuilds a ~59 B card and **drops** all noise keys.");
    println!("  • Fixture: benches/data/flatten_50mb.json (gitignored). Regen: JSHIFT_FLATTEN_50MB_REGEN=1");
    println!("  • Repro: cargo run --release --example flatten_50mb_bench --features \"derive,serde\"");
}
