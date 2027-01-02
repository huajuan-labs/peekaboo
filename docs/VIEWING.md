# Viewing excellence

> Status: **maintained, 2027-01-02 (revision 3).** This document states what "being excellent at viewing images" means for Peekaboo, for both consumers of the same asset: a human at the window and an agent through JSON. It does not change any hard rule; it adds a spec, a parity matrix, a draft contract and six backlog requirements (`VIEW-01` … `VIEW-06` in [`dev-loop/backlog.toml`](../dev-loop/backlog.toml)). Revision 2 adds §9 — the product surface around the canvas: layered offline scanning, index and cache budgets, logical archiving, global browsing, file associations, smooth zoom, and on-demand formats — with nine further requirements (`IDX-01` … `IDX-04`, `BRW-01`, `ASSOC-01`, `ZOOM-01`, `FMT-01`, `FMT-02`). Revision 3 refreshes §2–§3 to match the implemented GUI surfaces (arbitrary-file open, A/B comparison, inspection toolkit, non-destructive edit workbench, context menus, clipboard, searchable command palette, EN/ZH language layer, printing) and records the automated UXH-11 acceptance basis in [`docs/ux/task-set.md`](ux/task-set.md).

中文摘要：Peekaboo 要把"看图"这件事做到极致——**看得快、看得清、看得准、看得全、看得省**。人和 AI 是同一份资产、同一套能力的两种消费者：GUI 有什么，CLI/MCP 就必须有等价的 JSON；人在图上框选、滚动的"视图状态"，agent 也能读写。专业能力渐进式披露，core 保持小、离线、无守护进程。

## 1. Why this document exists

The README already promises a tiny, fast, agent-native viewer. That promise says nothing about what *viewing* itself should feel like once the file is open. Today the shell can fit, zoom, rotate, show a thumbnail strip, EXIF rows and a histogram — and nothing else: no magnifier, no minimap, no channel view, no A/B comparison, no measurement, no colour management, no region-scoped reads for agents.

Meanwhile multimodal models can look at an image and describe it. That is a different job. A model sees a downsampled, probabilistic view of an image; Peekaboo can hand it — or a human — the exact pixels, exact coordinates, exact differences, at bounded memory and without leaving the machine. The stronger models get, the more valuable a deterministic, cheap, precise image I/O layer becomes. This document is about making that layer excellent rather than merely present.

## 2. The five dimensions

| Dimension | For a human (GUI) | For an agent (CLI / MCP) | Today | Main gaps |
| --- | --- | --- | --- | --- |
| **Fast** | window visible fast, first frame before metadata, directional prefetch, strip that scrolls without stalls | header-only triage (`info` ≈ 3 MB / 6 ms) before any pixel is decoded | partly: lazy first frame, dirty-rect repaint, virtualised strip, layered neighbour prefetch with a dedicated quota bucket (M1-34) | window-before-load (M1-23) |
| **Clear** | true 1:1, magnifier with pixel grid, correct HiDPI mapping, display colour pass with rendering intent, ICC / HDR | ROI handed over at native resolution, no silent downscaling | partly: PNG/JPEG in core plus opt-in OS codec packs, display colour pass (M3-11); no full ICC CMM / HDR | M3-04 (ICC/HDR), M3-05 (HEIC/AVIF/JXL/RAW), `POOL-06` |
| **Exact** | colour picker, magnifier readout, channel view, histogram, A/B and slider comparison, non-destructive edit stack | the same numbers and edit semantics as assertable JSON with `schema_version` | yes for inspection (VIEW-02/03/04/06) and editing (`core::edit` shared by GUI, CLI `batch` and MCP `batch`); GUI ruler / palette panels remain absent | `UXH-12` (print parity), ruler / palette panels |
| **Complete** | every common format, huge / panoramic / tall images, folder-level browsing, source tree, print | directory listing, region reads, batch operations | partly: arbitrary-file open, folder strip, source tree, cached scan scopes, slideshow and GUI printing exist; region reads landed (VIEW-04); extra formats via packs only | M3-05, `UXH-12` (CLI/MCP print parity) |
| **Frugal** | hard memory quota, small binary, low CPU, no background process | fewer tokens (ROI / stride / size budgets), nothing leaves the machine | partly: quota profiles, streaming band decode (M1-19), lazy sampled GUI histogram (M1-21) and ROI parameters on CLI/MCP reads (VIEW-04) exist | M1-22, M1-33 |

Two rules cut across all five:

- **Parity (hard rule 6).** Every capability the GUI gains must have a CLI/JSON equivalent. A viewing feature that only exists in the window is a bug in the contract.
- **Progressive disclosure.** The default window stays a clean viewer with a handful of controls. Professional tools (measurement, channels, ICC, batch, AI packs) are revealed on demand, never pushed in front of the first frame.

## 3. Capability matrix (2027-01-02, revision 3)

| Capability | GUI | CLI | MCP |
| --- | --- | --- | --- |
| Header metadata | sidebar rows | `info`, `formats` | `image_info`, `formats` |
| Folder listing | thumbnail strip | `list` | `list_images` |
| Open an arbitrary image file | yes (Welcome 打开图片… / 打开文件夹…, drag-and-drop, native menu, `peekaboo view`) | `view` launches the GUI | — |
| Zoom / pan / rotate / fit / 1:1 | yes | — (view state, see §4) | — |
| EXIF | up to 12 rows | `exif` | `exif` |
| Histogram | lazy sampled sidebar histogram (4 × 32 buckets, `approximate` caption), exact via CLI/MCP | `histogram` (exact default) | `histogram` (exact default) |
| Pick a pixel | magnifier hover readout (`L`): source coordinate, `#rrggbb` and RGBA at 10 logical px per source pixel with pixel grid | `pick-color --at X,Y`; `inspect --at X,Y` | `pick_color`; `inspect` |
| Compare two images | no | `compare` | `compare_images` |
| Region / ROI reads | no | `compare` / `pick-color` / `histogram` / `thumb` `--region X,Y,W,H` | `compare_images` / `pick_color` / `histogram` / `thumbnail` `region` |
| Settings dialog (strip, sidebar, scroll mode, scan scope, grouping, recent, associations) | yes (设置 button, ⌘, or `,`) | launch overrides `--strip` / `--wheel` / `--scope` / `--grouping`; persisted in `preferences.json` | — |
| One-click workspace presets (简洁 / 浏览 / 图墙, UX-03 + BRW-01) | titlebar segmented control, ⌥1 / ⌥2 / ⌥3, or Window menu | layout switches map to `--strip` / `--scope` / `--grouping`; last preset stored as `workspace` in `preferences.json` | — (layout-only UI preset) |
| Unobstructed canvas overlays (UX-06) | dimensions / format / size shown once in the titlebar subtitle; single bottom-right zoom pill (`−` / % / `+` / `1:1` / `适应`); no permanent shortcut hint (`?` shows an 8 s auto-dismissing hint; active edit tools show their own hint); immersive mode hides all canvas overlays until the pointer reaches the top edge (with a 1.6 s reach grace period); 简洁 hides all canvas overlays, thumbnail strip and folder tree, while 浏览 shows only the zoom pill and active error strip (the right-hand Tab inspector stays independent per UX-03); folder-scan stats live in the strip header | — (UI chrome layout) | — |
| Welcome / empty state (UX-04) | bounded panel with primary 打开图片… / secondary 打开文件夹… CTAs, drop-target highlight, 36 px background-decoded recents (single-line names, relative time, `~/…` paths, explicit 文件夹 label), concrete recovery guidance and confirmed 清空最近记录; no CLI flags or `0 / 0` counter | — | — (local UI only) |
| Source-navigation folder tree (BRW-02) | left panel with lazy disclosure arrows, per-directory image counts and click-to-navigate; titlebar 目录 button or ⌥T | `--folder DIR` sets the tree root; directory enumeration only, no image decode | — (source navigator; `BRW-01` / `IDX-01/02` carry grid & indexing) |
| Bounded cached scan scopes (UX-07) | titlebar 当前文件夹 / 递归子目录 / 全盘图库 switch restores cached sorted path lists (LRU ≤ 4 entries, ≤ 2 MiB) without re-enumeration or `mdfind`; Spotlight results reused for 60 s with a persistent 刷新 / 重新扫描 action; genuinely new scans show `正在扫描…<scope>` while the open image, zoom and pan stay untouched; stale async results discarded via `strip_epoch` | — (local path-list cache; no daemon or index) | — |
| OCR | no | `pack run ocr` | `ocr` (sidecar) |
| Batch convert / rename / resize | no | `batch` (dry-run default) | opt-in `convert`, `rename`, `batch` (`--allow-writes`) |
| Magnifier, pixel grid, minimap, channels | yes, all off by default: magnifier (`L`) with pixel grid and coordinate / RGBA readout, minimap (`O`) with viewport rectangle and click-to-jump, channel cycle (`V`) RGB → R → G → B → alpha → luma over tiles only | `inspect --at X,Y [--size N] [--channel rgb\|r\|g\|b\|a\|luma] [--region X,Y,W,H]` | `inspect` |
| A/B or slider comparison | yes (`A` enters split/side-by-side, `⇧A` picks the next B, `D` diff highlight, `⇧D` toggles layout, `⇧←` / `⇧→` or drag moves the split) | `compare` (`changed_bbox` + numbers) and `view --compare PATH [--compare-mode split\|side-by-side] [--split 0..1] [--diff]` | `compare_images` (`changed_bbox` + numbers) |
| Ruler, palette, region statistics, diff export | no (magnifier provides point coordinate / `#rrggbb` / RGBA readout; no ruler or palette panel) | `measure ruler` / `measure palette` / `measure stats` / `measure diff [--out … --allow-writes]` | `measure_ruler` / `measure_palette` / `measure_stats` / `measure_diff` (read-only) |
| Colour management (ICC / HDR) | display colour pass with configurable rendering intent (M3-11); no full ICC CMM / HDR | `pick-color` / `histogram` `--rendering-intent` | `rendering_intent` on `pick_color` / `histogram`; `get_view_settings` / `set_view_settings` |
| Non-destructive editing workbench (UXH-05) | yes (`⇧E` edit mode; crop / mosaic / redact / adjust / rotate 90° / flip; reorderable, hideable, undoable op stack; non-destructive export copy) | `batch` (`crop`, `rotate`, `flip`, `annotate` rect/arrow/text/mosaic, convert / resize / rename / copy / watermark) | `batch` (same ops, requires `--allow-writes` on the MCP server) |
| Context menus (UXH-08) | canvas, thumbnail strip and folder tree right-click menus with edge-aware placement and keyboard equivalents | — (local UI only) | — (local UI only) |
| Clipboard and file-manager reveal (UXH-09) | copy rendered PNG (`⌘⇧C`), absolute path, sampled `#rrggbb`, open containing folder | — (local UI only) | — (local UI only) |
| Shortcut sheet / command palette (UXH-10) | yes (`?` or Help → 快捷键与命令…; searchable single registry shared with native menus and shortcuts) | — (local UI only) | — (local UI only) |
| EN/ZH interface language layer (UXH-04) | yes (Settings → 界面 / 语言; 676 extracted catalog entries, no unextracted widget literals) | — (local UI only) | — (local UI only) |
| Full-screen slideshow and animated frames (BRW-04 / FMT-04) | yes (`Y`; interval / loop / random; animated GIF/WebP/APNG frame stepping under a bounded frame cache) | — (view state / UI) | — (view state / UI) |
| Optional sidecar packs and streaming watch (AGENT-18 / AGENT-19) | pack status surfaced in settings | `pack`, `watch` | `pack_list` / `pack_status` / `pack_install` / `pack_run` / `pack_reset`, streaming `watch` |
| Print | yes (⌘P / File menu / context menu / command palette; layout, PDF, preview and sidecar; see `PRINT-02`) | **no** (tracked as `UXH-12`) | **no** (tracked as `UXH-12`) |
| Explicit release status lookup (UXH-03) | yes (Help → 检查更新… / `⌥⌘U` / command palette; current vs latest version and release URL, offline fallback) | `check-updates [--source PATH\|URL]` | — (no background network by design) |

**2027-01-02 status:** the previously empty "Open an arbitrary image file" cell is closed (M1-18), as are the inspection (VIEW-02/03/05/06) and interaction (UXH-04/05/08/09/10) gaps. The remaining hard-rule 6 parity gap is printing: it is a GUI-only surface, explicitly tracked as `UXH-12` rather than silently waived. UXH-11 acceptance is now an offline automated walkthrough over the fixed task set ([`docs/ux/task-set.md`](ux/task-set.md), [`docs/ux/walkthrough-report.md`](ux/walkthrough-report.md)); no human participant data was fabricated, and an optional human session is retained as `POOL-08`.

## 4. Human–agent co-viewing: a shared view-state contract (draft)

The most valuable idea in this document is not a feature, it is a shape: **the view state is one JSON object that both the human and the agent read and write.** "Zoom into that button" and "I scrolled there myself" become the same operation on the same data.

### 4.1 Draft object

```json
{
  "schema_version": 1,
  "path": "E:/photos/DSC_0001.jpg",
  "image": { "width": 8640, "height": 5760, "orientation": 1 },
  "viewport": { "center_x": 4320.0, "center_y": 2880.0, "scale": 2.0, "rotation_deg": 0 },
  "selection": { "x": 4120, "y": 2790, "w": 800, "h": 600 },
  "display": { "canvas_px": [1512, 982], "device_pixel_ratio": 2.0 }
}
```

### 4.2 Rules

- **Coordinates are source-image pixels after EXIF orientation normalisation** (M1-20), origin top-left, x to the right, y down. No screen or window coordinates ever appear in this object.
- `selection` is `x, y, w, h` with integers and `w, h ≥ 1`; `null` when nothing is selected. An out-of-bounds selection is a structured `invalid_argument` error, never a silent clamp.
- `viewport.center_x / center_y` are floats clamped to the image bounds. `scale` is **device pixels per source pixel**, so 1:1 on a 2× display is `2.0`; `fit` is not a magic scale but the absence of a custom one (`"fit": true` may be added as an additive field).
- `rotation_deg` is restricted to `0 | 90 | 180 | 270`.
- Every object carries `schema_version`; field names are stable and changes are additive within a minor version, like the rest of the JSON contract.
- **Reading is free; changing the view is opt-in.** `get_view_state` / `get_view_settings` are read-only. `set_view_state` / `set_selection` / `set_view_settings` change UI state only — they never write to the image file — but they still require an explicit flag (working name `--allow-ui-control`), in the same spirit as `--allow-writes`. `set_view_settings` accepts `rendering_intent` (`relative-colorimetric` default or `perceptual`), `always_apply_color` and `hdr_tone_map`; the intent is part of the derived display tile cache key (M3-11).
- **Determinism.** The same state object must produce the same rendered frame, so a view state can be used as a test fixture and as a regression anchor.

### 4.3 Transport (decision required in `VIEW-05`)

An agent needs a channel to a *running* window. Candidates:

| Option | Pros | Cons |
| --- | --- | --- |
| **A. stdio control channel** on `peekaboo view --control stdio` (newline-delimited JSON in/out while the GUI runs in the foreground) | matches the existing CLI/MCP patterns, no listener, no daemon, easy to test headlessly | one agent per window |
| B. File-based channel (GUI writes `view-state.json`, polls a command inbox) | trivial for scripts and editors | polling, stale state, cache-dir hygiene |
| C. MCP tool that attaches to a running GUI | nicest for agents | needs discovery of the session; risks growing a background service |

Recommendation: **A**, with B as a later convenience. It keeps "no daemon, no network, no background process" intact.

### 4.4 What this buys

- The human drags a selection; the agent reads exact source-pixel coordinates instead of guessing from a screenshot. (Landed with VIEW-05: a committed crop drag becomes the shared selection.)
- The agent says "look here"; the window actually scrolls there and highlights it. (Landed with VIEW-05: `set_view_state` under `--allow-ui-control`.)
- The same `pick-color`, `histogram`, `compare` and ROI reads work on the selection, whether a person or an agent made it.
- **VIEW-05 status:** the CLI commands `pick-color`, `histogram`, `compare`, `thumb` and the MCP tools `pick_color`, `histogram`, `compare_images`, `thumbnail` accept this `region` shape in source pixels (after EXIF orientation normalisation), validate it against display dimensions with a structured `invalid_argument` error (never clamped), report the region actually used, and read only covering tiles / streaming bands within the active memory profile. The shared view state itself is live on the stdio control channel (§4.3): `get_view_state`, `set_view_state` and `set_selection` exchange exactly this object, and get → set → get round-trips are stable by test.
- Screenshot-driven test pipelines (for example mobile UI automation) can assert on pixels and coordinates instead of asking a model to eyeball a full-screen capture.

## 5. Requirements registered from this document

| ID | Title | Area | Priority | Depends on |
| --- | --- | --- | --- | --- |
| `VIEW-01` | Viewing excellence spec: dimensions, parity matrix, view-state contract draft | docs | P1 | — |
| `VIEW-02` | Inspection toolkit: magnifier with pixel grid, minimap, channel view | app | P1 | M1-18 |
| `VIEW-03` | A/B comparison: side-by-side and split slider | app | P1 | M1-18 |
| `VIEW-04` | Region (ROI) parameter across read commands and MCP tools | cli | P1 | M1-19 |
| `VIEW-05` | Shared view state between human and agent (transport decision + get/set) | mcp | P1 | M1-18, VIEW-01 |
| `VIEW-06` | Measurement and sampling: ruler, palette, region statistics, diff export | core | P2 | M1-19 |

**VIEW-06 status (implemented):** `core::measure` provides `measure_ruler`, `palette_region` / `palette_tiles` (fixed 32,768-bucket 5-bit/channel palette under the active quota), `region_stats` / `region_stats_tiles`, and `diff_highlight` / `export_diff_highlight_with_profile` (streaming bands, staging write path, never touching inputs). CLI `peekaboo measure <ruler|palette|stats|diff>` and MCP `measure_ruler` / `measure_palette` / `measure_stats` / `measure_diff` expose the same JSON; PNG diff export is CLI-only with `--allow-writes`.

**VIEW-03 status (implemented):** `core::compare_view` holds the pure A/B geometry and in-place dirty-rect compositing (`CompareMode::{Split, SideBySide}`, `ComparePanes`, `pane_viewport`, `split_x`, `split_fraction_from_x`, `compose_in_place`), with no full-frame allocation: B is rendered through its own tile-backed `PreparedImage` into a canvas-sized framebuffer and composited into A's framebuffer over the union of dirty rects (expanded to counterpart pixels in side-by-side diff-highlight mode). Zoom, pan and rotation stay synchronised through `pane_viewport` and fit/clamp to pane A, so different-sized images never shift relative to each other. `core::analysis::PixelDiff` adds `changed_bbox` computed during the existing streaming band comparison (no extra decode or frame buffer). GUI shortcuts: `A` enters/leaves comparison (B defaults to the next image in the strip, `⇧A` cycles B), `D` toggles diff highlight (magenta tint on differing source pixels), `⇧D` switches split ↔ side-by-side, `⇧←`/`⇧→` nudge the split by 5 % and dragging the divider sets it directly; the on-canvas badge reports mode, split percentage, differing-pixel count and bounding box, and `peekaboo compare` / MCP `compare_images` return the same `changed_bbox` JSON. `peekaboo view --compare PATH [--compare-mode ...] [--split ...] [--diff]` launches the GUI directly into comparison.

**VIEW-02 status (implemented):** `core::inspect` holds the pure channel-isolation (`Channel`, `isolate_pixel`, `isolate_rect_in_place`, `luma_u8`), magnifier sampling (`sample_grid` through `TileCache::with_tile`, overview fallback while tiles prepare, `magnifier_window`, `magnifier_patch`) and minimap layout (`minimap_layout`, click-to-jump `box_to_image`, `viewport_rect`) code. The GUI overlays are off by default with discoverable shortcuts (`L` magnifier, `O` minimap, `V` channel cycle) listed in the sidebar and `?` hint; the channel view isolates in place over the dirty framebuffer rect rendered from tiles (no full-frame allocation) and shows an on-canvas channel badge; the minimap raster is bounded by `MINIMAP_MAX_EDGE` (192 px). The parity row above is backed by CLI `peekaboo inspect` and MCP `inspect`, which return the same grid, centre pixel, isolated value and structured `invalid_argument` errors.

Deliberately **not** registered here, to avoid duplicating existing work: the image-to-tile ingest pipeline (M1-18), streaming agent reads (M1-19), EXIF orientation (M1-20), lazy histogram (M1-21), GPU upload churn (M1-22), window-before-load (M1-23), MCP parity for existing commands (M2-14), ICC/HDR (M3-04), extra codecs (M3-05), AI packs (M4-02 / M4-03).

## 6. Guardrails

Excellence is not feature count. Every requirement above must stay inside the existing hard rules and gates:

- **Hard rules** from [ARCHITECTURE.md](ARCHITECTURE.md): never decode a whole image for display; scope and drop buffers through the quota manager; no runtime / GC / WebView / JS / model weights in the core; `core` depends on no UI or windowing crate; new dependencies are justified with binary-size and memory impact; GUI capabilities get a CLI/JSON equivalent; AI stays an opt-in sidecar; agent writes stay opt-in.
- **Gates** from [BENCHMARKS.md](BENCHMARKS.md): `peekaboo-gui` ≤ 4.0 MiB, window-visible and footprint ceilings, pan p95 ≤ 16 ms. A viewing feature that breaks a gate is not done; record the miss, do not move the gate.
- **Progressive disclosure** (§2): professional tools are opt-in surfaces, not default chrome.
- **No network, no telemetry, no daemon** — including for the co-viewing channel (§4.3).

## 7. Non-goals

- Not a photo editor: no destructive retouching, no layer model, no catalogue database that owns the user's files.
- Not a semantic describer: describing, captioning or chatting about an image belongs to models, which call Peekaboo for exact pixels and coordinates.
- Not a background service, a cloud product or a plugin marketplace.

## 8. Deferred ideas (not committed)

Terminal viewing (Sixel / Kitty / iTerm / block-character previews for SSH and container sessions), similarity clustering and duplicate detection, EXIF timeline and location browsing, annotation and redaction export, OCR as a selectable text layer. Each is a good idea that belongs in a later spec; none is registered as a requirement yet.

## 9. Product design: scanning, indexing, archiving, browsing, associations, zoom, formats

Good viewing starts before a file is open. This section covers the surface around the canvas. The same two rules apply: parity (GUI capability ⇔ CLI/JSON) and progressive disclosure.

### 9.1 Global offline scan, in layers

Principles: offline, read-only, never moves or renames user files, no background process, and **the user names the roots** — never a silent whole-disk scan.

| Layer | Reads | Cost | Produces |
| --- | --- | --- | --- |
| **L0** | directory entries only | cheapest | path, size, mtime, folder tree |
| **L1** | the first few KB of each file | cheap | format (magic), width / height, colour type, key EXIF (capture time, camera, orientation) |
| **L2** | pixels, bounded and queued | expensive | thumbnails (JPEG scaled IDCT; PNG still decodes fully — the one documented exception to hard rule 1) |
| **L3** | pixels, on open only | most expensive | tiles and the full-resolution view (M1-18, M1-19) |

- Each layer is independently resumable and re-runnable, and a lower layer never blocks a higher one: the grid shows L0 + L1 immediately and fills thumbnails in as L2 completes.
- L1 reuses the header-only paths that already exist (`core::inspect`, `read_exif`, the M3-06 sniffer) and reads one buffer per file instead of opening it twice.
- Traversal uses std threads with bounded channels (no async runtime), streams results while it works, and skips hidden, system and recycle directories by default behind an explicit include / exclude list.
- No filesystem watcher, no daemon: refreshing is an explicit command (`peekaboo index refresh`) that the user may schedule with their own OS scheduler.
- **Design targets, not measurements:** L0 in the tens of thousands of entries per second, L1 well under a millisecond per file on SSD, a first L0 + L1 pass over 100k images in minutes. No number may be claimed before it is in [BENCHMARKS.md](BENCHMARKS.md) with platform, commit and command.

### 9.2 Index storage and incremental refresh

- The index is a **rebuildable cache, never the source of truth**. Deleting it loses nothing, and user files are never modified, moved or renamed.
- Fingerprint is `(path, size, mtime)`; only changed entries are re-read at L1 and removed entries become tombstones.
- **Choice recorded in `IDX-02`: an atomic JSONL snapshot** (`<cache>/index.jsonl`), not SQLite and not fixed-size mmap records. One header line plus one JSON line per `(path, size, mtime_ns, l1, tombstone)` record; `serde_json` is already a core dependency, so the index adds **zero crates**, passes the MIT / Apache-2.0 audit and keeps the GUI under its ≤ 4.0 MiB gate. At ~150 B per image a 100k-image index is ~15 MB, inside the 64 MB index cap. `save` uses sibling temp + atomic rename, so a partially written index is never read as valid; `open` validates the header and every line and fails with `invalid_argument` on damage. `peekaboo index refresh` uses `LayeredScan::resume` so unchanged fingerprints reuse L1, removed paths become tombstones and `--compact` drops them explicitly. Content hashes are never computed. Fixed-size mmap records remain an option if profiling later shows JSONL parse time dominating a 100k-image refresh.
- Content hashes are not computed unless the user opts in; duplicate detection is a separate, later feature.

### 9.3 Cache budgets — three caches, three caps

| Cache | Rough size | Default cap (configurable) | Eviction |
| --- | --- | --- | --- |
| Index | ≈ 150 B per image (≈ 15 MB per 100k) | 64 MB | compact / rebuild |
| Thumbnails | 4–8 KB each at 128 px JPEG or WebP (≈ 0.4–0.8 GB per 100k) | 256 MB | LRU |
| Tiles (M1-18 prepared tiles) | depends on image size | 512 MB, or clear on exit | TTL + LRU |

- Thumbnails are stored as JPEG or WebP, never PNG (5–10× larger), and nothing is pre-generated for images that are not near the visible window.
- `peekaboo cache stats` and `peekaboo cache purge --what index|thumbs|tiles` emit JSON; the settings surface shows the same numbers with a one-click clear.
- Everything lives in the platform cache directory (`%LOCALAPPDATA%`, `~/Library/Caches`, `$XDG_CACHE_HOME`). Deleting that directory is always safe.
- **Implemented in `IDX-03` (`peekaboo-core::cache_policy`):** defaults are 64 MiB (`index.jsonl`), 256 MiB (`thumbs/*.jpg`) and 512 MiB (prepared `<key>/` tile entries plus `.codec/*` OS-codec proxies), with a 7-day tile TTL and an optional `退出时清空图块缓存` preference. Every cache write enforces the caps by LRU (oldest last-used first); tile expiry runs before LRU. On-disk thumbnails are always JPEG (`q=82`, atomic temp + rename), never PNG. `peekaboo cache stats` and `peekaboo cache purge --what index|thumbs|tiles|all` emit JSON with `schema_version: 1`, and the GUI settings dialog shows the same per-category numbers with one-click clear buttons.

### 9.4 Archiving is logical grouping, never moving files

- The default grouping is **the directory the image already lives in**. Overlays: capture date, format, resolution, camera, tags and stars.
- Collections are virtual. They live in the index, they reference paths, and they never copy or relocate anything. Exporting a collection to a folder is a `batch` operation: opt-in write, dry-run, no overwrite.
- Explicit non-goal: a managed library that renames files or moves them into its own folder structure.

**Implemented (`IDX-04`).** `peekaboo-core::Index` stores virtual collections in the JSONL header (`collections`, omitted while empty so older index files stay compatible) with `create_collection` / `add_to_collection` / `remove_from_collection` / `delete_collection` / `collection_live_paths`; members must be live indexed paths and edits only rewrite the rebuildable index file. `Index::group(GroupAxis)` groups live records by `directory` (default) or the `capture-date` / `format` / `resolution` / `camera` / `tags` overlays, with per-group counts, bytes and overlay facets (`tags` are the collection names containing a path). `Index::collection_export_plan` emits a batch plan of `copy` operations (new byte-identical `copy` op in `core::batch`, staging + no-overwrite + `--force` semantics shared with `convert`/`resize`; colliding names get `-2`, `-3` suffixes). The CLI exposes `peekaboo index groups` and `peekaboo index collections list|show|create|add|remove|delete|export` (dry-run unless `--allow-writes`), and MCP exposes `browse_groups`, `collections` (read-only) plus `collection_edit` and `collection_export` (opt-in write). Tests assert that scanning, grouping, collection edits and export leave every source file byte-identical and in place.

### 9.5 Global browsing

- A virtualised two-dimensional thumbnail wall (the current strip is one-dimensional) that decodes only the visible window plus overscan, with keyboard, wheel and trackpad navigation and a hold-to-preview gesture.
- View switch: folder tree, timeline, format, resolution, camera, tags. Filtering and search run against the index — path, format, size range, date range.
- Prev / next follows the current sort **across folder boundaries** instead of stopping at a directory edge, and the browsing context (which filter or folder you came from) is preserved when you return from a full-size view.
- **Deterministic sorting (`BRW-03`, `peekaboo-core::sort`):** one locale-free `peekaboo-natural-v1` comparator is shared by the thumbnail strip, layered scan, `peekaboo list` and MCP `list_images`. Numeric runs compare by value ignoring leading zeros (shorter original run wins equal values); ASCII letters compare case-insensitively with a code-point tie-break; the extension is compared last; non-ASCII compares by code point. `natural | name-bytes | mtime | captured | size | pixels` presets are available in CLI, MCP and GUI settings; `captured` falls back to mtime for entries without EXIF and marks `sort_fallback: "mtime"`.
- Targets at 100k images: filtering under 100 ms, wall scrolling at display refresh rate. Both need measurement before they are claimed.
- **Implemented in `BRW-01` (`peekaboo-core::browse` + `peekaboo-app::browse_wall`):** the third one-click preset 图墙 (`⌥3` / Window menu / titlebar) replaces the canvas with a 2D virtualised wall. Only cells in `visible_range` (viewport + 2 overscan rows) exist in the element tree and are decoded, with a bounded 12 MiB GPU thumbnail LRU; L0/L1 names, captions and group headers are rendered before thumbnails arrive. Six views (目录 / 时间 / 格式 / 分辨率 / 相机 / 标签) regroup in O(n), bare-key typing searches the index metadata (query, format, camera, tags, size and date filters), arrow keys / wheel / trackpad navigate across folder boundaries, click opens the full-size image, and hold (≥320 ms) shows an enlarged preview; view, filter, anchor and scroll position are restored when returning with `⌥3`. Measured at 100k images in [BENCHMARKS.md](BENCHMARKS.md#brw-01-global-browsing-100k-fixture): query filter 66.7 ms, composite filter 39.2 ms, wall-scroll geometry p95 0.000042 ms, 81 max visible cells, O(n) view switch 4.5–19.6 ms (cold full-model rebuild 1.29–1.36 s).

### 9.6 File associations: convenient, never pushy

Today: macOS declares a `Viewer` role for `public.image` plus common UTIs; Linux ships a `.desktop` with `MimeType=image/*` and becomes the default only after the user chooses it; Windows ships an **opt-in**, per-user, no-admin `associate.ps1` that delegates to `peekaboo assoc install` and writes `Peekaboo.Image` under `OpenWithProgids` without touching a default handler. That posture is right — keep it.

Convenience without bullying, implemented by `ASSOC-01`:

- An explicit "set as default viewer" action in the Settings dialog ("设为默认查看器…") hands off to the OS: Windows opens `ms-settings:defaultapps`, macOS opens System Settings, Linux runs `xdg-mime default peekaboo.desktop image/jpeg image/png`. Nothing happens at install time and the app never nags.
- Never write `UserChoice`; never install a shell extension or a permanent context-menu handler; never register autostart, a service or a scheduled task.
- Registering an extension is a promise: formats come from `format_capabilities()`. Built-in JPEG/PNG are eligible; optional HEIC/AVIF/JPEG XL are associated only when the `codec` pack is installed and verified (RAW requires an installed `raw` pack). Uninstalled families are reported as skipped.
- Everything is inspectable and reversible: `peekaboo assoc status` emits JSON (registered command, expected command, per-format availability/association), `assoc install`/`assoc remove` preview by default and require `--allow-writes` to act, and `remove` deletes only the ProgID tree, our `OpenWithProgids` values and parent keys that become empty (other viewers are preserved). `associate.ps1 [-DryRun] [-Remove]` is a thin wrapper around the same CLI.
- **Fixed in `ASSOC-01`:** the Windows script used to register `"peekaboo.exe" "%1"`, but the CLI requires a subcommand, so a double-clicked image failed with a usage error. The registered command is now `"<path to peekaboo.exe>" view "%1"`; `packaging/validate.py` asserts the actual `view "%1"` launch contract and the opt-in CLI delegation, in addition to the macOS/Linux declarations. A Windows integration test runs the registered command line with `%1` replaced by an image and verifies the clicked path reaches the GUI launcher.

### 9.7 Formats on demand: core, feature, or pack

Three tiers, decided by a written rule instead of a case-by-case argument:

| Tier | Formats | Rule |
| --- | --- | --- |
| **in-core** | PNG, JPEG (the only formats in the default binaries today) | always compiled; the default binary stays ≤ 4.0 MiB |
| **cargo feature** | none today (reserved; e.g. WebP, GIF, AVIF if the pure-Rust route is cheap) | compile-time opt-in; size cost stated in the PR |
| **runtime pack** | HEIC, AVIF, JPEG XL (`codec` pack), RAW (`raw` pack, planned, or OS codec), anything platform-bound | separate process on the M4-04 lifecycle (HTTPS + SHA-256, idle reaping, no telemetry) |

A codec may enter the default binary only if **all** of these hold: it adds ≤ 256 KiB to `peekaboo-gui`, the binary stays under its gate, the licence is MIT or Apache-2.0, and there is no patent encumbrance. Otherwise it is a feature or a pack. The M3-05 draft already concluded that HEIC / AVIF / JXL have pure-Rust MIT / Apache routes and that RAW needs a platform decoder or a sidecar; `FMT-01` records the policy, entry rule and measured size costs in [CODECS.md](CODECS.md#format-tiering-policy-fmt-01), and `FMT-02` the pack contract (capability handshake, region and decode-limit inputs, streamed raw output, timeouts, licence isolation). The `packs/codec` sidecar is implemented (M3-07) as a standalone local pack.

When a format needs a pack that is not installed, the answer is an explicit message naming the pack and its size plus one install command — never an automatic download, never a silent install, never a black canvas.

**macOS GUI status (FMT-03, FMT-04).** The viewer's OS-codec route (`macos_imageio.rs`) now covers
GIF, TIFF, BMP, ICO, PSD and SVG in addition to HEIC/HEIF, AVIF, WebP, JPEG XL and camera
RAW, with the same bounded proxy and thumbnail pipeline. Multi-frame sources report their
frame count, default to the first frame paused, and expose play/pause (`⌥空格`), frame stepping
(`⌥←` / `⌥→`) and a bounded 8-frame proxy cache (FMT-04). The CLI/MCP still report
`unsupported_format` for these families — only the macOS GUI has the ImageIO route, and
`FMT-01` / `FMT-02` remain the cross-platform policy.

### 9.8 Requirements registered from §9

| ID | Title | Area | Priority | Depends on |
| --- | --- | --- | --- | --- |
| `IDX-01` | Layered offline scan (L0–L3) with resumable, bounded-parallel traversal | core | P1 | — |
| `IDX-02` | Index storage format and incremental refresh | core | P1 | IDX-01 |
| `IDX-03` | Cache budgets: index, thumbnails, tiles; stats and purge | core | P1 | IDX-02 |
| `IDX-04` | Logical archiving by original directory plus virtual collections | cli | P1 | IDX-02 |
| `BRW-01` | Global browsing: virtualised thumbnail wall, view switch, cross-folder navigation | app | P1 | M1-18, IDX-01 |
| `ASSOC-01` | File associations: explicit default action, inspectable and reversible, fix the Windows launch command | dist | P1 | — |
| `ZOOM-01` | Smooth zoom and view switching | app | P1 | M1-18 (plus the tile-level repaint work, M1-30) |
| `FMT-01` | Format tiering policy: in-core, cargo feature, runtime pack | docs | P1 | — |
| `FMT-02` | Codec pack contract on the M4-04 lifecycle | core | P2 | M3-05, M4-04, FMT-01 |

### 9.9 Smooth zoom and the interaction map (`ZOOM-01`)

Every zoom gesture is **exponential** and **anchored**: the image point under the cursor, touch point or double-click stays fixed (keyboard `+` / `-` and toolbar buttons use the last pointer position, falling back to canvas centre). The zoom range is configurable in Settings → 交互 (`zoom_min_pct` / `zoom_max_pct`, default 2 %–800 %) and the step multiplier is configurable (`zoom_step_pct`, default 1.25× = 125 %). All zoom operations clamp to the configured range, then clamp the centre to the visible image extent.

| Gesture / key | Action | Discoverability |
| --- | --- | --- |
| Wheel / two-finger scroll | Smart mode: switch images; Zoom mode: anchored zoom; Ctrl or ⌘ + wheel always zooms | Settings → 交互, `W` cycles mode |
| Trackpad pinch / Ctrl+wheel | Continuous anchored zoom | Settings → 交互 |
| Drag canvas / arrow keys (`←` `→` `↑` `↓`) | Pan, clamped so image edges never move inside the viewport | `?` shortcut hint, Settings → 交互 |
| Double-click canvas | Toggle fit ↔ 1:1 (anchored at click; 1:1 snaps the centre to whole image pixels) | Settings → 交互 手势速查 |
| `+` / `=` and `-` / `_` | Zoom in / out by the configurable exponential step, anchored at the pointer | Bottom-right zoom pill, `?` hint |
| `0` | Restore the viewport from before the last discrete zoom / fit / 1:1 change | `?` hint, shortcut list |
| `Space` / `F` | Fit to window | Bottom-right zoom pill, `?` hint |
| `1` | Actual size 1:1, whole-pixel snapped | Bottom-right zoom pill, `?` hint |
| `Z` / `⇧Z` | Undo / redo non-destructive edits (not zoom) | `?` hint, edit toolbar |

Below `OVERVIEW_ZOOM_THRESHOLD` (0.6) the streaming renderer draws the low-resolution overview, which holds the frame during rapid zoom-out; resident tiles are **kept** across threshold crossings so returning to the sharp level reuses them without re-decoding (quota eviction still bounds memory). `StreamRenderer::render_dirty` repaints only newly exposed / invalidated tiles on a pan smaller than one tile, and `FrameCoalescer` caps GPUI `RenderImage` uploads to ≤ 30 Hz during partial dirty frames so the first frame after input arrives immediately while the sharp level settles within the 150 ms budget. `python3 benches/frame.py --mode pan|zoom --gate` measures both sweeps against the ADR 0001 ≤ 16 ms frame p95 gate; measured numbers live in [BENCHMARKS.md](BENCHMARKS.md).


## 10. Full-screen slideshow mode (`BRW-04`)

Press `Y`, choose **幻灯片播放 / 退出** in the Window menu, or click **幻灯片** in the titlebar to start immersive full-screen playback over the current thumbnail strip (folder, recursive scope or library collection). The same action, `Esc`, or **停止幻灯片** stops playback and exits the fullscreen state that slideshow entered itself; entering slideshow from an already-immersive window leaves fullscreen ownership unchanged.

| Control | Behaviour |
| --- | --- |
| `Y` / toolbar / Window menu | Start or stop slideshow (needs at least two images in the current strip) |
| `Space` | Pause / resume; resuming resets the interval deadline |
| `Esc` | Exit slideshow and restore the previous fullscreen state |
| `←` / `→` (or `[` / `]`) | Step backward / forward in the playback order and reset the interval |
| Window blur / deactivation | Pauses automatically with visible feedback; `Space` resumes |
| Image decode failure | Pauses automatically with a decode-error message; `Space` resumes or arrows skip |

Settings → 浏览 → **幻灯片播放** stores `slideshow_interval_secs` (2–30 s, default 5 s), `slideshow_loop` (default on) and `slideshow_random` (default off; deterministic Fisher–Yates permutation seeded per pass so every image is visited once before repeating). Changing any option while playing applies immediately and invalidates the pending timer. A canvas pill remains visible in immersive fullscreen with the interval, key hints and pause/failure feedback.

Each step calls the existing bounded `request_open` ingest/tile path: reduced preview first, then streamed tiles under the profile's `tile_cache_mb` quota; no full-resolution decode of the next slide is performed. Stopping clears pending tile prefetch and reclaims the neighbour-preview bucket, and switching slides drops the previous `PreparedImage` via the normal install path. `crates/peekaboo-app/src/slideshow.rs` holds the pure state machine (interval clamping, loop/random ordering, epoch-invalidated ticks, manual stepping, blur and decode-error pause) with eight unit tests; the GPUI shell only owns the timer and window activation observer.
