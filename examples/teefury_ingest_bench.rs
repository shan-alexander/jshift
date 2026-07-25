//! Live TeeFury catalog ingest: pages 1..=10 → listing cards (no variants).
//!
//! Typical pipeline:
//! 1. GET `https://teefury.com/products.json?page=N` (Shopify shape)
//! 2. Project each product to a **thin card** (id / title / handle / vendor /
//!    product_type) — drop `body_html`, `variants[]`, `images[]`, `options[]`
//! 3. Fold a checksum over cards (stand-in for “write to DB / search index”)
//!
//! Compares **jshift** (path `JsonView` / multi-page stream / JMESPath project)
//! vs **serde_json** (sparse card struct vs full product tree).
//!
//! ```sh
//! # Live fetch pages 1–10 (cached under benches/data/), then bench:
//! cargo run --release --example teefury_ingest_bench --features derive
//!
//! # Reuse fixtures only (no network):
//! TEEFURY_OFFLINE=1 cargo run --release --example teefury_ingest_bench --features derive
//!
//! # Force re-fetch even if cache exists:
//! TEEFURY_REFRESH=1 cargo run --release --example teefury_ingest_bench --features derive
//! ```
//!
//! Pages land in `benches/data/teefury_products_p{N}.json` (gitignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use jshift::{
    for_each_page_item_raw, for_each_page_items, project, project_jmespath, JsonView, ObjectBuilder,
    ProjectPlan, ProjectStyle, ViewList,
};
use serde::Deserialize;

const PAGES: u32 = 10;
const WARMUP: usize = 2;
const ITERS: usize = 12;
const UA: &str = "jshift-teefury-ingest-bench/0.7 (+https://github.com/shan-alexander/jshift)";
const BASE: &str = "https://teefury.com/products.json";

// ─── Cards ───────────────────────────────────────────────────────────────────

/// Listing card: the fields a catalog index actually needs.
/// Fat Shopify tails (`body_html`, `variants`, `images`, `options`) are never named.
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

/// Even thinner — id + title only (common “sidebar / typeahead” projection).
#[derive(Debug, Clone, JsonView)]
struct IdTitleCard {
    #[json(path = "id")]
    id: u64,
    #[json(path = "title")]
    title: String,
}

/// serde sparse card: same fields; unknown keys still tokenized+skipped by serde.
#[derive(Debug, Deserialize)]
struct SerCard {
    id: u64,
    title: String,
    handle: String,
    vendor: String,
    product_type: String,
}

#[derive(Debug, Deserialize)]
struct SerCardPage {
    products: Vec<SerCard>,
}

/// Full product — what teams often deserialize “just in case”, then map to a card.
#[derive(Debug, Deserialize)]
struct SerFullProduct {
    id: u64,
    title: String,
    handle: String,
    #[allow(dead_code)]
    body_html: String,
    vendor: String,
    product_type: String,
    #[allow(dead_code)]
    tags: Vec<String>,
    #[allow(dead_code)]
    variants: Vec<serde_json::Value>,
    #[allow(dead_code)]
    images: Vec<serde_json::Value>,
    #[allow(dead_code)]
    options: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct SerFullPage {
    products: Vec<SerFullProduct>,
}

// ─── Timing helpers ──────────────────────────────────────────────────────────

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
        "  {:<56}  jshift {:>12}   serde {:>12}   serde/jshift {:>8}",
        name,
        fmt_time(j),
        fmt_time(s),
        ratio(s, j)
    );
}

fn fold_card(acc: &mut u64, id: u64, title: &str, handle: &str, vendor: &str, pt: &str) {
    *acc = acc
        .wrapping_add(id)
        .wrapping_add(title.len() as u64)
        .wrapping_add(handle.len() as u64)
        .wrapping_add(vendor.len() as u64)
        .wrapping_add(pt.len() as u64);
}

// ─── Fetch / cache ───────────────────────────────────────────────────────────

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("benches/data")
}

fn page_path(dir: &Path, page: u32) -> PathBuf {
    dir.join(format!("teefury_products_p{page}.json"))
}

fn fetch_page(dir: &Path, page: u32) -> Result<Vec<u8>, String> {
    let dest = page_path(dir, page);
    let offline = std::env::var_os("TEEFURY_OFFLINE").is_some();
    let refresh = std::env::var_os("TEEFURY_REFRESH").is_some();

    if dest.is_file() && !refresh {
        return fs::read(&dest).map_err(|e| format!("read {}: {e}", dest.display()));
    }
    if offline {
        return Err(format!(
            "missing {} (TEEFURY_OFFLINE set; run without it or ./scripts/fetch_teefury.sh {PAGES})",
            dest.display()
        ));
    }

    fs::create_dir_all(dir).map_err(|e| format!("mkdir: {e}"))?;
    let url = format!("{BASE}?page={page}");
    eprintln!("GET {url} -> {}", dest.display());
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
        .map_err(|e| format!("curl spawn: {e}"))?;
    if !status.success() {
        return Err(format!("curl failed for page {page}: {status}"));
    }
    // Be polite to the origin between pages.
    std::thread::sleep(std::time::Duration::from_millis(350));
    fs::read(&dest).map_err(|e| format!("read after fetch {}: {e}", dest.display()))
}

fn load_pages() -> Result<Vec<Vec<u8>>, String> {
    let dir = data_dir();
    let mut pages = Vec::with_capacity(PAGES as usize);
    for p in 1..=PAGES {
        let bytes = fetch_page(&dir, p)?;
        if bytes.len() < 1_000 {
            return Err(format!(
                "page {p} too small ({} bytes) — not a real catalog page?",
                bytes.len()
            ));
        }
        pages.push(bytes);
    }
    Ok(pages)
}

// ─── Ingest paths ────────────────────────────────────────────────────────────

fn jshift_view_cards(pages: &[&[u8]]) -> (usize, u64) {
    let mut n = 0usize;
    let mut acc = 0u64;
    for_each_page_items::<ProductCard, _, _, _>(pages.iter().copied(), "products", |_pos, row| {
        n += 1;
        fold_card(
            &mut acc,
            row.id,
            &row.title,
            &row.handle,
            &row.vendor,
            &row.product_type,
        );
        Ok(())
    })
    .expect("jshift ProductCard");
    (n, acc)
}

fn jshift_id_title(pages: &[&[u8]]) -> (usize, u64) {
    let mut n = 0usize;
    let mut acc = 0u64;
    for_each_page_items::<IdTitleCard, _, _, _>(pages.iter().copied(), "products", |_pos, row| {
        n += 1;
        acc = acc
            .wrapping_add(row.id)
            .wrapping_add(row.title.len() as u64);
        Ok(())
    })
    .expect("jshift IdTitleCard");
    (n, acc)
}

fn jshift_raw_then_view(pages: &[&[u8]]) -> (usize, u64) {
    let mut n = 0usize;
    let mut acc = 0u64;
    for_each_page_item_raw(pages.iter().copied(), "products", |_pos, raw| {
        let row = ProductCard::read_from(raw).expect("card from raw span");
        n += 1;
        fold_card(
            &mut acc,
            row.id,
            &row.title,
            &row.handle,
            &row.vendor,
            &row.product_type,
        );
        Ok(())
    })
    .expect("raw stream");
    (n, acc)
}

fn jshift_jmespath_cards(pages: &[&[u8]]) -> (usize, u64, usize) {
    let expr =
        "products[*].{id: id, title: title, handle: handle, vendor: vendor, product_type: product_type}";
    let mut n = 0usize;
    let mut acc = 0u64;
    let mut out_bytes = 0usize;
    for p in pages {
        let out = project_jmespath(p, expr).expect("jmespath");
        out_bytes += out.len();
        // Projected result is a bare array of cards — fold via ViewList.
        let list = ViewList::<ProductCard>::from_array_bytes(&out).expect("card array");
        list.each(|row| {
            n += 1;
            fold_card(
                &mut acc,
                row.id,
                &row.title,
                &row.handle,
                &row.vendor,
                &row.product_type,
            );
            Ok(())
        })
        .expect("fold cards");
    }
    (n, acc, out_bytes)
}

fn jshift_project_plan_emit(pages: &[&[u8]], plan: &ProjectPlan) -> (usize, usize) {
    let mut products = 0usize;
    let mut out_bytes = 0usize;
    for p in pages {
        let out = project(p, plan).expect("project");
        out_bytes += out.len();
        let v: serde_json::Value = serde_json::from_slice(&out).expect("parse project");
        products += v.as_array().map(|a| a.len()).unwrap_or(0);
    }
    (products, out_bytes)
}

fn jshift_emit_ndjson_cards(pages: &[&[u8]]) -> (usize, usize, u64) {
    let mut n = 0usize;
    let mut out_len = 0usize;
    let mut acc = 0u64;
    let mut buf = Vec::with_capacity(64 * 1024);
    for_each_page_items::<ProductCard, _, _, _>(pages.iter().copied(), "products", |_pos, row| {
        buf.clear();
        let line = ObjectBuilder::with_capacity(256)
            .field("id", &row.id)
            .field("title", &row.title)
            .field("handle", &row.handle)
            .field("vendor", &row.vendor)
            .field("product_type", &row.product_type)
            .finish();
        buf.extend_from_slice(&line);
        buf.push(b'\n');
        out_len += buf.len();
        n += 1;
        fold_card(
            &mut acc,
            row.id,
            &row.title,
            &row.handle,
            &row.vendor,
            &row.product_type,
        );
        Ok(())
    })
    .expect("ndjson emit");
    (n, out_len, acc)
}

fn serde_sparse_cards(pages: &[&[u8]]) -> (usize, u64) {
    let mut n = 0usize;
    let mut acc = 0u64;
    for p in pages {
        let page: SerCardPage = serde_json::from_slice(p).expect("serde sparse");
        for row in page.products {
            n += 1;
            fold_card(
                &mut acc,
                row.id,
                &row.title,
                &row.handle,
                &row.vendor,
                &row.product_type,
            );
        }
    }
    (n, acc)
}

fn serde_full_then_card(pages: &[&[u8]]) -> (usize, u64) {
    let mut n = 0usize;
    let mut acc = 0u64;
    for p in pages {
        let page: SerFullPage = serde_json::from_slice(p).expect("serde full");
        for row in page.products {
            n += 1;
            fold_card(
                &mut acc,
                row.id,
                &row.title,
                &row.handle,
                &row.vendor,
                &row.product_type,
            );
        }
    }
    (n, acc)
}

fn serde_value_map_cards(pages: &[&[u8]]) -> (usize, u64) {
    let mut n = 0usize;
    let mut acc = 0u64;
    for p in pages {
        let v: serde_json::Value = serde_json::from_slice(p).expect("value");
        let products = v["products"].as_array().expect("products");
        for prod in products {
            n += 1;
            let id = prod["id"].as_u64().unwrap_or(0);
            let title = prod["title"].as_str().unwrap_or("");
            let handle = prod["handle"].as_str().unwrap_or("");
            let vendor = prod["vendor"].as_str().unwrap_or("");
            let pt = prod["product_type"].as_str().unwrap_or("");
            fold_card(&mut acc, id, title, handle, vendor, pt);
        }
    }
    (n, acc)
}

fn serde_emit_ndjson_cards(pages: &[&[u8]]) -> (usize, usize, u64) {
    let mut n = 0usize;
    let mut out_len = 0usize;
    let mut acc = 0u64;
    for p in pages {
        let page: SerCardPage = serde_json::from_slice(p).expect("serde sparse");
        for row in page.products {
            let line = serde_json::json!({
                "id": row.id,
                "title": row.title,
                "handle": row.handle,
                "vendor": row.vendor,
                "product_type": row.product_type,
            });
            let bytes = serde_json::to_vec(&line).expect("encode");
            out_len += bytes.len() + 1; // + newline
            n += 1;
            fold_card(
                &mut acc,
                row.id,
                &row.title,
                &row.handle,
                &row.vendor,
                &row.product_type,
            );
        }
    }
    (n, out_len, acc)
}

// ─── Main ────────────────────────────────────────────────────────────────────

fn main() {
    println!("jshift TeeFury catalog ingest bench (pages 1..={PAGES})\n");
    println!("fetch / cache under benches/data/teefury_products_p{{N}}.json …");

    let pages = match load_pages() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    let page_refs: Vec<&[u8]> = pages.iter().map(|p| p.as_slice()).collect();
    let total_bytes: usize = pages.iter().map(|p| p.len()).sum();
    let (n0, acc0) = jshift_view_cards(&page_refs);
    let (n_s, acc_s) = serde_sparse_cards(&page_refs);
    assert_eq!(n0, n_s, "product count mismatch jshift vs serde");
    assert_eq!(acc0, acc_s, "fold checksum mismatch (card fields differ?)");

    println!(
        "loaded {PAGES} pages · {:.2} MiB total · {n0} products · fold={acc0}\n",
        total_bytes as f64 / (1024.0 * 1024.0)
    );

    // Correctness: full serde path should agree on card fold.
    let (n_f, acc_f) = serde_full_then_card(&page_refs);
    assert_eq!(n_f, n0);
    assert_eq!(acc_f, acc0);

    // ── Timings ────────────────────────────────────────────────────────────
    println!("Ingest: stream products → listing card (no variants/images/body)\n");

    let j_view = mean_ns(ITERS, || {
        std::hint::black_box(jshift_view_cards(&page_refs));
    });
    let j_thin = mean_ns(ITERS, || {
        std::hint::black_box(jshift_id_title(&page_refs));
    });
    let j_raw = mean_ns(ITERS, || {
        std::hint::black_box(jshift_raw_then_view(&page_refs));
    });
    let s_sparse = mean_ns(ITERS, || {
        std::hint::black_box(serde_sparse_cards(&page_refs));
    });
    let s_full = mean_ns(ITERS, || {
        std::hint::black_box(serde_full_then_card(&page_refs));
    });
    let s_value = mean_ns(ITERS, || {
        std::hint::black_box(serde_value_map_cards(&page_refs));
    });

    row(
        &format!("view ProductCard ({n0} products)"),
        j_view,
        s_sparse,
    );
    row(
        &format!("view IdTitle only ({n0} products)"),
        j_thin,
        s_sparse,
    );
    row("raw span → ProductCard", j_raw, s_sparse);
    row(
        "ProductCard vs serde FULL product tree",
        j_view,
        s_full,
    );
    row(
        "ProductCard vs serde Value + index",
        j_view,
        s_value,
    );

    // JMESPath project (emit cards as JSON) — compare emit+fold
    let j_jm = mean_ns(ITERS, || {
        std::hint::black_box(jshift_jmespath_cards(&page_refs));
    });
    // serde: sparse deserialize + re-encode cards (typical “map then write”)
    let s_map_emit = mean_ns(ITERS, || {
        std::hint::black_box(serde_emit_ndjson_cards(&page_refs));
    });
    row(
        "JMESPath project cards + fold  vs  serde map→json",
        j_jm,
        s_map_emit,
    );

    let plan = ProjectPlan::from_jmespath(
        "products[*].{id: id, title: title, handle: handle, vendor: vendor, product_type: product_type}",
    )
    .unwrap()
    .style(ProjectStyle::Compact);
    let j_plan = mean_ns(ITERS, || {
        std::hint::black_box(jshift_project_plan_emit(&page_refs, &plan));
    });
    row(
        "ProjectPlan emit card array  vs  serde sparse",
        j_plan,
        s_sparse,
    );
    row(
        "ProjectPlan emit cards  vs  serde FULL tree",
        j_plan,
        s_full,
    );

    // End-to-end: decode + emit NDJSON cards (ingest → outbound stream)
    let j_nd = mean_ns(ITERS, || {
        std::hint::black_box(jshift_emit_ndjson_cards(&page_refs));
    });
    let s_nd = mean_ns(ITERS, || {
        std::hint::black_box(serde_emit_ndjson_cards(&page_refs));
    });
    row("decode + emit NDJSON cards", j_nd, s_nd);

    // Size story (one-shot)
    let (proj_n, card_bytes) = jshift_project_plan_emit(&page_refs, &plan);
    let (_, nd_len, _) = jshift_emit_ndjson_cards(&page_refs);
    println!("\nPayload shape (ingest projection)");
    println!(
        "  input pages:     {total_bytes} bytes ({:.2} MiB)",
        total_bytes as f64 / (1024.0 * 1024.0)
    );
    println!(
        "  card array JSON: {card_bytes} bytes ({:.1}% of input, {proj_n} cards)",
        card_bytes as f64 / total_bytes as f64 * 100.0
    );
    println!(
        "  NDJSON cards:    {nd_len} bytes ({:.1}% of input)",
        nd_len as f64 / total_bytes as f64 * 100.0
    );
    println!("  products:        {n0} across {PAGES} pages");

    println!("\nNotes");
    println!("  • Live TeeFury Shopify `products.json` pages 1..={PAGES} (HTTP GET, disk-cached).");
    println!("  • Listing card = id/title/handle/vendor/product_type — no variants/images/body.");
    println!("  • serde sparse: named card fields only (still full-page tokenize+skip).");
    println!("  • serde FULL: materializes variants/images as Value — common over-fetch.");
    println!("  • ProjectPlan / JMESPath emit is the strong jshift path on this corpus.");
    println!("  • Timed section is pure CPU over cached buffers (fetch not included).");
    println!("  • Re-run: cargo run --release --example teefury_ingest_bench --features derive");
}
