//! Bronze land bench: **true raw JSON** (jshift-held) vs **Arrow IPC WAL**.
//!
//! Scenario (multi-file raw edge):
//! 1. GET TeeFury `products.json?page=2` and `page=3` (or load cache)
//! 2. Stopwatch starts when **HTTP body is in RAM** (edge response arrived)
//! 3. Land each path, stopwatch ends when **files are written** (and fsynced)
//!
//! Paths compared:
//! | Path | What lands |
//! | --- | --- |
//! | **true raw** | Original page bytes → `.json` (held first as jshift `TypedDoc`) |
//! | **arrow payload IPC** | One row/page: `page`, `recv_ns`, `payload: LargeBinary` → `.arrow` |
//! | **arrow product IPC** | Rows with listing cols + **`raw_json`** (full product) |
//!
//! # Why serde sometimes beat “jshift JsonView → Arrow”
//!
//! `JsonView` / `for_each_page_items::<ProductCard>` is the **ergonomic** path, not the
//! fastest ingest path: it allocates a multi-field card per row. Serde sparse
//! `Deserialize` is a single highly optimized token pass. Prefer **`each_with` +
//! `find_value`** (and a `raw_json` column from the element span) for stage tables —
//! see `examples/json_parquet_stage_bench.rs` for S/M/L Parquet throughput.
//!
//! Network fetch is timed separately and **excluded** from land timings.
//!
//! ```sh
//! cargo run --release --example bronze_land_bench --features derive
//! TEEFURY_OFFLINE=1 cargo run --release --example bronze_land_bench --features derive
//! ```
//!
//! Output dir: `target/bronze_land_bench/` (gitignored via `target/`).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arrow::array::{
    ArrayRef, LargeBinaryBuilder, LargeStringBuilder, StringBuilder, UInt32Builder, UInt64Builder,
};
use arrow::datatypes::{DataType, Field, Schema};
use arrow::ipc::writer::FileWriter;
use arrow::record_batch::RecordBatch;
use jshift::{
    find_value, for_each_page_items, FromJsonSlice, JsonDoc, JsonView, PathSegment, TypedDoc,
    TypedDocRef,
};
use serde::Deserialize;
use serde_json::value::RawValue;

const P_ID: &[PathSegment<'static>] = &[PathSegment::Key("id")];
const P_TITLE: &[PathSegment<'static>] = &[PathSegment::Key("title")];
const P_HANDLE: &[PathSegment<'static>] = &[PathSegment::Key("handle")];
const P_VENDOR: &[PathSegment<'static>] = &[PathSegment::Key("vendor")];
const P_PTYPE: &[PathSegment<'static>] = &[PathSegment::Key("product_type")];

const PAGES: [u32; 2] = [2, 3];
const WARMUP: usize = 2;
const ITERS: usize = 15;
const UA: &str = "jshift-bronze-land-bench/0.7 (+https://github.com/shan-alexander/jshift)";
const BASE: &str = "https://teefury.com/products.json";

// ─── Cards / schemas ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, JsonView)]
struct ProductCard {
    #[json(path = "id")]
    id: u64,
    #[json(path = "title")]
    title: String,
    #[json(path = "handle")]
    handle: String,
    #[json(path = "vendor")]
    vendor: String,
    #[json(path = "product_type")]
    product_type: String,
}

#[derive(Debug, Deserialize)]
struct SerCard {
    id: u64,
    title: String,
    handle: String,
    vendor: String,
    product_type: String,
}

#[derive(Debug, Deserialize)]
struct SerPageRaw {
    products: Vec<Box<RawValue>>,
}

// ─── Timing ──────────────────────────────────────────────────────────────────

struct LandSample {
    /// Edge body in RAM → files written + fsynced.
    land_ns: u64,
    /// Bytes written to disk (sum of file sizes).
    bytes_out: u64,
    /// Extra: rows / products / pages for context.
    units: u64,
}

fn mean_ns(samples: &[u64]) -> f64 {
    samples.iter().map(|&x| x as f64).sum::<f64>() / samples.len() as f64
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

fn fmt_bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{:.2} MiB", n as f64 / (1024.0 * 1024.0))
    }
}

fn run_land(iters: usize, mut body: impl FnMut() -> LandSample) -> (f64, LandSample) {
    for _ in 0..WARMUP {
        let _ = body();
    }
    let mut times = Vec::with_capacity(iters);
    let mut last = LandSample {
        land_ns: 0,
        bytes_out: 0,
        units: 0,
    };
    for _ in 0..iters {
        last = body();
        times.push(last.land_ns);
    }
    (mean_ns(&times), last)
}

// ─── Fetch / cache ───────────────────────────────────────────────────────────

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("benches/data")
}

fn out_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/bronze_land_bench")
}

fn page_cache_path(page: u32) -> PathBuf {
    data_dir().join(format!("teefury_products_p{page}.json"))
}

fn fetch_or_load(page: u32) -> Result<(Vec<u8>, Duration), String> {
    let dest = page_cache_path(page);
    let offline = std::env::var_os("TEEFURY_OFFLINE").is_some();
    let refresh = std::env::var_os("TEEFURY_REFRESH").is_some();

    if dest.is_file() && !refresh {
        let t0 = Instant::now();
        let bytes = fs::read(&dest).map_err(|e| format!("read {}: {e}", dest.display()))?;
        return Ok((bytes, t0.elapsed()));
    }
    if offline {
        return Err(format!(
            "missing {} (TEEFURY_OFFLINE); run without it or ./scripts/fetch_teefury.sh 3",
            dest.display()
        ));
    }
    fs::create_dir_all(data_dir()).map_err(|e| format!("mkdir: {e}"))?;
    let url = format!("{BASE}?page={page}");
    eprintln!("GET {url} -> {}", dest.display());
    let t0 = Instant::now();
    let status = Command::new("curl")
        .args([
            "-fsSL",
            "-A",
            UA,
            "-o",
            dest.to_str().ok_or("non-utf8 path")?,
            &url,
        ])
        .status()
        .map_err(|e| format!("curl: {e}"))?;
    if !status.success() {
        return Err(format!("curl failed page {page}: {status}"));
    }
    let fetch_d = t0.elapsed();
    std::thread::sleep(Duration::from_millis(350));
    let bytes = fs::read(&dest).map_err(|e| format!("read after fetch: {e}"))?;
    Ok((bytes, fetch_d))
}

// ─── Land: true raw (jshift-held) ────────────────────────────────────────────

/// Edge arrived: page bytes in RAM. Hold as jshift `TypedDoc` (true raw buffer),
/// then write original bytes to multi-file bronze.
fn land_true_raw_jshift(pages: &[(u32, &[u8])], dir: &Path) -> LandSample {
    let t0 = Instant::now();

    // Hold true raw in memory under jshift document handles (no Value tree).
    let mut held: Vec<(u32, TypedDoc)> = Vec::with_capacity(pages.len());
    for &(page, bytes) in pages {
        held.push((page, TypedDoc::from_slice(bytes)));
    }

    // Multi-file bronze write (one file per edge response).
    let mut bytes_out = 0u64;
    for (page, doc) in &held {
        let path = dir.join(format!("page_{page}.json"));
        let mut f = File::create(&path).expect("create raw");
        f.write_all(doc.as_bytes()).expect("write raw");
        f.sync_all().expect("fsync raw");
        bytes_out += doc.as_bytes().len() as u64;
    }

    // Keep held live until after write so this isn't optimized into a pure write.
    std::hint::black_box(&held);

    LandSample {
        land_ns: t0.elapsed().as_nanos() as u64,
        bytes_out,
        units: pages.len() as u64,
    }
}

/// Same true-raw write **without** wrapping in TypedDoc (baseline memcpy/land).
fn land_true_raw_plain(pages: &[(u32, &[u8])], dir: &Path) -> LandSample {
    let t0 = Instant::now();
    let mut bytes_out = 0u64;
    for &(page, bytes) in pages {
        let path = dir.join(format!("page_{page}.json"));
        let mut f = File::create(&path).expect("create raw plain");
        f.write_all(bytes).expect("write");
        f.sync_all().expect("fsync");
        bytes_out += bytes.len() as u64;
    }
    LandSample {
        land_ns: t0.elapsed().as_nanos() as u64,
        bytes_out,
        units: pages.len() as u64,
    }
}

// ─── Land: Arrow IPC WAL ─────────────────────────────────────────────────────

fn payload_schema() -> Schema {
    Schema::new(vec![
        Field::new("page", DataType::UInt32, false),
        Field::new("recv_ns", DataType::UInt64, false),
        Field::new("payload", DataType::LargeBinary, false),
    ])
}

fn product_schema() -> Schema {
    Schema::new(vec![
        Field::new("page", DataType::UInt32, false),
        Field::new("id", DataType::UInt64, false),
        Field::new("title", DataType::Utf8, false),
        Field::new("handle", DataType::Utf8, false),
        Field::new("vendor", DataType::Utf8, false),
        Field::new("product_type", DataType::Utf8, false),
        Field::new("raw_json", DataType::LargeUtf8, false),
    ])
}

fn write_ipc_file(path: &Path, schema: &Schema, batch: &RecordBatch) -> u64 {
    let mut f = File::create(path).expect("create arrow");
    {
        let mut w = FileWriter::try_new(&mut f, schema).expect("ipc writer");
        w.write(batch).expect("write batch");
        w.finish().expect("finish ipc");
    }
    f.sync_all().expect("fsync arrow");
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Arrow bronze that still stores **true raw** payloads (one row per page).
/// Convert cost is tiny; IPC framing + write is the tax vs raw `.json`.
fn land_arrow_payload_ipc(pages: &[(u32, &[u8])], dir: &Path) -> LandSample {
    let schema = Arc::new(payload_schema());
    let t0 = Instant::now();

    let mut page_b = UInt32Builder::with_capacity(pages.len());
    let mut recv_b = UInt64Builder::with_capacity(pages.len());
    let mut pay_b = LargeBinaryBuilder::with_capacity(pages.len(), pages.iter().map(|(_, b)| b.len()).sum());
    let recv_ns = t0.elapsed().as_nanos() as u64; // stamp near land start
    for &(page, bytes) in pages {
        page_b.append_value(page);
        recv_b.append_value(recv_ns);
        pay_b.append_value(bytes);
    }
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(page_b.finish()) as ArrayRef,
            Arc::new(recv_b.finish()) as ArrayRef,
            Arc::new(pay_b.finish()) as ArrayRef,
        ],
    )
    .expect("payload batch");

    // Single multi-page WAL file (or could be one file per page — one file is typical WAL).
    let path = dir.join("pages_2_3_payload.arrow");
    let bytes_out = write_ipc_file(&path, &schema, &batch);

    LandSample {
        land_ns: t0.elapsed().as_nanos() as u64,
        bytes_out,
        units: pages.len() as u64,
    }
}

#[allow(clippy::too_many_arguments)] // bench helper
fn finish_product_batch(
    schema: Arc<Schema>,
    mut page_b: UInt32Builder,
    mut id_b: UInt64Builder,
    mut title_b: StringBuilder,
    mut handle_b: StringBuilder,
    mut vendor_b: StringBuilder,
    mut ptype_b: StringBuilder,
    mut raw_b: LargeStringBuilder,
) -> RecordBatch {
    RecordBatch::try_new(
        schema,
        vec![
            Arc::new(page_b.finish()) as ArrayRef,
            Arc::new(id_b.finish()) as ArrayRef,
            Arc::new(title_b.finish()) as ArrayRef,
            Arc::new(handle_b.finish()) as ArrayRef,
            Arc::new(vendor_b.finish()) as ArrayRef,
            Arc::new(ptype_b.finish()) as ArrayRef,
            Arc::new(raw_b.finish()) as ArrayRef,
        ],
    )
    .expect("product batch")
}

/// Preferred jshift: element spans + `find_value` + `raw_json` = product bytes.
fn land_arrow_product_jshift_span(pages: &[(u32, &[u8])], dir: &Path) -> LandSample {
    let schema = Arc::new(product_schema());
    let t0 = Instant::now();
    let cap = 64usize;
    let raw_hint: usize = pages.iter().map(|(_, b)| b.len()).sum();
    let mut page_b = UInt32Builder::with_capacity(cap);
    let mut id_b = UInt64Builder::with_capacity(cap);
    let mut title_b = StringBuilder::with_capacity(cap, cap * 32);
    let mut handle_b = StringBuilder::with_capacity(cap, cap * 32);
    let mut vendor_b = StringBuilder::with_capacity(cap, cap * 16);
    let mut ptype_b = StringBuilder::with_capacity(cap, cap * 16);
    let mut raw_b = LargeStringBuilder::with_capacity(cap, raw_hint);
    let mut n = 0u64;

    for &(page, bytes) in pages {
        let doc = TypedDocRef::from_slice(bytes);
        doc.each_with("products", |elem| {
            let id = u64::from_json_slice(find_value(elem, P_ID)?).unwrap();
            let title = String::from_json_slice(find_value(elem, P_TITLE)?).unwrap();
            let handle = String::from_json_slice(find_value(elem, P_HANDLE)?).unwrap();
            let vendor = String::from_json_slice(find_value(elem, P_VENDOR)?).unwrap();
            let ptype = String::from_json_slice(find_value(elem, P_PTYPE)?).unwrap();
            page_b.append_value(page);
            id_b.append_value(id);
            title_b.append_value(&title);
            handle_b.append_value(&handle);
            vendor_b.append_value(&vendor);
            ptype_b.append_value(&ptype);
            raw_b.append_value(std::str::from_utf8(elem).unwrap());
            n += 1;
            Ok(())
        })
        .expect("jshift span");
    }

    let batch = finish_product_batch(
        schema.clone(),
        page_b,
        id_b,
        title_b,
        handle_b,
        vendor_b,
        ptype_b,
        raw_b,
    );
    let path = dir.join("pages_2_3_products_jshift_span.arrow");
    let bytes_out = write_ipc_file(&path, &schema, &batch);
    LandSample {
        land_ns: t0.elapsed().as_nanos() as u64,
        bytes_out,
        units: n,
    }
}

/// Ergonomic JsonView path (often loses to serde sparse) + raw span.
fn land_arrow_product_jshift_view(pages: &[(u32, &[u8])], dir: &Path) -> LandSample {
    let schema = Arc::new(product_schema());
    let t0 = Instant::now();
    let cap = 64usize;
    let raw_hint: usize = pages.iter().map(|(_, b)| b.len()).sum();
    let mut page_b = UInt32Builder::with_capacity(cap);
    let mut id_b = UInt64Builder::with_capacity(cap);
    let mut title_b = StringBuilder::with_capacity(cap, cap * 32);
    let mut handle_b = StringBuilder::with_capacity(cap, cap * 32);
    let mut vendor_b = StringBuilder::with_capacity(cap, cap * 16);
    let mut ptype_b = StringBuilder::with_capacity(cap, cap * 16);
    let mut raw_b = LargeStringBuilder::with_capacity(cap, raw_hint);
    let mut n = 0u64;

    for &(page, bytes) in pages {
        for_each_page_items::<ProductCard, _, _, _>([bytes], "products", |_pos, row| {
            // raw_json requires a second pass unless we use each_with — view-only path
            // cannot see the element span; leave empty to show the footgun.
            page_b.append_value(page);
            id_b.append_value(row.id);
            title_b.append_value(&row.title);
            handle_b.append_value(&row.handle);
            vendor_b.append_value(&row.vendor);
            ptype_b.append_value(&row.product_type);
            raw_b.append_value(""); // JsonView alone does not give raw span
            n += 1;
            Ok(())
        })
        .expect("jshift view");
    }

    let batch = finish_product_batch(
        schema.clone(),
        page_b,
        id_b,
        title_b,
        handle_b,
        vendor_b,
        ptype_b,
        raw_b,
    );
    let path = dir.join("pages_2_3_products_jshift_view.arrow");
    let bytes_out = write_ipc_file(&path, &schema, &batch);
    LandSample {
        land_ns: t0.elapsed().as_nanos() as u64,
        bytes_out,
        units: n,
    }
}

/// Serde RawValue products + sparse re-parse + true raw_json.
fn land_arrow_product_serde(pages: &[(u32, &[u8])], dir: &Path) -> LandSample {
    let schema = Arc::new(product_schema());
    let t0 = Instant::now();
    let cap = 64usize;
    let raw_hint: usize = pages.iter().map(|(_, b)| b.len()).sum();
    let mut page_b = UInt32Builder::with_capacity(cap);
    let mut id_b = UInt64Builder::with_capacity(cap);
    let mut title_b = StringBuilder::with_capacity(cap, cap * 32);
    let mut handle_b = StringBuilder::with_capacity(cap, cap * 32);
    let mut vendor_b = StringBuilder::with_capacity(cap, cap * 16);
    let mut ptype_b = StringBuilder::with_capacity(cap, cap * 16);
    let mut raw_b = LargeStringBuilder::with_capacity(cap, raw_hint);
    let mut n = 0u64;

    for &(page, bytes) in pages {
        let page_doc: SerPageRaw = serde_json::from_slice(bytes).expect("serde page");
        for rv in page_doc.products {
            let row: SerCard = serde_json::from_str(rv.get()).expect("card");
            page_b.append_value(page);
            id_b.append_value(row.id);
            title_b.append_value(&row.title);
            handle_b.append_value(&row.handle);
            vendor_b.append_value(&row.vendor);
            ptype_b.append_value(&row.product_type);
            raw_b.append_value(rv.get());
            n += 1;
        }
    }

    let batch = finish_product_batch(
        schema.clone(),
        page_b,
        id_b,
        title_b,
        handle_b,
        vendor_b,
        ptype_b,
        raw_b,
    );
    let path = dir.join("pages_2_3_products_serde.arrow");
    let bytes_out = write_ipc_file(&path, &schema, &batch);
    LandSample {
        land_ns: t0.elapsed().as_nanos() as u64,
        bytes_out,
        units: n,
    }
}

/// In-memory IPC — jshift span path.
fn land_arrow_product_jshift_mem(pages: &[(u32, &[u8])]) -> LandSample {
    let schema = Arc::new(product_schema());
    let t0 = Instant::now();
    let cap = 64usize;
    let raw_hint: usize = pages.iter().map(|(_, b)| b.len()).sum();
    let mut page_b = UInt32Builder::with_capacity(cap);
    let mut id_b = UInt64Builder::with_capacity(cap);
    let mut title_b = StringBuilder::with_capacity(cap, cap * 32);
    let mut handle_b = StringBuilder::with_capacity(cap, cap * 32);
    let mut vendor_b = StringBuilder::with_capacity(cap, cap * 16);
    let mut ptype_b = StringBuilder::with_capacity(cap, cap * 16);
    let mut raw_b = LargeStringBuilder::with_capacity(cap, raw_hint);
    let mut n = 0u64;

    for &(page, bytes) in pages {
        let doc = TypedDocRef::from_slice(bytes);
        doc.each_with("products", |elem| {
            let id = u64::from_json_slice(find_value(elem, P_ID)?).unwrap();
            let title = String::from_json_slice(find_value(elem, P_TITLE)?).unwrap();
            let handle = String::from_json_slice(find_value(elem, P_HANDLE)?).unwrap();
            let vendor = String::from_json_slice(find_value(elem, P_VENDOR)?).unwrap();
            let ptype = String::from_json_slice(find_value(elem, P_PTYPE)?).unwrap();
            page_b.append_value(page);
            id_b.append_value(id);
            title_b.append_value(&title);
            handle_b.append_value(&handle);
            vendor_b.append_value(&vendor);
            ptype_b.append_value(&ptype);
            raw_b.append_value(std::str::from_utf8(elem).unwrap());
            n += 1;
            Ok(())
        })
        .expect("mem span");
    }

    let batch = finish_product_batch(
        schema.clone(),
        page_b,
        id_b,
        title_b,
        handle_b,
        vendor_b,
        ptype_b,
        raw_b,
    );
    let mut buf = Vec::with_capacity(64 * 1024);
    {
        let mut w = FileWriter::try_new(&mut buf, &schema).expect("mem ipc");
        w.write(&batch).expect("write");
        w.finish().expect("finish");
    }
    let bytes_out = buf.len() as u64;
    std::hint::black_box(&buf);
    LandSample {
        land_ns: t0.elapsed().as_nanos() as u64,
        bytes_out,
        units: n,
    }
}

fn land_true_raw_mem(pages: &[(u32, &[u8])]) -> LandSample {
    let t0 = Instant::now();
    let mut held: Vec<(u32, TypedDoc)> = Vec::with_capacity(pages.len());
    let mut bytes_out = 0u64;
    for &(page, bytes) in pages {
        let doc = TypedDoc::from_slice(bytes);
        bytes_out += doc.as_bytes().len() as u64;
        held.push((page, doc));
    }
    // "WAL" in memory: concatenate page frames with a simple length prefix (not Arrow).
    let mut wal = Vec::with_capacity(bytes_out as usize + 32);
    for (page, doc) in &held {
        wal.extend_from_slice(&page.to_le_bytes());
        let len = doc.as_bytes().len() as u32;
        wal.extend_from_slice(&len.to_le_bytes());
        wal.extend_from_slice(doc.as_bytes());
    }
    std::hint::black_box(&wal);
    LandSample {
        land_ns: t0.elapsed().as_nanos() as u64,
        bytes_out: wal.len() as u64,
        units: pages.len() as u64,
    }
}

// ─── Report ──────────────────────────────────────────────────────────────────

fn row(name: &str, mean: f64, sample: &LandSample, baseline: Option<f64>) {
    let vs = match baseline {
        Some(b) if mean > 0.0 => format!("{:.1}× raw", mean / b),
        _ => "—".into(),
    };
    println!(
        "  {:<48}  {:>12}   out {:>10}   units {:>5}   vs_true_raw {:>8}",
        name,
        fmt_time(mean),
        fmt_bytes(sample.bytes_out),
        sample.units,
        vs
    );
}

fn prepare_dir(name: &str) -> PathBuf {
    let d = out_root().join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("mkdir land");
    d
}

fn main() {
    println!("jshift bronze land bench — true raw vs Arrow IPC WAL\n");
    println!("Pages: {:?}  (multi-file edge responses)\n", PAGES);

    let mut bodies: Vec<(u32, Vec<u8>)> = Vec::new();
    let mut fetch_total = Duration::ZERO;
    for page in PAGES {
        match fetch_or_load(page) {
            Ok((bytes, d)) => {
                println!(
                    "  page {page}: {} in {} (load/fetch)",
                    fmt_bytes(bytes.len() as u64),
                    fmt_time(d.as_secs_f64() * 1e9)
                );
                fetch_total += d;
                bodies.push((page, bytes));
            }
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
    }
    let in_total: usize = bodies.iter().map(|(_, b)| b.len()).sum();
    println!(
        "\nEdge responses in RAM: {} total (fetch/load wall ~{})\n",
        fmt_bytes(in_total as u64),
        fmt_time(fetch_total.as_secs_f64() * 1e9)
    );
    println!("Land clock starts **after** body is in RAM; includes encode + write + fsync.\n");

    let page_refs: Vec<(u32, &[u8])> = bodies.iter().map(|(p, b)| (*p, b.as_slice())).collect();

    // ── Disk lands ───────────────────────────────────────────────────────────
    println!("── Disk land (fsync) ──────────────────────────────────────────");

    let dir_raw = prepare_dir("raw_jshift");
    let (m_raw, s_raw) = run_land(ITERS, || land_true_raw_jshift(&page_refs, &dir_raw));

    let dir_plain = prepare_dir("raw_plain");
    let (m_plain, s_plain) = run_land(ITERS, || land_true_raw_plain(&page_refs, &dir_plain));

    let dir_pay = prepare_dir("arrow_payload");
    let (m_pay, s_pay) = run_land(ITERS, || land_arrow_payload_ipc(&page_refs, &dir_pay));

    let dir_js = prepare_dir("arrow_products_jshift_span");
    let (m_js, s_js) = run_land(ITERS, || land_arrow_product_jshift_span(&page_refs, &dir_js));

    let dir_jv = prepare_dir("arrow_products_jshift_view");
    let (m_jv, s_jv) = run_land(ITERS, || land_arrow_product_jshift_view(&page_refs, &dir_jv));

    let dir_s = prepare_dir("arrow_products_serde");
    let (m_s, s_s) = run_land(ITERS, || land_arrow_product_serde(&page_refs, &dir_s));

    row(
        "true raw + jshift TypedDoc hold → .json",
        m_raw,
        &s_raw,
        None,
    );
    row(
        "true raw plain write → .json",
        m_plain,
        &s_plain,
        Some(m_raw),
    );
    row(
        "Arrow IPC WAL payload (raw bytes/page)",
        m_pay,
        &s_pay,
        Some(m_raw),
    );
    row(
        "Arrow product+raw_json (jshift span+find)",
        m_js,
        &s_js,
        Some(m_raw),
    );
    row(
        "Arrow product (jshift JsonView, empty raw)",
        m_jv,
        &s_jv,
        Some(m_raw),
    );
    row(
        "Arrow product+raw_json (serde RawValue)",
        m_s,
        &s_s,
        Some(m_raw),
    );

    // ── Memory-only lands ────────────────────────────────────────────────────
    println!("\n── Memory land (no disk; encode / hold only) ─────────────────");
    let (m_rm, s_rm) = run_land(ITERS, || land_true_raw_mem(&page_refs));
    let (m_jm, s_jm) = run_land(ITERS, || land_arrow_product_jshift_mem(&page_refs));
    row("true raw jshift hold + length-prefix WAL", m_rm, &s_rm, None);
    row(
        "Arrow product+raw (jshift span) → Vec",
        m_jm,
        &s_jm,
        Some(m_rm),
    );

    println!("\n── Artifacts ─────────────────────────────────────────────────");
    println!("  {}", out_root().display());
    for sub in [
        "raw_jshift",
        "raw_plain",
        "arrow_payload",
        "arrow_products_jshift_span",
        "arrow_products_jshift_view",
        "arrow_products_serde",
    ] {
        let d = out_root().join(sub);
        if let Ok(rd) = fs::read_dir(&d) {
            for e in rd.flatten() {
                let meta = e.metadata().ok();
                let len = meta.map(|m| m.len()).unwrap_or(0);
                println!("    {}  {}", fmt_bytes(len), e.path().display());
            }
        }
    }

    println!("\n── How to read this ──────────────────────────────────────────");
    println!("  • true raw: zero JSON parse on land; bronze = original API bytes.");
    println!("  • Arrow payload IPC: raw-in-Arrow (page payload); small framing tax.");
    println!("  • Product rows include raw_json (full product) except JsonView path");
    println!("    (view alone cannot see the element span — empty raw is the footgun).");
    println!("  • jshift span+find is the right ingest API; JsonView is ergonomics.");
    println!("  • serde RawValue + re-parse is the fair serde comparison with true raw.");
    println!("  • See also: json_parquet_stage_bench (S/M/L → Parquet stage tables).");
    println!("\nRe-run:");
    println!("  cargo run --release --example bronze_land_bench --features derive");
}
