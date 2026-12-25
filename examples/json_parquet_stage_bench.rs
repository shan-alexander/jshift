//! JSON → Arrow → **Parquet stage table** throughput (small / medium / large).
//!
//! # When does ingestion want **edge decode**?
//!
//! Edge decode = extract typed fields (and/or project) **before or while** landing,
//! not “dump bytes and forget until silver.”
//!
//! | Want edge decode when… | Prefer raw / delayed decode when… |
//! | --- | --- |
//! | Hot path needs fields (filter, route, trade) before land finishes | Archive / compliance “keep exact wire bytes” is the only goal |
//! | Bronze is **schema-on-write** (Parquet/Arrow rows) and you accept that tax at the edge | Bronze is true raw JSON and silver has spare CPU |
//! | You must **drop** 90% of payload (PII, fat variants) to control storage $ | Schema is unstable; you’ll reprocess raw often |
//! | Exactly-once row keys / dedupe need `id`/`seq` at the collector | Feed is already binary/Arrow/Flight |
//! | Multi-tenant routing by `account_id` on the edge | You only batch-land opaque blobs |
//!
//! **jshift’s lane:** nested JSON still on the wire; sparse path decode + **raw
//! element spans** (for a `raw_json` column) without a `serde_json::Value` tree.
//! **Arrow/Parquet’s lane:** columnar stage tables after you have rows.
//!
//! # Why serde beat “jshift JsonView → Arrow” earlier
//!
//! The first bronze bench used `for_each_page_items::<ProductCard>` which
//! **allocates a full card struct** (5× `String`) per product via multi-path
//! `JsonView`. Serde’s single-pass `Deserialize` of a sparse struct is extremely
//! optimized for that shape — so serde winning there was **expected**, not a
//! proof that “jshift is slower at ingestion.”
//!
//! Better jshift approaches for stage tables:
//! 1. **`each_with` product spans** → `find_value` / decode into builders (paths
//!    parsed once); `raw_json` = the element span (one copy into Arrow).
//! 2. Keep **JsonView** only when you want a typed domain object, not max ingest.
//!
//! This bench always includes a **`raw_json`** column (full product object bytes).
//!
//! ```sh
//! cargo run --release --example json_parquet_stage_bench --features derive
//! ```
//!
//! Output: `target/json_parquet_stage_bench/`

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use arrow::array::{
    ArrayRef, LargeStringBuilder, StringBuilder, UInt32Builder, UInt64Builder,
};
use arrow::datatypes::{DataType, Field, Schema};
use arrow::record_batch::RecordBatch;
use jshift::{
    find_value, ArrayBuilder, FromJsonSlice, JsonDoc, JsonView, ObjectBuilder, PathSegment,
    TypedDocRef,
};

/// Static paths — avoid `Path::borrowed()` Vec alloc per field per row.
const P_ID: &[PathSegment<'static>] = &[PathSegment::Key("id")];
const P_TITLE: &[PathSegment<'static>] = &[PathSegment::Key("title")];
const P_HANDLE: &[PathSegment<'static>] = &[PathSegment::Key("handle")];
const P_VENDOR: &[PathSegment<'static>] = &[PathSegment::Key("vendor")];
const P_PTYPE: &[PathSegment<'static>] = &[PathSegment::Key("product_type")];
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use serde::Deserialize;
use serde_json::value::RawValue;

const WARMUP: usize = 2;
const ITERS: usize = 10;

// ─── Stage schema (always includes raw_json) ─────────────────────────────────

fn stage_schema() -> Schema {
    Schema::new(vec![
        Field::new("page", DataType::UInt32, false),
        Field::new("id", DataType::UInt64, false),
        Field::new("title", DataType::Utf8, false),
        Field::new("handle", DataType::Utf8, false),
        Field::new("vendor", DataType::Utf8, false),
        Field::new("product_type", DataType::Utf8, false),
        // Full product object as JSON text (stage “keep the rest”).
        Field::new("raw_json", DataType::LargeUtf8, false),
    ])
}

// ─── Path sets (parsed once) ─────────────────────────────────────────────────

// ─── Domain cards (suboptimal JsonView path, kept for comparison) ────────────

#[derive(Debug, JsonView)]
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
struct SerPageCards {
    products: Vec<SerCard>,
}

/// Fair serde when stage needs **raw_json**: keep wire spans, then sparse-decode.
#[derive(Debug, Deserialize)]
struct SerPageRaw {
    products: Vec<Box<RawValue>>,
}

// ─── Fixture generation (Shopify-shaped, fat tails) ──────────────────────────

#[derive(Clone, Copy, Debug)]
struct Scale {
    name: &'static str,
    pages: u32,
    products_per_page: usize,
    /// Approximate junk bytes inside each product (body_html + variants + images).
    noise_per_product: usize,
}

const SCALES: [Scale; 3] = [
    Scale {
        name: "small",
        pages: 1,
        products_per_page: 25,
        noise_per_product: 256,
    },
    Scale {
        name: "medium",
        pages: 2,
        products_per_page: 80,
        noise_per_product: 2_048,
    },
    Scale {
        name: "large",
        pages: 4,
        products_per_page: 200,
        noise_per_product: 8_192,
    },
];

fn make_product(page: u32, i: usize, noise: usize) -> Vec<u8> {
    let id = (page as u64) * 1_000_000 + i as u64;
    let body = "x".repeat(noise / 2);
    let blob = "y".repeat(noise / 2);
    // Key order mirrors Shopify: early id/title/handle, fat middle, vendor late, variants last.
    ObjectBuilder::with_capacity(noise + 256)
        .field("id", &id)
        .field("title", &format!("Product {id}"))
        .field("handle", &format!("handle-{id}"))
        .field("body_html", &body)
        .field("vendor", &format!("vendor-{}", id % 17))
        .field("product_type", &format!("type-{}", id % 9))
        .raw_field(
            "variants",
            &ArrayBuilder::new()
                .object(|o| {
                    o.field("id", &(id * 10))
                        .field("price", "19.99")
                        .field("sku", &format!("SKU-{id}"))
                        .field("available", &true)
                        .field("noise", &blob)
                })
                .finish(),
        )
        .raw_field(
            "images",
            &ArrayBuilder::new()
                .object(|o| {
                    o.field("src", &format!("https://cdn.example/{id}.jpg"))
                        .field("width", &1200u64)
                        .field("height", &1200u64)
                })
                .finish(),
        )
        .finish()
}

fn make_page(page: u32, n: usize, noise: usize) -> Vec<u8> {
    let mut arr = ArrayBuilder::with_capacity(n * (noise + 128));
    for i in 0..n {
        let p = make_product(page, i, noise);
        arr = arr.raw_item(&p);
    }
    let products = arr.finish();
    ObjectBuilder::with_capacity(products.len() + 32)
        .raw_field("products", &products)
        .finish()
}

fn make_corpus(scale: Scale) -> Vec<(u32, Vec<u8>)> {
    (1..=scale.pages)
        .map(|p| {
            (
                p,
                make_page(p, scale.products_per_page, scale.noise_per_product),
            )
        })
        .collect()
}

// ─── Builders / write ────────────────────────────────────────────────────────

struct StageBuilders {
    page: UInt32Builder,
    id: UInt64Builder,
    title: StringBuilder,
    handle: StringBuilder,
    vendor: StringBuilder,
    product_type: StringBuilder,
    raw_json: LargeStringBuilder,
    n: u64,
}

impl StageBuilders {
    fn with_capacity(rows: usize, raw_bytes_hint: usize) -> Self {
        Self {
            page: UInt32Builder::with_capacity(rows),
            id: UInt64Builder::with_capacity(rows),
            title: StringBuilder::with_capacity(rows, rows * 24),
            handle: StringBuilder::with_capacity(rows, rows * 24),
            vendor: StringBuilder::with_capacity(rows, rows * 16),
            product_type: StringBuilder::with_capacity(rows, rows * 12),
            raw_json: LargeStringBuilder::with_capacity(rows, raw_bytes_hint),
            n: 0,
        }
    }

#[allow(clippy::too_many_arguments)] // bench helper
    fn push(
        &mut self,
        page: u32,
        id: u64,
        title: &str,
        handle: &str,
        vendor: &str,
        product_type: &str,
        raw_json: &str,
    ) {
        self.page.append_value(page);
        self.id.append_value(id);
        self.title.append_value(title);
        self.handle.append_value(handle);
        self.vendor.append_value(vendor);
        self.product_type.append_value(product_type);
        self.raw_json.append_value(raw_json);
        self.n += 1;
    }

    fn finish(mut self, schema: Arc<Schema>) -> (RecordBatch, u64) {
        let n = self.n;
        let batch = RecordBatch::try_new(
            schema,
            vec![
                Arc::new(self.page.finish()) as ArrayRef,
                Arc::new(self.id.finish()) as ArrayRef,
                Arc::new(self.title.finish()) as ArrayRef,
                Arc::new(self.handle.finish()) as ArrayRef,
                Arc::new(self.vendor.finish()) as ArrayRef,
                Arc::new(self.product_type.finish()) as ArrayRef,
                Arc::new(self.raw_json.finish()) as ArrayRef,
            ],
        )
        .expect("stage batch");
        (batch, n)
    }
}

fn decode_u64(slice: &[u8]) -> u64 {
    u64::from_json_slice(slice).expect("u64")
}

fn decode_string(slice: &[u8]) -> String {
    String::from_json_slice(slice).expect("string")
}

fn write_parquet(path: &Path, schema: Arc<Schema>, batch: &RecordBatch) -> u64 {
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();
    let mut f = File::create(path).expect("create parquet");
    let mut w = ArrowWriter::try_new(&mut f, schema, Some(props)).expect("parquet writer");
    w.write(batch).expect("write batch");
    w.close().expect("close parquet");
    f.sync_all().ok();
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn write_parquet_mem(schema: Arc<Schema>, batch: &RecordBatch) -> u64 {
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();
    let mut buf = Vec::with_capacity(batch.get_array_memory_size() + 4096);
    {
        let mut w = ArrowWriter::try_new(&mut buf, schema, Some(props)).expect("mem parquet");
        w.write(batch).expect("write");
        w.close().expect("close");
    }
    std::hint::black_box(buf.len()) as u64
}

// ─── Ingest paths ────────────────────────────────────────────────────────────

struct Sample {
    ns: u64,
    rows: u64,
    parquet_bytes: u64,
}

/// **Preferred jshift ingest:** product element spans + path fields + raw span.
///
/// Note: five independent `find_value` calls each scan from the object start
/// (no multi-key single-pass API yet). Serde's one-pass `Deserialize` can still
/// win when every row needs several late keys past a fat `body_html`.
fn ingest_jshift_span(
    pages: &[(u32, &[u8])],
    schema: Arc<Schema>,
    out: Option<&Path>,
) -> Sample {
    let t0 = Instant::now();
    let rows_hint: usize = pages.len() * 64;
    let raw_hint: usize = pages.iter().map(|(_, b)| b.len()).sum();
    let mut b = StageBuilders::with_capacity(rows_hint, raw_hint);

    for &(page, bytes) in pages {
        let doc = TypedDocRef::from_slice(bytes);
        doc.each_with("products", |elem| {
            let id = decode_u64(find_value(elem, P_ID)?);
            let title = decode_string(find_value(elem, P_TITLE)?);
            let handle = decode_string(find_value(elem, P_HANDLE)?);
            let vendor = decode_string(find_value(elem, P_VENDOR)?);
            let ptype = decode_string(find_value(elem, P_PTYPE)?);
            let raw = std::str::from_utf8(elem).expect("utf8 product");
            b.push(page, id, &title, &handle, &vendor, &ptype, raw);
            Ok(())
        })
        .expect("jshift span");
    }

    let (batch, n) = b.finish(schema.clone());
    let parquet_bytes = match out {
        Some(p) => write_parquet(p, schema, &batch),
        None => write_parquet_mem(schema, &batch),
    };
    Sample {
        ns: t0.elapsed().as_nanos() as u64,
        rows: n,
        parquet_bytes,
    }
}

/// Early keys only (`id` + `title` before fat `body_html`) + full `raw_json`.
/// jshift's lane: skip scanning through junk for unused listing fields.
fn ingest_jshift_early_id_title(
    pages: &[(u32, &[u8])],
    schema: Arc<Schema>,
    out: Option<&Path>,
) -> Sample {
    let t0 = Instant::now();
    let rows_hint: usize = pages.len() * 64;
    let raw_hint: usize = pages.iter().map(|(_, b)| b.len()).sum();
    let mut b = StageBuilders::with_capacity(rows_hint, raw_hint);

    for &(page, bytes) in pages {
        let doc = TypedDocRef::from_slice(bytes);
        doc.each_with("products", |elem| {
            let id = decode_u64(find_value(elem, P_ID)?);
            let title = decode_string(find_value(elem, P_TITLE)?);
            let raw = std::str::from_utf8(elem).expect("utf8 product");
            // Empty strings for unused stage cols (schema stable).
            b.push(page, id, &title, "", "", "", raw);
            Ok(())
        })
        .expect("jshift early");
    }

    let (batch, n) = b.finish(schema.clone());
    let parquet_bytes = match out {
        Some(p) => write_parquet(p, schema, &batch),
        None => write_parquet_mem(schema, &batch),
    };
    Sample {
        ns: t0.elapsed().as_nanos() as u64,
        rows: n,
        parquet_bytes,
    }
}

/// Land product spans as `raw_json` only (+ synthetic id=0) — archive-style stage.
fn ingest_jshift_raw_only(
    pages: &[(u32, &[u8])],
    schema: Arc<Schema>,
    out: Option<&Path>,
) -> Sample {
    let t0 = Instant::now();
    let rows_hint: usize = pages.len() * 64;
    let raw_hint: usize = pages.iter().map(|(_, b)| b.len()).sum();
    let mut b = StageBuilders::with_capacity(rows_hint, raw_hint);

    for &(page, bytes) in pages {
        let doc = TypedDocRef::from_slice(bytes);
        doc.each_with("products", |elem| {
            let raw = std::str::from_utf8(elem).expect("utf8 product");
            b.push(page, 0, "", "", "", "", raw);
            Ok(())
        })
        .expect("jshift raw only");
    }

    let (batch, n) = b.finish(schema.clone());
    let parquet_bytes = match out {
        Some(p) => write_parquet(p, schema, &batch),
        None => write_parquet_mem(schema, &batch),
    };
    Sample {
        ns: t0.elapsed().as_nanos() as u64,
        rows: n,
        parquet_bytes,
    }
}

/// Suboptimal (but ergonomic) JsonView card + raw span.
fn ingest_jshift_view(
    pages: &[(u32, &[u8])],
    schema: Arc<Schema>,
    out: Option<&Path>,
) -> Sample {
    let t0 = Instant::now();
    let rows_hint: usize = pages.len() * 64;
    let raw_hint: usize = pages.iter().map(|(_, b)| b.len()).sum();
    let mut b = StageBuilders::with_capacity(rows_hint, raw_hint);

    for &(page, bytes) in pages {
        let doc = TypedDocRef::from_slice(bytes);
        doc.each_with("products", |elem| {
            let row = ProductCard::read_from(elem)?;
            let raw = std::str::from_utf8(elem).expect("utf8");
            b.push(
                page,
                row.id,
                &row.title,
                &row.handle,
                &row.vendor,
                &row.product_type,
                raw,
            );
            Ok(())
        })
        .expect("jshift view");
    }

    let (batch, n) = b.finish(schema.clone());
    let parquet_bytes = match out {
        Some(p) => write_parquet(p, schema, &batch),
        None => write_parquet_mem(schema, &batch),
    };
    Sample {
        ns: t0.elapsed().as_nanos() as u64,
        rows: n,
        parquet_bytes,
    }
}

/// Serde: sparse page cards **without** raw — then missing raw would be unfair.
/// Use RawValue products + second sparse parse (common pattern for “keep JSON”).
fn ingest_serde_rawvalue(
    pages: &[(u32, &[u8])],
    schema: Arc<Schema>,
    out: Option<&Path>,
) -> Sample {
    let t0 = Instant::now();
    let rows_hint: usize = pages.len() * 64;
    let raw_hint: usize = pages.iter().map(|(_, b)| b.len()).sum();
    let mut b = StageBuilders::with_capacity(rows_hint, raw_hint);

    for &(page, bytes) in pages {
        let page_doc: SerPageRaw = serde_json::from_slice(bytes).expect("serde raw page");
        for rv in page_doc.products {
            let card: SerCard = serde_json::from_str(rv.get()).expect("serde card");
            b.push(
                page,
                card.id,
                &card.title,
                &card.handle,
                &card.vendor,
                &card.product_type,
                rv.get(),
            );
        }
    }

    let (batch, n) = b.finish(schema.clone());
    let parquet_bytes = match out {
        Some(p) => write_parquet(p, schema, &batch),
        None => write_parquet_mem(schema, &batch),
    };
    Sample {
        ns: t0.elapsed().as_nanos() as u64,
        rows: n,
        parquet_bytes,
    }
}

/// Serde sparse cards only + **re-serialize** card as raw_json (loses variants!).
/// Shows the trap: “raw_json” that is not the original object.
fn ingest_serde_card_only_fake_raw(
    pages: &[(u32, &[u8])],
    schema: Arc<Schema>,
    out: Option<&Path>,
) -> Sample {
    let t0 = Instant::now();
    let rows_hint: usize = pages.len() * 64;
    let mut b = StageBuilders::with_capacity(rows_hint, rows_hint * 128);

    for &(page, bytes) in pages {
        let page_doc: SerPageCards = serde_json::from_slice(bytes).expect("serde cards");
        for card in page_doc.products {
            let fake_raw = serde_json::to_string(&serde_json::json!({
                "id": card.id,
                "title": card.title,
                "handle": card.handle,
                "vendor": card.vendor,
                "product_type": card.product_type,
            }))
            .unwrap();
            b.push(
                page,
                card.id,
                &card.title,
                &card.handle,
                &card.vendor,
                &card.product_type,
                &fake_raw,
            );
        }
    }

    let (batch, n) = b.finish(schema.clone());
    let parquet_bytes = match out {
        Some(p) => write_parquet(p, schema, &batch),
        None => write_parquet_mem(schema, &batch),
    };
    Sample {
        ns: t0.elapsed().as_nanos() as u64,
        rows: n,
        parquet_bytes,
    }
}

/// `serde_json::Value` tree + field index + `to_string` for raw (DOM baseline).
fn ingest_serde_value(
    pages: &[(u32, &[u8])],
    schema: Arc<Schema>,
    out: Option<&Path>,
) -> Sample {
    let t0 = Instant::now();
    let rows_hint: usize = pages.len() * 64;
    let raw_hint: usize = pages.iter().map(|(_, b)| b.len()).sum();
    let mut b = StageBuilders::with_capacity(rows_hint, raw_hint);

    for &(page, bytes) in pages {
        let v: serde_json::Value = serde_json::from_slice(bytes).expect("value");
        let products = v["products"].as_array().expect("products");
        for prod in products {
            let id = prod["id"].as_u64().unwrap_or(0);
            let title = prod["title"].as_str().unwrap_or("");
            let handle = prod["handle"].as_str().unwrap_or("");
            let vendor = prod["vendor"].as_str().unwrap_or("");
            let ptype = prod["product_type"].as_str().unwrap_or("");
            let raw = prod.to_string();
            b.push(page, id, title, handle, vendor, ptype, &raw);
        }
    }

    let (batch, n) = b.finish(schema.clone());
    let parquet_bytes = match out {
        Some(p) => write_parquet(p, schema, &batch),
        None => write_parquet_mem(schema, &batch),
    };
    Sample {
        ns: t0.elapsed().as_nanos() as u64,
        rows: n,
        parquet_bytes,
    }
}

// ─── Timing helpers ──────────────────────────────────────────────────────────

fn mean_sample(iters: usize, mut f: impl FnMut() -> Sample) -> Sample {
    for _ in 0..WARMUP {
        let _ = f();
    }
    let mut total_ns = 0u64;
    let mut last = Sample {
        ns: 0,
        rows: 0,
        parquet_bytes: 0,
    };
    for _ in 0..iters {
        last = f();
        total_ns += last.ns;
    }
    Sample {
        ns: total_ns / iters as u64,
        rows: last.rows,
        parquet_bytes: last.parquet_bytes,
    }
}

fn fmt_time(ns: u64) -> String {
    let ns = ns as f64;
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

fn thr_mbs(in_bytes: u64, ns: u64) -> f64 {
    if ns == 0 {
        return 0.0;
    }
    (in_bytes as f64) / (ns as f64 / 1e9) / (1024.0 * 1024.0)
}

fn row(name: &str, s: &Sample, in_bytes: u64, baseline_ns: Option<u64>) {
    let vs = match baseline_ns {
        Some(b) if s.ns > 0 => format!("{:.2}×", b as f64 / s.ns as f64),
        _ => "—".into(),
    };
    println!(
        "  {:<46} {:>10}  rows {:>6}  pq {:>10}  {:>7.1} MiB/s  vs_base {:>6}",
        name,
        fmt_time(s.ns),
        s.rows,
        fmt_bytes(s.parquet_bytes),
        thr_mbs(in_bytes, s.ns),
        vs
    );
}

fn out_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/json_parquet_stage_bench")
}

// ─── Main ────────────────────────────────────────────────────────────────────

fn main() {
    println!("jshift JSON → Parquet stage table bench (small / medium / large)\n");
    println!("Stage schema: page, id, title, handle, vendor, product_type, raw_json");
    println!("Always keeps full product JSON in raw_json (except the deliberate 'fake raw' trap).\n");

    let schema = Arc::new(stage_schema());
    let root = out_root();
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("mkdir");

    for scale in SCALES {
        let corpus = make_corpus(scale);
        let page_refs: Vec<(u32, &[u8])> =
            corpus.iter().map(|(p, b)| (*p, b.as_slice())).collect();
        let in_bytes: u64 = corpus.iter().map(|(_, b)| b.len() as u64).sum();
        let n_prod = scale.pages as usize * scale.products_per_page;

        println!(
            "══ {} ── {} pages × {} products  noise~{}B/product  input {}  ({} products)\n",
            scale.name,
            scale.pages,
            scale.products_per_page,
            scale.noise_per_product,
            fmt_bytes(in_bytes),
            n_prod
        );

        let dir = root.join(scale.name);
        fs::create_dir_all(&dir).unwrap();

        // Memory (encode+parquet to Vec) — fair CPU/throughput without fsync noise.
        println!("  [memory: decode → Arrow batch → Snappy Parquet buffer]");
        let base = mean_sample(ITERS, || ingest_jshift_span(&page_refs, schema.clone(), None));
        row(
            "jshift span+find (5 fields+raw) → pq",
            &base,
            in_bytes,
            None,
        );

        let s = mean_sample(ITERS, || {
            ingest_jshift_early_id_title(&page_refs, schema.clone(), None)
        });
        row(
            "jshift early id+title+raw → pq",
            &s,
            in_bytes,
            Some(base.ns),
        );

        let s = mean_sample(ITERS, || {
            ingest_jshift_raw_only(&page_refs, schema.clone(), None)
        });
        row("jshift raw_json spans only → pq", &s, in_bytes, Some(base.ns));

        let s = mean_sample(ITERS, || ingest_jshift_view(&page_refs, schema.clone(), None));
        row("jshift JsonView card+raw → pq", &s, in_bytes, Some(base.ns));

        let s = mean_sample(ITERS, || {
            ingest_serde_rawvalue(&page_refs, schema.clone(), None)
        });
        row(
            "serde RawValue + re-parse card → pq",
            &s,
            in_bytes,
            Some(base.ns),
        );

        let s = mean_sample(ITERS, || {
            ingest_serde_card_only_fake_raw(&page_refs, schema.clone(), None)
        });
        row(
            "serde sparse + FAKE raw_json → pq",
            &s,
            in_bytes,
            Some(base.ns),
        );

        let s = mean_sample(ITERS, || ingest_serde_value(&page_refs, schema.clone(), None));
        row("serde Value DOM → pq", &s, in_bytes, Some(base.ns));

        // Disk land — fewer iters (fsync noise).
        println!("  [disk: .parquet + fsync, 3 iters]");
        let disk_iters = 3usize;
        let p = dir.join("jshift_span.parquet");
        let s = mean_sample(disk_iters, || {
            ingest_jshift_span(&page_refs, schema.clone(), Some(&p))
        });
        row("jshift span → disk", &s, in_bytes, None);

        let p = dir.join("jshift_early.parquet");
        let s = mean_sample(disk_iters, || {
            ingest_jshift_early_id_title(&page_refs, schema.clone(), Some(&p))
        });
        row("jshift early → disk", &s, in_bytes, None);

        let p = dir.join("serde_rawvalue.parquet");
        let s = mean_sample(disk_iters, || {
            ingest_serde_rawvalue(&page_refs, schema.clone(), Some(&p))
        });
        row("serde RawValue → disk", &s, in_bytes, None);

        let p = dir.join("serde_value.parquet");
        let s = mean_sample(disk_iters, || {
            ingest_serde_value(&page_refs, schema.clone(), Some(&p))
        });
        row("serde Value → disk", &s, in_bytes, None);

        println!();
    }

    println!("── Reading the scores ──────────────────────────────────────────");
    println!("  • vs_base > 1 means faster than jshift 5-field span path.");
    println!("  • FAKE raw_json drops variants/images — not a valid full-fidelity stage.");
    println!("  • serde RawValue+reparse: two passes, but each pass is a tight tokenizer.");
    println!("  • jshift 5× find_value: restarts object scan per key (honest limit today).");
    println!("  • jshift early id+title: stops before fat body — where path engines shine.");
    println!("  • jshift raw_only: split array to row-per-product JSON without field decode.");
    println!("  • Throughput MiB/s = input JSON bytes / wall time.");
    println!("\nArtifacts: {}", root.display());
    println!("Re-run: cargo run --release --example json_parquet_stage_bench --features derive");
}
