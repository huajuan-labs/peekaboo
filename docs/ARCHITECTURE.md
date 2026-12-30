# Architecture

> Status: updated 2026-12-26. The Cargo workspace split (`core` / `cli` / `mcp` / `app` / `packs`) is implemented; `core` has viewport math, an RGBA framebuffer with tile/overview blitting, a bounded LRU tile cache (raw tile files mapped read-only via `mmap` so the OS can reclaim clean pages), a streaming renderer that keeps only visible tiles plus a neighbour ring resident and repaints only dirty rectangles (`peekaboo-core::{viewport, render, cache, stream}`), a prepared tile source (`prepared`), an on-demand ingest pipeline that streams arbitrary images into cached tiles (`ingest`), JPEG scaled-decode thumbnails and the virtualised strip model (`thumb`, `strip`) and the quota manager (`quota`). `peekaboo-app` ships the macOS, Windows and Linux (x11/wayland, M1-17) GPUI shells (window, toolbar, info sidebar, shortcuts, thumbnail strip) that paint the core framebuffer and forward input, and opens arbitrary JPEG/PNG files through the ingest pipeline. The M0.5 CPUI gate failed on macOS Retina ([report](spikes/m0.5-report.md)); the M0.5b GPUI spike completed ([report](spikes/m0.5b-report.md)) and **GPUI is the confirmed shell** per [ADR 0001](adr/0001-ui-stack-and-architecture.md). All measured numbers, gates, framework floors and recorded misses live in [BENCHMARKS.md](BENCHMARKS.md); the memory caps below are policy targets.

## Stack

| Layer | Choice | Why |
| --- | --- | --- |
| UI shell | **GPUI** (Zed) — confirmed shell (ADR 0001) after the CPUI M0.5 gate failed on Retina | Shell stays thin and replaceable; the M0.5b spike ported the canvas to GPUI and re-ran the gate (`spikes/m05b-gpui`) |
| Evaluated and gated out | CPUI 0.4.x (CPU-rendered, immediate mode) | Its Retina full-screen window and startup footprint failed the shell gate while the software renderer met the frame-time budget; see [BENCHMARKS.md](BENCHMARKS.md) and [spikes/m0.5-report.md](spikes/m0.5-report.md) |
| Image canvas | In-house software renderer in `core` (CPU framebuffer, tiled blit) | The canvas is the product; keeping it in `core` makes the shell replaceable |
| Decoding | `image` for PNG and header/limit abstraction; streaming `zune-jpeg` directly for full JPEG decode (M2-12) and reduced-IDCT thumbnails | Lowers peak RSS on 50 MP JPEG without a new dependency; numbers in [BENCHMARKS.md](BENCHMARKS.md) |
| CLI / MCP | Pure Rust, JSON, MCP over stdio, no UI dependency | Agent-native contract |
| Concurrency | std threads + bounded channels; no async runtime | Fewer moving parts, predictable memory |
| Config | TOML + serde, `dirs` for paths | No runtime, no background service |
| License | Apache-2.0 for our code; direct dependencies must be MIT or Apache-2.0 | Permissive core with patent grant; commercial packs/services stay separate |

Rejected alternatives and the gate criteria: [adr/0001-ui-stack-and-architecture.md](adr/0001-ui-stack-and-architecture.md). The GPU/compute boundary (CPU streaming tile path + derived colour cache, GPU composes only) is recorded in [adr/0002-gpu-compute-boundary.md](adr/0002-gpu-compute-boundary.md).

## Crate layout (Cargo workspace)

```
crates/
  peekaboo-core/   lib   decoding, tile cache, quota manager, viewport math, software framebuffer
  peekaboo-cli/    bin   `peekaboo` — JSON CLI (info, thumb, budget, ...)
  peekaboo-mcp/    bin   `peekaboo-mcp` — thin MCP stdio adapter over core
  peekaboo-app/    bin   `peekaboo-gui` — GPUI shell: window, toolbar, sidebar, shortcuts (macOS, Windows, Linux x11/wayland)
  peekaboo-packs/  lib   M4-04 opt-in sidecar lifecycle: manifest, SHA-256 verification, offline local install, idle-reaping supervisor
  peekaboo-ai-*/   bin   optional sidecars, separate processes installed explicitly offline
```

Dependency direction is one-way: `app → core`, `cli → core`, `mcp → core`, and `cli → packs`. Nothing in `core` may depend on a UI crate, a windowing crate or a network stack; `core`, `app` and `mcp` never depend on `peekaboo-packs` (verified by `dev-loop/audit.py`). `core` must stay testable headlessly.

## Frame pipeline

1. `core` keeps a decoded-tile cache under a quota; tiles come from a small decode worker pool.
2. The viewport transform (zoom / pan / rotate / fit / 1:1) is pure math in `core`.
3. `core` renders the visible tiles into a CPU framebuffer sized to the canvas, repainting dirty regions only (`StreamRenderer::render_dirty`): an unchanged frame decodes and draws nothing and marks no dirty rect, a viewport change repaints only the union of the old and new image rectangles, and pending framebuffer damage is repaired locally on the next frame.
4. **Layout-derived canvas geometry (M1-28).** `Render::render` is declarative: it builds the element tree and installs a zero-paint `gpui::canvas` probe inside the canvas element. During prepaint, Taffy's laid-out `Bounds<Pixels>` plus `window.scale_factor()` become a `CanvasLayout` (`canvas_layout.rs`), which is handed to `ShellView::after_layout` through `cx.defer` at the end of the effect cycle. `after_layout` owns `state.set_canvas`, `paint_dirty`, GPU texture uploads, thumbnail/histogram work and background task spawns; changing a padding, gap or border token can no longer desynchronise the framebuffer size from the actual canvas layout. The info sidebar keeps its sections reachable in short windows via a vertical scroll container.
5. The shell paints that framebuffer and forwards input events back to `core`. It uploads only when core reports a dirty rect (idle frames and commands that leave the viewport unchanged do no work); rapid partial dirty frames are coalesced by `FrameCoalescer` to at most one render + upload per 33 ms (full repaints and the first frame after idle stay immediate, with a timer flush). Composition reuses the previous `RenderImage` bytes and converts only dirty rows RGBA → BGRA — there is no persistent staging buffer — and unrotated tile blits use precomputed source-column runs and same-source-row `copy_within`. GPUI 0.2.2 `RenderImage`s are immutable and expose no partial texture update, so a changed frame still swaps in a fresh GPU texture.

6. **Layered neighbour prefetch (M1-34).** Tier L0 reads neighbour L1 metadata from the index at zero decode cost. After a 150 ms dwell with a clear travel direction, Tier L1 decodes reduced previews (longest edge ≤ 1024 px) for up to two neighbours ahead into a dedicated `PrefetchBucket` (lean 4 / default 12 / roomy 24 MB) accounted separately from `QuotaManager`; Tier L2 warms the ingest disk cache for the immediate ±1 neighbours after 400 ms and drops the `PreparedImage` immediately so no extra decoded image is retained. Continuous navigation bumps an epoch, cancels in-flight decodes and resets the dwell clock; the one-click low-data preset disables all tiers and reclaims the whole bucket in one step. Opening a prefetched neighbour reuses its L1 preview through `ingest_first_frame_with_preview` (or hits the L2-warmed disk cache) before preparing tiles.
7. **Display colour pass (M3-09, M3-10, M3-11).** Raw tiles and the on-disk prepared tile cache stay colour-neutral and carry a `ColorTag` derived from the source header (embedded ICC hash, name, HDR mode, bit depth). A value-type `DisplayColorPass` (source ICC hash, destination profile id, HDR mode, generation, always-apply, HDR tone-map flag, ICC rendering intent) is a no-op when nothing applies; otherwise it transforms each tile once into a bounded derived cache keyed by `(tile, pass_hash)` inside the existing tile-cache cap. The destination profile is read per window/display through the platform API (CoreGraphics on macOS, Windows ICM on Windows), falling back to sRGB when unavailable. A display profile change bumps the generation and drops only derived entries — no raw tile re-decode and no disk cache rewrite. The opt-in PQ/HLG → SDR tone map (M3-10, default off) uses 256-entry EOTF and 4096-entry ACES+sRGB LUTs built once per pass inside the same derived tile cache; unsupported HDR transfer functions stay untransformed with `color_unmanaged: true`. `RenderingIntent` (M3-11) selects relative colorimetric (default, exact matrix + TRC conversion) or perceptual (bounded saturation-weighted soft gamut shoulder preserving neutral white) and is part of `pass_hash()`, so changing the intent invalidates only derived tiles.

Because of this split, swapping the shell touches window setup, widgets and event plumbing — nothing else. The M0.5 CPUI gate proved this: the renderer cleared the frame-time budget on Retina while the shell's own baseline failed two other gate criteria ([BENCHMARKS.md](BENCHMARKS.md)).

### Ingest pipeline

`peekaboo-core::ingest` turns any supported JPEG/PNG into prepared tiles without ever holding a full large image in memory:

1. **First frame** (`ingest_first_frame`): inspect the header, fingerprint the source (size + mtime + FNV-1a content hash) and either reuse a valid cache entry (`IngestFirstFrame::Cached`) or decode a reduced preview (≤ 1024 px longest edge, scaled JPEG IDCT / streaming PNG box filter) and return it immediately (`IngestFirstFrame::Preview`). The preview renders at any zoom via `StreamRenderer::set_force_overview(true)`.
2. **Tiles** (`IngestCache::prepare`): stream rows through `RowStream` (bounded band scratch under the profile's decode-buffer quota) into 512 px raw RGBA tiles, keeping at most one tile row of file writers open; progressive JPEG / interlaced PNG fall back to `decode_limited` under the same limits. An overview PNG, `manifest.json` (including the fingerprint) and a `used` marker are written into a temporary directory that is renamed into place atomically.
3. **Cache**: entries live under `PEEKABOO_CACHE_DIR` or the OS user cache directory, are keyed by the fingerprint + dimensions, and are evicted least-recently-used at 1 GiB (`IngestCache::evict`). The source is only ever opened for reading. `--no-cache` / `PEEKABOO_NO_CACHE` uses an ephemeral temp cache removed on exit.

The shell opens files asynchronously with an epoch counter: a newer open discards stale results, EXIF is read on the background executor, and the histogram starts only once real tiles exist. `peekaboo prepare` exposes the same pipeline as JSON (read-only dry run unless `--allow-writes`).

### Thumbnail strip

`peekaboo-core::strip` keeps a sorted folder index (directory entries only — no header inspection), computes the visible window from the scroll offset (`visible_range`) and stores decoded thumbnails in a byte-capped LRU keyed by strip index (`ThumbnailCache`, capped by `thumbnail_cache_mb`). The GPUI shell virtualises the horizontal strip: it renders only the visible window plus a two-item overscan, decodes missing thumbnails on the background executor through `thumbnail_rgba` (scaled JPEG decode), and drops a GPU texture whenever its cache entry is evicted or the decode target changes. Corrupt or oversized files are marked failed instead of retrying.

## Memory budget (enforced caps)

| Component | Lean | Default | Roomy |
| --- | --- | --- | --- |
| Window + widget shell (GPUI) | 24 MB | 32 MB | 48 MB |
| Framebuffer (visible canvas, incl. resize target) | 8 MB | 12 MB | 24 MB |
| Tile cache | 32 MB | 48 MB | 96 MB |
| Decode buffers | 16 MB | 24 MB | 48 MB |
| Thumbnail cache | 8 MB | 12 MB | 24 MB |
| Misc (config, stacks, allocator slack) | 8 MB | 12 MB | 16 MB |
| **Total** | **96 MB** | **140 MB** | **256 MB** |

Decode inputs go through `peekaboo_core::DecodeLimits` (max dimension 32,768 px, buffer cap from `decode_buffers_mb`), which checks declared dimensions and decode buffer sizes before any pixel allocation; crafted headers and decompression bombs fail with a clear `DecodeError`. `peekaboo_core::QuotaManager` (`Send + Sync`, `Arc<Mutex<...>>` ledger) hands out RAII `Reservation` guards (`reserve(category, bytes)`); dropping a guard releases its bytes, and exceeding a category cap or the profile total is refused with a `QuotaError`, so callers evict (LRU) or refuse — never swap.

Tracked reservations are wired into:
- `Framebuffer::new_with_quota` and `resize_checked` (`framebuffer` category; plain `resize` refuses over-cap growth as a no-op).
- `StagingFrame` (`ui_shell` category — the BGRA upload staging buffer, resized guard-first by `StagingFrame::upload_from`).
- `TileCache::new_with_quota` and `ThumbnailCache::new_with_quota` (`tile_cache` and `thumbnail_cache` categories; the cache holds the effective cap reservation for its lifetime and LRU-evicts resident entries inside it).
- `RowStream` and the streaming `convert` / `thumb` paths (`decode_buffers` category): `RowStream::open` reserves the exact RGBA band plus codec-native scratch (`stream.scratch_bytes()`), released on drop or early exit (`pick-color` stops reading as soon as the target band is read).

Untracked legacy constructors (`Framebuffer::new`, `TileCache::new`, `ThumbnailCache` via strip helpers) leave `reservation` empty for source compatibility and stay bounded per allocation by `DecodeLimits`. `peekaboo budget [--profile lean|default|roomy]` prints these enforced caps. The caps are policy; measured RSS/footprint is tracked in [BENCHMARKS.md](BENCHMARKS.md).

Idle window memory target: per-platform absolute ceiling plus same-build bare-GPUI baseline delta ([BENCHMARKS.md](BENCHMARKS.md#targets-and-recorded-misses), ADR 0001 Amendment 2026-12-26); the earlier ≤ 40 MB absolute target was retired because bare GPUI windows already exceed it.

## Hard rules for contributors (including AI agents)

1. **Never decode an entire image into a `Vec<u8>` for display.** Use tiled or streaming decoding. `pick-color`, `histogram`, `compare` and `convert` / `batch` stream non-interlaced PNG row-by-row and baseline/sequential JPEG MCU-stripe-by-stripe through `peekaboo_core::RowStream` in bounded RGBA bands reserved in `decode_buffers` (profile commands `*_with_profile` create their `QuotaManager` from the selected profile). `thumb` decodes JPEG at a native reduced IDCT scale and non-interlaced PNG via a streaming two-pass-over-bands box filter. Adam7 interlaced PNG and progressive/multi-scan JPEG have no forward-only scanline decoder and fall back to `decode_limited` under `DecodeLimits` (which refuses over-budget allocations rather than swapping).
2. **Never hold a decoded buffer longer than necessary.** Scope it, drop it, let the quota manager account for it.
3. **No runtime, no GC, no WebView, no JS engine, no bundled model weights in the core binary.**
4. **`core` must not depend on any UI or windowing crate.**
5. **New dependencies must be justified in the PR** with their binary-size and memory impact. Prefer `zune-*` over general-purpose `image` features where benchmarks support it.
6. **Any capability added to the GUI must have a CLI/JSON equivalent.**
7. **AI features are opt-in sidecars.** The core viewer must work fully offline with no downloads; bundled sidecar packs are installed explicitly from local builds with a local manifest and SHA-256 verification, a manifest `url` pack is fetched only with explicit `--allow-download`, and sidecars run as separate processes killed after idle ([PACKS.md](PACKS.md)).
8. **Write operations from agent interfaces are opt-in.** Default to read-only.

## Verification

- Linux: `/usr/bin/time -v`, `heaptrack`, or `/proc/<pid>/status`
- macOS: `/usr/bin/time -l`, `footprint`
- Windows: `GetProcessMemoryInfo`, ETW

Memory benchmarks must assert RSS ceilings in CI. See `benches/`.
