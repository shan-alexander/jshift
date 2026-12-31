# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed
- Compact and Pretty projections with `MissingPolicy::Error` now check that
  every selected key was found, as PreserveSource does. Repeated keys no longer
  hide a missing selected key, and no longer cause a false `PathNotFound` when
  all selected keys are present.

## [0.8.0] - 2026-12-30

Strict mode, escaped-key lookups, stack-safety and JSON-validity fixes, and
faster scans since 0.7.0.

### Fixed
- `project_paths` field lists (and plans from `ProjectPlan::from_paths`) keep keys
  written with escapes by their plain spelling, as path lookups do: `project_paths`
  on `{"\\u0061": 1}` with `["a"]` now gives `{"\\u0061":1}` instead of `{}`.
  A key that matches byte for byte still wins. Compact, PreserveSource, Pretty,
  indexed projection and `MissingPolicy::Error` all follow the same rule.
  With `MissingPolicy::Error`, repeated escaped spellings of one selected key
  count as that one key.
- Deep JSON paths in `find_value`, `mutate_value` and `IndexedDocument::find`
  no longer recurse on path length, so arbitrarily deep paths cannot overflow the
  stack.
- `parse_jmespath_expr` and `select_from_project_path` refuse expressions or
  projection paths nested more than 128 levels deep with `LimitExceeded` instead
  of overflowing the stack while parsing, dropping, or evaluating.
- JMESPath `merge` writes a key once when more than one of its objects has it,
  with the value from the last object that has it, as the JMESPath spec says.
  It used to write the key once per object, and because jshift reads the first
  of two duplicate keys, looking up `.a` on the result of merging `{"a": 1}` and `{"a": 2}` gave `1`.
  The key stays where it first appeared. Keys that are spelled differently but
  are the same key once decoded, such as `"a"` and `"\u0061"`, count as one
  key and are written in the spelling without escapes when there is one.
- JMESPath compares values by what they mean, not by how they are written.
  `==`, `!=`, `<` and the like, `contains`, `sort`, `sort_by`, `max`, `min`, `max_by`,
  `min_by` and `group_by` treat `"caf\u00e9"` and `"café"` as the same text, `1` and
  `1.0` as the same number (also inside arrays and objects), and integers above
  2^53 as different when their digits differ. A filter such as `[?name == 'café']`
  used to skip rows that spelled the name with escapes.
- JMESPath `contains(text, '')` is `true`; it used to panic. Comparing two deeply
  nested values no longer overflows the stack, which aborted the whole process.
- JMESPath `reverse` returned `""` for text outside ASCII and scrambled escapes.
  `length`, `join`, `max`, `min`, `starts_with`, `ends_with` and `contains` took
  escaped emoji (`"\ud83d\ude00"`) for twelve characters, and `to_number` gave
  `null` for digits written as escapes.
- A deeply nested document no longer overflows the stack, which aborted the whole
  process, in `check_depth`, `check_document` and `measure_depth` (with a high or no
  limit) or in `validate_unique_keys_deep`. None of them recurse any more, and
  `validate_unique_keys_deep` reads the document once instead of once per level.
  If several keys repeat, it now names the first in document order, and it refuses
  some documents with mismatched brackets that it used to accept.
- `merge_patch` and `merge_patch_at` refuse a patch whose objects nest more than 128
  levels deep with `LimitExceeded` instead of overflowing the stack.
- Infinite and NaN `f32`/`f64` values are written as `null`, as in `serde_json`.
  They used to be written as `inf` and `NaN`, which made the document invalid.
  JMESPath results that overflow (`sum`, `avg`, `abs`, ...) are `null` too.
- Reading a number accepts only JSON numbers. `+5`, `007`, `.5`, `5.`, `inf` and
  `NaN` used to be read, and `1e400` became infinity; they are now refused, and
  JMESPath `to_number` gives `null` for such text instead of copying it out.
- `from_json_string` and `String` reads refuse `"\u+041"`, which was read as `"A"`.
- `merge_patch`, `merge_patch_at` and `merge_object_shallow` leave the document
  unchanged when they return an error. A patch that was broken part way through
  (or a broken document) used to be applied up to that point: `[1,2]` became `{}`.
- `merge_patch` no longer erases a document that starts with whitespace. It took
  the first byte for the root value, saw no `{`, and replaced everything with
  `{}` before merging.
- Edits on the root value (`append_to_array`, `upsert_object_key`,
  `merge_object_shallow`, `rename_key`, `array_len`, `IndexedDocument::index_array`
  and others with an empty path) work when there is whitespace around the
  document, such as the newline at the end of a file. They used to fail with
  `TypeMismatch` or `InvalidJsonSyntax`. An empty path now means the root value
  alone, so `find_value` returns it trimmed and `mutate_value` keeps the
  whitespace around it.
- `upsert_at_path` with a path it cannot create (`"a.b[0]"` when `a` is missing)
  no longer leaves half-made parents behind; the document stays as it was.
- A malformed path (`"a[x]"`, `"a[-1]"`, `"a[0"`, `"["`) no longer acts on the
  parent: `parse_path` dropped the bad segment, so `mutate_value` replaced all
  of `a`, or with `"["` the whole document. Such paths now match nothing
  (`PathNotFound`).
- `IndexedDocument` object indexes (`ObjectKeyIndex`) and `IndexedMapView` took
  the last of two duplicate keys, while `find_value` and `MapView` take the
  first. They now all take the first.
- `ObjectKeyIndex::get`, `check_duplicate_keys*`, `validate_unique_keys*`,
  `object_key_wins`, `deny_unknown_keys*` and `validate_closed` treat `"\u0061"`
  and `"a"` as the same key. Duplicate checks now report such pairs, and closed
  validation accepts an allowed key written with escapes instead of failing with
  `Decode`.
- The crate builds on its stated minimum, Rust 1.85, again: `let` chains in
  projection code are now nested `if`s.
- `cargo clippy -- -D warnings` and `cargo doc` with `-D warnings` pass, with
  and without default features (broken intra-doc links; examples that need
  `derive` now declare it).
- JMESPath field access finds keys written with escapes by their plain spelling,
  as path lookups already did: `a`, `a.b`, `{x: a}`, `[a, b]`, projections and filters
  now read `{"\u0061": 1}`. A key that matches byte for byte still wins, then the
  first escaped one.
- JMESPath multi-select objects such as `{x: a, y: b}` use the first value of a
  repeated key, as single field access and indexed projection do, and count that
  key once. A repeated key used to replace the first value and stop the scan too
  early, so later fields that exist came out as `null` (or `PathNotFound` with
  `MissingPolicy::Error`).

### Performance
- Building a structural index classifies 64 bytes at a time, and building array
  and object side-tables (and iterating indexed arrays) continues from the previous
  position in that index instead of searching it again for every element. The
  indexes and errors are unchanged.
- JMESPath `sort_by` no longer compares every pair of keys before sorting (3,000 rows:
  54 ms to 2.3 ms), and `sort` reads each value once (20,000 numbers: 27 ms to 5 ms).
- `merge_patch` and `merge_object_shallow` scan each object once and move each byte
  at most once, instead of once per key. Naming 100 of 1000 members is about 100
  times faster; a one-key patch is up to four times faster.
- Skipping long objects, arrays and strings is about three times faster (64-byte
  blocks, safe Rust), which speeds up finding or editing anything that comes
  after them. Short containers are scanned as before.
- Replacing a value with a much longer or shorter one moves the tail once
  instead of rotating it.

### Changed
- A merge patch that repeats a key uses only the last value. Two objects under
  the same key used to be merged one after the other.

### Added
- `mutate_values`: several edits in one call. Edits to keys of one object are
  found in a single scan, and every byte moves at most once.
- `cargo bench --bench grid`: when jshift is and is not the fastest choice.
- `ObjectBuilder::is_empty` and `ArrayBuilder::is_empty`.
- Opt-in strict mode: `validate_document` (full RFC 8259, depth and size
  limits), `find_value_strict`, `mutate_value_strict`, `upsert_at_path_strict`
  and `delete_key_strict`, which refuse invalid documents, invalid replacement
  values and duplicate keys on the path, leaving the buffer unchanged on error.
- A key written with escapes (`"\u0061"`) is now found by its plain spelling
  (`a`) by the path functions (find, mutate, delete, upsert, rename, merge),
  `MapView` and `IndexedDocument` path lookups, so upsert no longer adds a
  duplicate next to it. A byte-for-byte match still wins. Projection, indexed
  object lookup, duplicate-key checks and closed validation follow the same
  escaped-key rule (see Fixed).
- Docs: the default path functions now say that they do not validate and that
  they use the first of two duplicate keys.

### Notes
- Publish order: `jshift-derive` 0.8.0 first, then `jshift` 0.8.0.
- Behavior changes vs 0.7.0 include stricter JSON number/escape reads, malformed
  paths matching nothing, duplicate-key first-wins in indexed lookups, and
  merge-patch last-value / all-or-nothing edits.

## [0.7.0] - 2026-07-22

Ecosystem bridges, full enum tagging styles, multi-file JSON, and product API guide.

### Added
- **API guide** (`jshift::api_guide`): when to use path/`each_with` vs `JsonView`
  vs project vs raw land vs bridges; Arrow/Parquet hand-off (rows = your builders).
- **Feature `serde`:** [`AsJshiftView<T>`] Deserialize via borrowed `&RawValue`
  (**zero-copy** for `from_str` / `from_slice`) + `JsonView::read_from`;
  Serialize via schema bytes; [`AsJshiftViewOwned`] for `Box<RawValue>` /
  `from_reader`; `from_value` / `to_value` / `from_raw_value` / `from_slice_view`.
- **Feature `axum`:** [`JshiftJson<T>`] / [`JshiftDoc`] `FromRequest` +
  `IntoResponse`; `JshiftJson` retains request body and **open**-writes on
  response (unknowns kept); `JshiftJson::new`/`closed` for schema-only cards;
  [`JshiftRejection`] JSON errors (415 / 400 / 422); case-insensitive
  `application/json` and `*+json`. Example: `examples/axum_jshift.rs`.
- **Externally tagged enums:** zero-copy tag hot path (`ExternalTag::tag_cow`);
  trailing-junk rejection; `read_external` mixed dispatch;
  `read_external_unit` / `peek_external_object` / `read_external_object` /
  `write_external_*` / `payload_as_view` / shape helpers.
- **Internal / adjacent / untagged enums:** free functions `read_internal` /
  `write_internal_*`, `read_adjacent` / `write_adjacent_*`, `read_untagged`,
  `read_tag_field`; derive `#[json(tag = "…")]` (internal),
  `#[json(tag, content)]` (adjacent), `#[json(untagged)]`.
- **`#[derive(JsonView)]` on enums:** unit → JSON string; newtype/struct →
  `{"Tag":payload}`; `#[json(rename = "...")]` on variants; mixed unit+object
  via `read_external`; flat top-level field keys.
- **Byte-level `#[json(flatten)]`:** child `JsonView` spreads into parent object
  (read same buffer / open write_into / schema emit via raw member copy);
  `ObjectBuilder::flatten_object` / `flatten_view`; `read_flattened` /
  `write_flattened` / `project_plan_with_flatten`; `Option` + multi-flatten.
- **Nested `JsonView` fields:** auto (or `#[json(nested)]`) at path —
  `{"meta":{…}}`; `read_view_at` / `write_view_at` / `Option` + null.
- **Map fields:** `HashMap`/`BTreeMap<String, V>` in derive; `MapView::collect_hashmap`,
  `read_hashmap_at` / `write_hashmap_at`.
- **Duplicate-key policy:** `DuplicateKeyPolicy` { First, Last, Error };
  First/Last return borrowed [`ObjectKeyReport`] (zero per-key `Vec` alloc;
  first/last spans only); Error + `validate_unique_keys` / `_deep` use a light
  unique-only scan; `object_key_wins` single-pass; `DuplicateKey` quote offsets.
- **Nested field ergonomics:** serde-like auto nested `JsonView`;
  `#[json(from_slice)]` for custom scalars; `JsonView` `on_unimplemented` diagnostic.
- **Open nested write:** `write_view_at` / derive `write_into` open-merge into the
  child span (preserve nested unknowns); `write_view_at_closed` for schema replace.
- **UI tests:** `tests/ui` trybuild for nested-missing-`JsonView` compile fail.
- **Multi-file / multi-page JSON:** `StreamPos`, `JsonlDecoder` (chunked JSONL),
  `for_each_jsonl_multi` / `for_each_jsonl_view_multi` / `read_jsonl_multi`,
  `for_each_page_items` / `for_each_page_array` / `for_each_page_doc` /
  `for_each_page_item_raw`; example `multi_json_bench` vs serde.
- **Live TeeFury ingest bench:** `examples/teefury_ingest_bench.rs` — GET
  `products.json?page=1..=10`, project listing cards (no variants) vs serde;
  README + `multi_json` rustdoc (≈3–6× vs full product tree; cards ~1.2% size).
- **Bronze land bench:** `examples/bronze_land_bench.rs` — pages 2–3 multi-file
  true raw (jshift-held) vs Arrow IPC WAL (payload + product rows + `raw_json`);
  body-in-RAM → write+fsync (dev-dep `arrow`).
- **JSON→Parquet stage bench:** `examples/json_parquet_stage_bench.rs` — small /
  medium / large synthetic catalogs; always `raw_json` column; jshift span/early/raw
  vs serde RawValue / Value / fake-raw trap (dev-dep `parquet`).
- **Bench:** `examples/v07_ecosystem_bench.rs`, `examples/flatten_bench.rs`,
  `examples/flatten_50mb_bench.rs` (~50 MiB flatten vs serde); README tables.

### Docs
- README: enum tagging table, multi-file / TeeFury / bronze / Parquet benches,
  “when to use what” pointers to `jshift::api_guide`.

### Notes
- Prefer native `JshiftJson` / `JsonView::read_from` over `AsJshiftView` when
  you control the stack (bridge has a RawValue tax on tiny payloads).
- Publish order: `jshift-derive` 0.7.0 first, then `jshift` 0.7.0.

## [0.6.0] - 2026-07-22

Typed-bytes epic: collections without a DOM, schema emit, merge patch, limits.

### Added
- **`NestedView`**: subtree as relative root (`nest`, `view_list`, `value_list`,
  `map`, `as_view` / `as_map`); `TypedDoc::nest`.
- **`MapView<T>` / `IndexedMapView`**: string-key object cursors; zero-alloc get
  for unescaped keys; `index()` for O(1) multi-get.
- **`CollectPolicy` / `Collected`**: stream | owned | projected; `ViewList::collect`,
  `collect_projected`, `each_field` / `collect_field`, `each_filtered`,
  `each_nested` / `each_nested_field` / `sum_*_u64`, `for_each_raw`.
- **`JsonView::to_schema_bytes` / `to_schema_doc` / `build_schema_bytes`**:
  schema-only emit; derive `to_schema_json()`; flat paths use single-pass
  `ObjectBuilder`.
- **`project_view_each` / `project_view_collect`**: stream array → `T: JsonView`.
- **RFC 7396 `merge_patch` / `merge_patch_at`**: null-deletes + recursive object
  merge; `TypedDoc::merge_patch`; `MutateOp::MergePatch`.
- **`Limits` / `check_document` / `check_depth` / `measure_depth`**: DoS depth/size
  guards (`Error::LimitExceeded`).
- **`JsonWriter::pretty(indent)`**: pretty emit without a `Value` tree.
- **Docs / benches:** README “Typed bytes epic” tables; `typed_doc_bench`,
  `v06_collections_bench`.

### Changed
- Collect paths are single-pass (`ArrayElems`); no intermediate span tables unless
  `index()` is requested.
- Nested schema emit still upserts then projects (correct for nested paths).

### Notes
- Lists stay streams by default; materialize only with an explicit collect policy.
- Full-card / full-catalog typed load can still lose to serde — sparse, open mutate,
  and indexed multi-get are the wins (see README tables).

## [0.5.0] - 2026-07-22

Typed document spine: hold bytes, decode paths on demand, stream arrays, mutate
exclusively — without `serde_json::Value`.

### Added
- **`JsonDoc` trait**: shared read surface (`get` / `get_opt` / `get_nullable` /
  `contains` / `presence` / `is_null` / `get_str` / `get_raw` / `get_at` /
  `get_pointer` / `view_at` / `root_kind` / `root_elems` / `elems` / `each_*` /
  `each_get` / `collect_each*`) for `TypedDoc`, `TypedDocRef`, `SharedDocument`,
  and `Vec<u8>`.
- **`TypedDoc` / `TypedMutator`**: owned buffer + exclusive mutate (`set` /
  `upsert` / `delete` / `set_at` / fluent `and_set` / `write_view`).
- **`TypedDocRef`**: borrowed read-only view.
- **`ViewList<T: JsonView>` / `ValueList<T>`**: array cursors with `len` / `get` /
  `iter` / `each` / `collect_owned` (lists are streams; `Vec` is explicit).
- **`IndexedViewList` / `IndexedValueList`**: `list.index()` — one array walk,
  then O(1) `get(i)` (span table only; still no `Vec<T>` until decode).
- **`ObjectEntries` / `ObjectEntry`**: DynObject cursor over key/value spans
  (`object_entries` / `object_entries_at`).
- **`ArrayElems`**: fallible raw element iterator.
- **`RootKind` / `Presence`**: root array|object|… and missing vs null vs value.
- **`RawJson`**: dynamic pocket (owned subtree bytes; `JsonDoc` + `FromJsonSlice`).
- **`ObjectBuilder` / `ArrayBuilder`**: build JSON without a `Value` tree;
  **in-place nesting** (single buffer, no nested alloc+copy); `field_opt` /
  `field_if` / `null_field` / `extend` / `finish_into`.
- **`JsonWriter`**: imperative encoder with fallible `key`/`value`/`begin_*`/
  `end_*` (loops, streaming records).
- **`object_from_iter` / `array_from_iter` / `build_object` / `build_array`**.
- **`TypedDoc::from_view`**: closed-ish emit from `JsonView` onto `{}`.
- **JSONL typed I/O:** `jsonl_docs` / `jsonl_docs_owned`, `write_jsonl_line` /
  `write_jsonl_views` / `write_jsonl_docs`, `for_each_jsonl_*`.
- **Batch mutate:** `MutateOp` / `BatchPlan` / `apply_ops` (set, upsert, delete,
  rename, merge-shallow); `TypedDoc::apply_ops`.
- **`rename_key` / `merge_object_shallow`**: splice-friendly mutation completeness.
- **Validate (no DOM):** `require_paths` / `require_paths_non_null`,
  `deny_unknown_keys`, `validate_open` / `validate_closed`, `type_at` /
  `require_type`.
- **Richer errors:** `Error::Decode`, `MissingField`, `UnknownField`.
- **`project_as_view`**: project keep-list then decode as `T: JsonView`.
- **Derive:** `#[json(default)]` — missing path → `Default::default()`.
- **`from_jshift_bytes`**: `T: JsonView` happy path (migration naming).
- **`ToJsonBytes::write_json_bytes`**: stack itoa for integers; lower-alloc emit.
- **Example:** `examples/typed_doc_bench.rs` — TypedDoc vs serde_json matrix.

### Notes
- Bring `JsonDoc` into scope for path methods (`use jshift::JsonDoc`).
- `get_str` is zero-copy only for unescaped strings; use `get::<String>` for escapes.
- Prefer `each_get` / `ValueList` / sparse `ViewList` over full-card materialize
  when competing with serde typed decode.
- Batch ops run **in order**; each delete still memmoves the buffer tail.

## [0.4.2] - 2026-07-21

Mutator deletes and streaming list cards for filter/slice. Still no `get_*`
(read via `read_from_json` / views).

### Added
- **Derive mutator:** `delete_<field>()` (object member via parent path + last key →
  `delete_key`) and `delete_<field>_at(i)` for `Vec` fields (`delete_index`).
- **`project_each` / JSONL:** list peel supports **filter** (`[?…]`) and **slice**
  projections in addition to `[*]` — same null-omit and one-card peak RAM as full
  `project`. Multi-index projections still use bulk `project` / `project_jmespath`.
- **Example / docs:** `array_insert_bench` extended with delete + `project_each`
  workloads; derive README ~50 MiB vs-serde table updated.

## [0.4.1] - 2026-07-20

Array insert/prepend primitives and derive mutator helpers.

### Added
- **`prepend_to_array` / `insert_array_element`:** insert at front or at `index`
  (`0` = prepend, `len` = append; `index > len` → `PathNotFound`). Nested paths
  supported (same as `append_to_array`).
- **Derive mutator (`Vec` fields):** `prepend_<field>` and `insert_<field>(index, val)`
  wrapping the new free functions.
- **Example:** `examples/array_insert_bench.rs` — ~50 MiB free-function + open mutator
  + JMES sparse read vs serde full parse.
- **CI:** `cargo test --features parallel --lib` job.

## [0.4.0] - 2026-07-20

API maturity pass: open document views, field projection / JMESPath subset, streaming
cards, parallel list project, and measurement tooling. Still `#![forbid(unsafe_code)]`.

### Added

#### Views, documents, JSONL
- **`JsonView` trait**: `read_from` / `read_from_indexed` / `read_from_doc` / `write_into`
  for typed projections of JSON bytes; free helpers `read_view` / `write_view`.
- **Derive implements `JsonView`:** `#[derive(JsonView)]` alias of `JsonMutatorSchema`;
  `FIELD_PATHS`, `FIELD_JMES`, `INDEXED_ARRAY_PATHS`, `prepare()`, mutators,
  `project_json` / `schema_project_plan`, index-aware project helpers.
- **`SharedDocument`**: cheaply cloneable `Arc<[u8]>` for read-heavy fan-out.
- **JSONL helpers:** `json_lines`, `JsonLines`, `read_jsonl`, `read_jsonl_indexed`,
  `read_line_indexed` (message-at-a-time indexing).
- **Cargo feature `derive`** (default). Core path + index APIs always compile;
  indexing remains **opt-in at call site**.

#### Field projection / JMESPath subset
- **`project` / `project_paths` / `project_jmespath` / `project_into` / `project_write`**,
  `ProjectPlan`, `SelectExpr` AST (fields, multi-select, pipe, flatten, slices,
  filters, comparisons, `&&`/`||`/`!`, functions, literals), styles
  (`Compact` / `PreserveSource` / `Pretty`), `MissingPolicy`, `projected_len` /
  `estimate_projected_len` / `estimate_values_len`.
- **JMESPath surface:** filters, slices, object projection (`*` / `foo.*` / `*.bar`),
  multi-select list/hash, flatten `[]` vs list `[*]`, expression refs, higher-order
  `map` / `sort_by` / `max_by` / `min_by` / `group_by` plus standard functions;
  soft null semantics; `Error::Jmespath`.
- **`project_indexed` / `project_auto_indexed` / `project_indexed_prepare`**,
  `ProjectPlan::array_paths_for_index`, `IndexedDocument::index_for_plan`.
- **P0 sparse project:** open-ended descent, no root full-document `skip_value` for
  non-Identity plans; keep-list last-field skip avoidance.
- **Streaming list emit** for `[*]` / filter / slice; **one-pass pure-field multi-select**.
- **`project_object_fields` / `plan_object_fields`:** domain-agnostic thin cards.
- **Streaming cards / JSONL emit:** `project_each` / `project_object_fields_each`,
  `project_jsonl_write` / `project_object_fields_jsonl_write` (+ indexed variants).
- **Feature `parallel`:** Rayon `project_parallel` / `project_indexed_parallel` /
  `project_object_fields_parallel`; **`plan_prefers_parallel`**, `project_indexed_auto`,
  `project_parallel_auto`.
- **`Transform` / `TransformPipeline`** (KeepPaths, Jmes, Rename, Drop, Inject, Style).
- **Derive:** `#[json(jmes = "...")]` multi-select project plan.

#### Tests, benches, docs tooling
- JMESPath compliance suite (tier A + full suite gate, zero residuals on vendored fixtures).
- Fuzz targets for project paths / jmespath.
- Criterion project benches; optional large-file / heavy-parallel fixtures (gitignored).
- Examples: `hero_matrix`, `jsonl_bench`, `gen_jsonl_fixture`, `gen_heavy_parallel_fixture`,
  `rss_project_profile`, `alloc_profile` (optional feature `dhat-heap`).
- Scripts: `fetch_teefury.sh`, `build_large_catalog.sh`, `measure_rss.sh`.
- README hero matrix, large-file tables, JSONL Quick Start; CI for core-only + compliance.

### Notes
- Unmentioned JSON paths stay unread / byte-preserved on `write_into`.
- Indexes bind to a byte snapshot; rebuild or drop after in-place mutate.
- Derive-dependent tests are `cfg(feature = "derive")` so core-only builds are real.
- Large fixtures under `benches/data/` are gitignored and not published to crates.io.

## [0.3.1] - 2026-07-19

### Added
- Indexed benches vs **gjson / sonic-rs / serde_json** (array mid/last + wide object);
  README documents **opt-in** indexing (no tax on default paths).

### Added
- **Stage-1 structural index** ([`StructuralIndex`] / `build_structural_index`): safe list of
  `{ } [ ] : ,` outside strings; container skip via structural walk; optional on
  [`IndexedDocument`] (`index_structural`, `build_structural`, `build_full`).
- **Object key maps** ([`ObjectKeyIndex`]): `index_object` / `index_object_str` for O(1)
  key → value span on wide/hot objects.
- **Derive auto-index:** `INDEXED_ARRAY_PATHS`, `indexed_document()`,
  `read_from_json_indexed()` — infers static array prefixes (`products[0].x` → `products`).
- `static_array_prefixes_from_path` helper for tooling.

## [0.3.0] - 2026-07-19

### Added
- **Structural array indexing (safe Rust):** [`IndexedDocument`] / [`ArrayIndex`] build
  per-array element start side-tables so `products[i].field` jumps in O(1) instead of
  linearly skipping siblings. `find`, `for_each_element`, multi-array `build`.
- Bench group **Indexed array mid/last find** (linear vs indexed on 50k elements).
- `find_from_value` path continuation helper for index jumps.

### Notes
- Indexes bind to a `&[u8]` snapshot; rebuild after in-place mutations (documented).
- Not a full simdjson DOM — metadata in service of path navigation / projection.

## [0.2.2] - 2026-07-19

### Fixed
- Path descent no longer fully `skip_value`s a matching container before walking into
  it. Looking up `products[0].title` on a multi-hundred-MiB array no longer scans the
  entire `products` value first (was ~500 ms; now microseconds for early keys).

### Changed
- README: real-world API ingestion story, refreshed Criterion numbers, vs-engine
  speedup columns, concurrent key-first ×8; large fixtures documented as gitignored /
  crates.io-excluded (`benches/README.md`).

## [0.2.1] - 2026-07-19

### Added
- `Path` / `OwnedPathSegment` — owned reusable paths (`Path::parse`, `try_parse`, `find`,
  `mutate`, `borrowed`).
- `Path::from_json_pointer` — RFC 6901 JSON Pointer (`~0` / `~1`, numeric tokens as indexes).
- `upsert_at_path` — upsert a leaf while creating missing object parents as `{}`.
- `Option<T>` for `FromJsonSlice` / `ToJsonBytes` (`null` ↔ `None`); derive maps
  missing paths to `None` for `Option` fields.
- Derive emits `'static` path segment constants (no `parse_path` on every `set_*` / read).
- Fair criterion groups: key-first 10MB + ~1KB hot path vs **gjson** / **sonic-rs** /
  serde_json (legacy key-last 10MB groups retained).

### Changed
- `delete_key` / `delete_index` pretty-delete: expand the removed span over adjacent
  whitespace so empties become `{}` / `[]` and first-member deletes do not leave a
  leading space after `{` / `[`.
- Faster `skip_value` using gjson techniques in **safe** Rust: unified brace squash,
  16-byte unrolled bulk scan, tight string skip (`\` + next byte). Still
  `forbid(unsafe_code)`.
- Concurrent bench: jshift / gjson / serde_json ×8 independent workers.
- New **Compete Find** criterion groups (key-last 10MB, key-first 10MB, small+nested)
  vs gjson, sonic-rs, and **serde_json**; README performance tables updated.

## [0.2.0] - 2026-07-19

Minor bump under Cargo’s `0.y` rules: several **behavior and type** changes vs `0.1.0`
are intentionally not patch-compatible.

### Breaking
- New `Error::InvalidPath` variant; `Error` is now `#[non_exhaustive]` (exhaustive
  `match`es on `Error` need a wildcard arm).
- `String::from_json_slice` **unescapes** JSON string literals (was raw content between
  quotes, including escape backslashes).
- `upsert_object_key` / `delete_key` take **logical** keys and match the escaped on-wire
  form (callers that passed already-escaped key strings must pass the logical form).
- `parse_path` edge cases tightened (empty keys skipped, unclosed `[` stops, non-numeric
  indexes dropped); prefer `try_parse_path` when invalid paths must error.

### Added
- `try_parse_path` — strict path parser (`Error::InvalidPath` on bad brackets/indexes).
- `mutate_value_checked` — structural sniff that `new_value` is one complete JSON value.
- `from_json_string` — unescape a quoted JSON string literal only.
- `escape_json_key` / `write_json_string_content` helpers for key/content escaping.
- Expanded unit coverage for path edge cases, escaped keys, nested CRUD, hardenings,
  Wave B correctness, and serde_json property-style checks.
- CI workflow (tests, Clippy, rustdoc) and fuzz targets under `fuzz/`
  (`parse_path`, `find_value`, `mutate_ops`, `valid_json_ops`).
- `CHANGELOG.md` and `CONTRIBUTING.md`.
- Document `rust-version = "1.85"` (edition 2024 floor).

### Changed
- Split the monolithic `src/lib.rs` into focused modules without changing the public API
  surface of re-exports: `error`, `path`, `scan`, `mutate`, and `convert`.
- `mutate_value` docs state the raw splice contract (no value validation).
- `FromJsonSlice for String` docs clarify unescaping of quoted literals.
- `JsonMutatorSchema` derive emits `syn::Error` / `compile_error!` for bad shapes and
  invalid `#[json(path = ...)]` syntax (no `panic!` in the macro).
- Avoid `let` chains for broader readability / simpler MSRV story within edition 2024.

### Fixed
- Delete/upsert footguns when object keys contain escapes (forward-tracked key spans;
  no reverse-scan that stops on escaped quotes; no duplicate keys on repeated upsert
  of special keys).
- Mutation helpers no longer panic on empty buffers or empty replacement payloads.
- Checked buffer growth / delete spans; container delimiter validation on array/object ops.
- String unescape rejects raw controls and lone surrogates; accepts UTF-16 surrogate pairs.

## [0.1.0] - 2026-07-18

### Added
- Initial release: path-selective find/mutate on raw JSON bytes, object/array CRUD,
  `ToJsonBytes` / `FromJsonSlice`, and `#[derive(JsonMutatorSchema)]`.

[Unreleased]: https://github.com/shan-alexander/jshift/compare/v0.8.0...HEAD
[0.8.0]: https://github.com/shan-alexander/jshift/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/shan-alexander/jshift/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/shan-alexander/jshift/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/shan-alexander/jshift/compare/v0.4.2...v0.5.0
[0.4.2]: https://github.com/shan-alexander/jshift/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/shan-alexander/jshift/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/shan-alexander/jshift/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/shan-alexander/jshift/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/shan-alexander/jshift/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/shan-alexander/jshift/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/shan-alexander/jshift/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/shan-alexander/jshift/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/shan-alexander/jshift/releases/tag/v0.1.0
