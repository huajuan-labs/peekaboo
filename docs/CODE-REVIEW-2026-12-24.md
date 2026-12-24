# Code review — bad designs and implementations (2026-12-24)

Read-only review of `E:\my_code\Peekaboo` at `main` (`09dfe6e`, after `M3-06` landed as `5922758`).
Companion documents: [DESIGN-REVIEW-2026-12-24.md](DESIGN-REVIEW-2026-12-24.md) (product/architecture
gaps), [BENCHMARKS.md](BENCHMARKS.md) (numbers). This review records code-level defects, dishonest
affordances, robustness holes and structural smells; every finding has file/line evidence and a
backlog id in `dev-loop/backlog.toml`.

**Verdict:** the layering is sound (`peekaboo-core` has no UI dependency, `StreamRenderer` is pure and
unit-tested, budgets and structured CLI errors are deliberate), but several implementations contradict
the project's own quality claims: the GUI silently swallows render errors and can upload half-drawn
frames, the thumbnail strip is interactive without doing anything, prepared manifests are accepted
without bounds checks, pan clamping lets a zoomed image drift off-screen, and the batch CLI's
validate/execute split is held together by `unwrap()` and `unreachable!()`.

| Priority | Finding | Backlog |
|---|---|---|
| P1 | Thumbnail strip is clickable/selectable but never changes the canvas image | M1-27 (stopgap), M1-18 (ingest) |
| P1 | GUI swallows tile decode errors and uploads half-drawn frames; histogram failures never retry | M1-24 |
| P1 | `manifest.json` / overview are unhardened input (u32 overflow, unbounded overview decode, `../` paths) | M1-26 |
| P1 | `clamp_center` only clamps the centre to image bounds; zoomed image can be dragged mostly off-screen | M1-25 |
| P2 | Pan repaints ≈ whole viewport; prefetch decodes synchronously on the UI thread; overview flushes tiles | M1-30 |
| P2 | `Render::render` resizes, uploads and dispatches tasks; canvas geometry is derived from layout constants | M1-28 |
| P2 | Thumbnail scheduling: spawn-per-item `.detach()`, index-keyed failures never cleared on scale change, RGBA duplicated per cache | M1-29 |
| P2 | `TileCache` evicts by O(n) scan; `RawTileDecoder` re-opens + mmaps each tile; histogram scalar loop | M1-31, M1-32 |
| P2 | GUI dependency graph pulls `ravif`/`rav1e` via `gpui`'s `image` default features; Windows GUI binary above ceiling | M1-33 |
| P2 | Batch: `unwrap()`/`unreachable!()` after validate; convert/resize overwrite silently; no preflight or atomic writes | M2-15 |
| P2 | Watermark promised in M3-01 title is not implemented in batch | M3-08 |
| P2 | GUI has no CI gate; Windows CLI/RSS and pan frame-time measurements missing; `benches/frame.rs` only planned | INF-07, INF-08 |

---

## 1. P1 — correctness and user-visible honesty

### 1.1 The thumbnail strip is dead navigation (M1-27)

- `crates/peekaboo-app/src/state.rs:328-333`: `select_thumbnail` / `step_thumbnail` only change the
  `ThumbnailStrip` selection index.
- `crates/peekaboo-app/src/shell.rs:895-899`: clicking a thumbnail calls only
  `state.select_thumbnail(index)`.
- The canvas keeps showing the file opened via `--cache-dir`; the counter (`3 / 20`), selection border
  and `[` / `]` shortcuts all move while the image does not. `docs/DISTRIBUTION.md` and
  `docs/ARCHITECTURE.md` admit the ingest gap, but the UI itself gives no hint.
- **Required:** until M1-18 lands, the strip must not pretend to navigate (non-interactive, explicit
  "仅列出文件" label) or a minimal click-to-open preview must be wired; long-term fix is M1-18.

### 1.2 GUI swallows decode errors and uploads half-drawn frames (M1-24)

- `crates/peekaboo-app/src/state.rs:468-480`: `let _ = image.render_dirty(&mut self.framebuffer, ...);`
  drops `io::Result`, then `take_dirty_rect()` returns the dirty region for upload regardless.
- `crates/peekaboo-core/src/stream.rs:204-268`: `fb.clear_region(BACKGROUND_RGB, dirty)` runs first,
  then tiles are blitted with `self.cache.with_tile(...)?`. The first missing/corrupt tile returns
  early: tiles already drawn stay, the rest is background, and the partially painted region is still
  uploaded. No log, placeholder, or UI error state exists.
- `crates/peekaboo-app/src/shell.rs:367-399` (`update_histogram`): a failed histogram leaves
  `histogram_requested` set forever; it is silently dropped by `if let Ok(hist)` with no retry and no
  message. `strip_error` is a bare bool, so folder-open failures show only "无法读取文件夹".
- `crates/peekaboo-app/src/shell.rs:77,179`: `.expect("open window")` and
  `ImageBuffer::from_raw(...).expect(...)` abort the process under `panic = "abort"` with no message.
- **Required:** per-tile error degradation (placeholder + error list returned from `render_dirty`),
  GUI error strip/sidebar entry fed by `State`, histogram retry on failure, detailed strip error text,
  and graceful window-creation failure.

### 1.3 Prepared manifests and overview are unhardened input (M1-26)

- `crates/peekaboo-core/src/prepared.rs:53-90`: only `tile_size != 0` and overview dimensions are
  checked. `image_w` / `image_h` accept 0 and near-`u32::MAX`; `TileGrid::tile_count()`
  (`cache.rs`) multiplies two `u32`s (`tile_count_x() * tile_count_y()`) — debug panic / release wrap;
  `tile_origin` multiplies without overflow guard.
- Overview uses `image::open(dir.join(&manifest.overview_file))?.into_rgba8()` with **no
  `DecodeLimits`**, unlike CLI convert/thumb paths that pass `DecodeLimits::default()`; a crafted
  overview decodes fully into memory.
- `overview_file` is `dir.join`-ed without rejecting absolute paths or `..`; `source_file` accepts
  arbitrary paths that are later inspected.
- `TileGrid::new` keeps an `assert!(tile_size > 0)` in addition to the `open()` check — invariant held
  by caller discipline instead of the type.
- **Required:** validate all manifest fields with explicit bounds, use checked arithmetic for tile
  counts/origins, apply `DecodeLimits` to overview decoding, confine relative paths to the prepared
  directory, and return `Result` from `TileGrid::new`.

### 1.4 `clamp_center` lets zoomed images drift mostly off-screen (M1-25)

- `crates/peekaboo-core/src/viewport.rs:313-316`: `center_x.clamp(0.0, image_w)`,
  `center_y.clamp(0.0, image_h)`; every pan/zoom funnels through this (`state.rs:373-410`).
- At high zoom the centre can be dragged to `(0, 0)`, leaving only the image's bottom-right corner at
  the viewport's bottom-right and >50% background; rotating swaps axes and makes it worse. Usual
  viewer semantics clamp image edges to viewport edges (and lock/small-range when the image is smaller
  than the viewport).
- **Required:** viewport-aware clamp based on visible size (`viewport_fb / (scale * zoom)`), with tests
  for zoomed corners and 90°/270° rotation.

---

## 2. P2 — structure and performance

### 2.1 Pan dirty-rect degrades to full viewport; prefetch is synchronous; overview flushes tiles (M1-30)

- `crates/peekaboo-core/src/stream.rs:173-191`: viewport changes set `dirty = union(old image_dest_rect,
  new image_dest_rect)`. When the image covers the viewport, both rects (clipped) cover the whole
  viewport, so a one-pixel pan clears and re-blits every visible tile. Dirty-rect only helps for small
  images. (Measured pan p95 3.55–4.14 ms — acceptable against ≤16 ms, but this is the ceiling.)
- `stream.rs:241-252`: neighbour prefetch runs inside `render_dirty` on the UI thread via
  `self.cache.with_tile(tx, ty, |_| {})`; cold tiles mmap+decode inline with visible drawing.
- `stream.rs:205-216`: entering overview mode does `cache.retain_tiles(|_,_| false)`, so oscillating
  around the 0.6 zoom threshold causes repeated cold decodes.
- **Required:** tile-level dirty tracking (only newly exposed/changed tiles), background prefetch with
  channel backfill, keep resident tiles across the overview threshold (let quota evict naturally).

### 2.2 `Render::render` does resize/upload/task dispatch; canvas size is computed from constants (M1-28)

- `crates/peekaboo-app/src/shell.rs:952-969`: `render()` calls `state.set_canvas(...)` (may allocate a
  new framebuffer), `render_frame()`, `upload()` (allocates `ImageBuffer` + `RenderImage`, drops old
  texture), `update_thumbnails()` and `update_histogram()` (may spawn tasks).
- `shell.rs:958-961`: canvas size is `win_w - SIDEBAR_INFO_WIDTH` ×
  `win_h - TITLEBAR_HEIGHT - THUMBNAIL_STRIP_HEIGHT`. Real layout comes from GPUI flex; adding a gap,
  padding, border or platform titlebar branch silently desynchronises framebuffer size and layout.
- `shell.rs:778-808`: sidebar has no vertical scroll (`overflow_y_scroll`), so on short windows the
  memory-budget and shortcut sections are clipped and unreachable.
- **Required:** derive canvas pixel size from laid-out bounds (bounds callback / prepaint), move
  framebuffer resize, upload and task dispatch out of `render()`, make the sidebar scrollable.

### 2.3 Thumbnail scheduling and cache hygiene (M1-29)

- `shell.rs:199-363`: `update_thumbnails` runs on every `render()`; each visible index that is not
  cached spawns `cx.spawn(async { ... }).detach()` — one detached task per thumbnail, no concurrency
  bound; cancellation relies on `strip_epoch` after the fact (wasted decodes still complete).
- `shell.rs:294-308`: on cache hit, `strip.cached(index)` returns `(key, width, height, rgba.clone())`
  — a full thumbnail RGBA clone solely to swap channels for GPUI `RenderImage`; `ThumbnailStrip`
  keeps one RGBA copy and `thumb_images` holds another GPU-side copy.
- `pending_thumbs` / `failed_thumbs` are keyed by **index** (`shell.rs:313-355`) and cleared only when
  the folder changes (`strip_epoch`). Scale-factor changes alter `thumb_px` and clear strip storage,
  but `failed_thumbs` survives — previously failed indices are never retried at the new size. Failed
  thumbnails render as an unexplained grey box.
- **Required:** bounded decode queue keyed by stable entry key, clear failure state on size change,
  show failure placeholder/state, avoid the extra RGBA clone (produce BGRA once at decode or store).

### 2.4 Cache/decoder/histogram hot paths (M1-31, M1-32)

- `crates/peekaboo-core/src/cache.rs`: `TileCache::with_tile` evicts via
  `self.map.iter().min_by_key(|(_, c)| c.last_used)` — O(n) scan per eviction, O(n²) to fill; fine at
  204 tiles, a debt as tile counts grow. Use `BTreeMap<u64, (u32,u32)>` or intrusive ordering.
- `cache.rs:236` and `RawTileDecoder::decode_tile`: every tile does `File::open` + metadata + mmap +
  unmap. Cache an open fd / use `pread` or mmap the whole tiles directory once. The single `unsafe`
  mmap is acceptable and documented.
- `crates/peekaboo-core/src/histogram.rs:51-69`: per-pixel `Vec` indexing with bounds checks and
  `u32` multiply-add in a scalar loop; can be written as row slices with chunks_exact, LLVM-vectorised.
  (`histogram_tiles(dir, grid, quota, 1)` stride is hard-coded in `shell.rs:385`; lazy sampling is
  tracked by M1-21.)

### 2.5 GUI dependency bloat and binary ceiling (M1-33)

- `gpui = "=0.2.2"` depends on `image = "0.25.1"` with default features on; feature unification pulls
  `ravif` → `rav1e` → `avif-serialize` etc. into `peekaboo-gui` even though the GUI never encodes AVIF.
  `cargo tree -p peekaboo-app -e normal -i image` confirms the chain; GUI has ~501 unique crates vs
  CLI's tiny graph (CLI binary 1.47 MB; GUI 4.58 MiB on Windows, above the 3.28 MB budget line).
- Root release profile (`lto="fat"`, `codegen-units=1`, `opt-level="z"`, `strip`, `panic="abort"`) is
  reasonable; size gains here are mostly dependency graph, not flags.
- **Required:** stop pulling `image` default features into the GUI graph (feature-forward / patch
  `gpui`, or replace its image path), record `cargo tree` + binary sizes per platform, and gate
  `peekaboo-gui` size on Windows/macOS.

---

## 3. P2/P3 — CLI, promises and CI coverage

### 3.1 Batch plan validation/execution split and overwrite/atomicity semantics (M2-15)

- `crates/peekaboo-cli/src/batch.rs:144-174`: `execute()` calls `validate(op)?` then re-unwraps every
  `Option` (`op.path.as_deref().unwrap()`, `op.size.unwrap()`), ending in
  `unreachable!("validated above")`. The contract lives in a comment; any drift between validate and
  execute panics/aborts under `panic = "abort"` (no structured error JSON, breaking M2-05).
- `batch.rs:62-121` vs `144-174`: `rename` rejects an existing destination (`:99-101`), but `convert`
  and `resize` never check whether `out` exists and silently overwrite it. Same `--allow-writes` plan
  gets different safety per op.
- `batch.rs:178-207`: `--allow-writes` validates and executes one op at a time — op 3 failing leaves
  ops 1–2 already written; no preflight of the whole plan, no cross-op output-conflict check, and no
  temp-file + atomic rename (a failed convert can leave a truncated output).
- Exit code handling in `main.rs` (turns `Ok(true)` into `Err("batch completed with errors")`) is fine.
- **Required:** deserialise into a typed `ValidatedOp` enum so `execute` cannot see unvalidated data;
  preflight all operations before writing; consistent "refuse existing destination" (or explicit
  `--force`) for convert/resize; write via same-directory temp file + rename.

### 3.2 M3-01 title promises watermark, code does not implement it (M3-08)

- `dev-loop/backlog.toml` M3-01 is `done` with notes "batch convert/rename/resize"; `batch.rs`
  `validate`/`execute` accept only `"convert"`, `"rename"`, `"resize"` (anything else errors with
  `unknown operation`). `docs/CLI.md` and `ROADMAP.md` inherited the "watermark" title.
- **Required:** either implement a watermark batch op (text/image overlay with anchor/opacity, dry-run
  validation, CLI tests, docs) as M3-08, or explicitly correct the M3-01 title/roadmap wording if the
  feature is intentionally dropped (backlog rule: never delete, close with a note).

### 3.3 GUI has no CI gate; Windows CLI and frame-time coverage missing (INF-07, INF-08)

- `.github/workflows/ci.yml`: `memory-ceiling` job runs only `ubuntu-latest` / `macos-latest` and only
  checks CLI commands; no job builds or smoke-opens `peekaboo-gui`, checks its size or footprint
  (`M1-16` landed Windows shell but no gate exercises it). `benches/gui.ps1` measures only
  window-visible time and working set; it records no pan p95 or frame interval.
- `benches/README.md` lists `benches/frame.rs` but the file does not exist; there is no Windows/Linux
  pan p95 measurement (only macOS numbers in `docs/BENCHMARKS.md`). `BENCH-01`'s acceptance only
  mentions CLI RSS ceilings, so this gap is not covered by an open item.
- **Required:** CI job on macOS + Windows that builds `peekaboo-gui`, smoke-opens a prepared directory
  (verify window/render path without GPU-only assertions), and records footprint + binary size against
  ceilings; add `windows-latest` to CLI RSS/size ceilings; implement `benches/frame.rs` (or update
  `benches/README.md` and `gui.ps1`) and publish Windows/Linux pan p95 + frame interval.

---

## 4. What is fine and should not be churned

- Clean layering: `peekaboo-core` has no UI/windowing dependency; `StreamRenderer`, `Viewport`,
  `Framebuffer`, `TileCache` are pure and deterministically unit-tested.
- Budget/profile policy and CLI structured-error contract are sound; gaps are about coverage, not design.
- Documentation is honest about the ingest limitation and measurement misses; the new M1-18/19/21/23
  and INF-06 items capture the product-level consequences. `unsafe` is confined to one documented mmap.

---

## 5. Backlog entries added by this review

| ID | Milestone / area | Priority | Title |
|---|---|---|---|
| M1-24 | M1 / app | P1 | Surface render/decode failures instead of swallowing them |
| M1-25 | M1 / core | P1 | Viewport-aware pan clamping (edges stay at viewport edges) |
| M1-26 | M1 / core | P1 | Harden prepared manifests and overview against corrupt/hostile input |
| M1-27 | M1 / app | P1 | Stop the thumbnail strip behaving like dead navigation before M1-18 |
| M1-28 | M1 / app | P2 | Move side effects out of `Render::render` and derive canvas size from real bounds |
| M1-29 | M1 / app | P2 | Thumbnail pipeline hygiene: bounded queue, key-based failure state, single BGRA copy |
| M1-30 | M1 / app | P2 | Streaming renderer: tile-level dirty repaint, background prefetch, keep tiles across overview |
| M1-31 | M1 / core | P2 | O(log n)/O(1) tile-cache eviction and reused tile fd/mmap |
| M1-32 | M1 / core | P2 | Vectorised histogram accumulation and row-wise blit fast path |
| M1-33 | M1 / dist | P2 | Trim `peekaboo-gui` dependency bloat and gate GUI binary size |
| M2-15 | M2 / cli | P2 | Batch plans: typed validated ops, preflight, consistent overwrite, atomic writes |
| M3-08 | M3 / cli | P2 | Implement watermark batch operation promised by M3-01 |
| INF-07 | INF / infra | P2 | CI gate for the GUI: build, smoke open, footprint and binary size on macOS/Windows |
| INF-08 | INF / bench | P2 | Windows CLI ceilings and cross-platform pan frame-time benchmark (`benches/frame.rs`) |

### Suggested execution order

1. M1-25, M1-26, M1-24, M1-27 — small, high-value correctness/honesty fixes with unit tests.
2. M2-15, M3-08 — CLI safety + close the watermark promise mismatch.
3. M1-28, M1-29, M1-30, M1-31, M1-32 — viewer shell/renderer structure and hot paths (coordinate with
   M1-18/M1-22 which touch the same files).
4. M1-33, INF-07, INF-08 — dependency/binary size and CI/benchmark gates that keep the above honest.