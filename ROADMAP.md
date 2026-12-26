# Roadmap

## M0 — Foundation (in progress)

- [x] Repository, LICENSE (MIT at M0, relicensed to Apache-2.0 before public release), README
- [x] `peekaboo info` — header-only inspection with JSON output
- [x] `peekaboo thumb` — downscaled thumbnail (JPEG reduced-scale IDCT decode; PNG still full decode + downscale)
- [x] `peekaboo budget` — memory policy as machine-readable JSON
- [x] CI: fmt, clippy, tests, release builds on ubuntu / windows / macos
- [x] CI release artifacts: macOS universal `Peekaboo.app` `.zip`, Windows `.zip`, Linux `.tar.gz` + AppImage (glibc 2.28 baseline) with checksums
- [x] Architecture and UI stack decision ([ADR 0001](docs/adr/0001-ui-stack-and-architecture.md))
- [x] Workspace split: `core` / `cli` / `mcp` / `app` crates
- [x] Reproducible memory benchmark scripts and first published numbers
- [x] Package-manager manifests in repo (winget, Scoop, brew cask, AUR) — v0.1.0 manifests checksum-validated in `packaging/`; upstream channel submission deferred until after 1.0

## M0.5 — UI stack spike (gate for M1) — FAILED, shell switches to GPUI

- [x] CPUI shell: window, toolbar, canvas with custom drawing (spike at `spikes/m05-cpui`)
- [x] Load a 50 MP JPEG full-screen on Retina, pan at 300 % zoom (Windows pre-check + macOS Retina run done)
- [x] Measure p95 frame time, footprint and time-to-window; publish the numbers ([report](docs/spikes/m0.5-report.md))
- [x] Pass / fail against [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md): **FAILED on macOS Retina** (300 % pan p95 3.83 ms PASS; 1:1 footprint 118.6 MiB FAIL; window visible 253–318 ms FAIL; CI PASS) → switch the shell to GPUI
- [x] Real 50 MP camera JPEG follow-up (M05-05): 8640×5760 CC BY-SA photo, 300 % / 1:1 pan matches synthetic within noise; footprint deltas explained by tile-grid alignment ([report](docs/spikes/m0.5-report.md#real-50-mp-camera-jpeg-follow-up-m05-05))
- [x] Mmap read-only tile files (M05-06): `RawTileDecoder` maps tile files read-only; real 50 MP footprint 1:1 pan −33.55 MiB / 300 % −12.89 MiB / static −11.94 MiB ([report](docs/spikes/m0.5-report.md#mmap-read-only-tile-files-m05-06), [BENCHMARKS](docs/BENCHMARKS.md#optimization-log-by-version))
- [x] Dirty-rect / partial repaint (M05-07): `StreamRenderer::render_dirty` skips unchanged frames and repaints only the union of old/new image rects with clipped blits; app and CPUI spike skip uploads when nothing changed; pan p95 unchanged (300 % 3.77→3.55 ms, 1:1 4.38→3.89 ms) ([report](docs/spikes/m0.5-report.md#dirty-rect--partial-repaint-m05-07))
- [x] Lazy startup and configurable tile quota (M05-08): first frame loads only visible tiles (2 vs 12 at 300 %), ring prefetched from the first viewport change; 1:1 loaded footprint 110.9 MiB vs panning working set 111.4 MiB (+0.5 MiB); quota via profile 32/48/96 MiB or `PreparedImage::open` ([report](docs/spikes/m0.5-report.md#lazy-startup-and-configurable-tile-quota-m05-08))
- [x] Spike assets cleaned up after review (M05-09): `spikes/m05-cpui/target/` and real-photo fixture deleted; regeneration commands documented in [SPIKE-M0.5.md](docs/SPIKE-M0.5.md#regenerating-the-spike-assets) and the spike README

## M0.5b — GPUI fallback spike (gate for M1 shell)

- [x] GPUI baseline on the Retina Mac: minimal and full-screen window-visible time, footprint breakdown — minimal 170.5 ms / 102 MB; full-display + 3024×1842 framebuffer 139 MB steady, 189 MB peak (69 MB IOSurface, 21 MB framebuffer + 25 MB GPU texture); [report](docs/spikes/m0.5b-report.md)
- [x] If GPUI's Retina swapchain also exceeds 60 MB, amend ADR 0001 with a baseline-relative footprint criterion (amendments 2026-12-23 / 2026-12-23b)
- [x] Port the spike canvas / tile cache to GPUI; re-run 300 % pan p95, 1:1 footprint and window-visible time — render p95 4.14 ms PASS, image working set 12 MB PASS, 1:1 251 MB peak / 240 MB steady, window visible 183 ms FAIL (≤ 150 ms); [re-run](docs/spikes/m0.5-report.md#m05b-gpui-gate-re-run-m05b-05)
- [x] Confirm the GPUI shell in ADR 0001, README, ARCHITECTURE and DEVELOPMENT

## M1 — Viewer core

- [x] In-house software renderer in `core`: tiled blit, zoom / pan / rotate / fit / 1:1 (viewport math, framebuffer + tiled blit, LRU tile cache, streaming visible+neighbour display and dirty-rect repaint done)
- [x] Tile decoder and LRU tile cache under a hard quota (`peekaboo-core::cache`)
- [x] Streaming display: viewport + neighbour tiles only (`peekaboo-core::stream`)
- [x] Quota manager enforcing the lean / default / roomy profiles (`peekaboo-core::quota`, `peekaboo budget --profile`)
- [x] `peekaboo-gui` shell: window, toolbar, info sidebar, shortcuts (`crates/peekaboo-app`, GPUI, macOS + Windows; Linux stub tracked as M1-17)
- [x] Dirty-rect repaint in the renderer
- [x] Thumbnail strip with scaled decoding for JPEG
- [x] Keyboard and trackpad gestures
- [x] File association on macOS, Windows and Linux
- [x] Publish GUI benchmark numbers (idle, cold start, 50 MP peak) on macOS and Windows (M1-14; macOS + Windows published, misses recorded)
- [x] Windows GPUI shell: remove the macOS-only stub and embed the gpui manifest (M1-16)
- [ ] Linux GPUI shell: enable x11/wayland backend and CI system dependencies (M1-17; `peekaboo-gui` is currently a stub on Linux)
- [x] Folder browsing: recursive-by-default open with explainable scan feedback (OPEN-04), one-click workspace presets (UX-03), left source-navigation folder tree (BRW-02) and bounded cached scope switching so toggling folder / recursive / library does not rescan from scratch (UX-07). Grid overview, metadata filtering and offline indexing remain scoped under BRW-01 / IDX-01 / IDX-02 for lightweight implementation — low footprint constrains implementation, not capability
- [x] Product-grade welcome/empty state (UX-04): clear primary CTA and drop target, thumbnail recents with readable labels, and no CLI/edit-tool hints in the GUI
- [x] Unobstructed viewing (UX-06): remove permanent canvas overlays and duplicate controls, and make immersive mode hide every floating element

## M2 — Agent-native

- [x] MCP server (`peekaboo-mcp`, stdio) exposing image tools (`image_info`, `list_images`, `budget`; opt-in `thumbnail`, `convert`, `rename`)
- [x] `--json` for every CLI subcommand (`thumb` emits JSON; `--json` forces compact output)
- [x] CLI `list` / `compare` / `pick-color`, structured error JSON and `schema_version: 1` across CLI + MCP
- [x] Watch-folder workflow for screenshot-to-agent pipelines (`peekaboo watch`)
- [x] Read-only by default; explicit opt-in for any write operation (`--allow-writes` for CLI `thumb` and MCP write tools)
- [x] Agent-agnostic Skill and MCP integration guide (`skills/peekaboo/SKILL.md`)
- [x] Decoder swap to `zune-*` if benchmarks justify it (M2-12: JPEG switched to streaming `zune-jpeg`, PNG kept on `image`)

## M3 — Prosumer workflow

- [x] Batch convert / rename / resize (`peekaboo batch`, JSON plan + dry-run); watermark not implemented
- [x] Logical archiving and virtual collections (IDX-04): `index groups` by original directory with capture-date / format / resolution / camera / tag overlays, index-stored virtual collections, and batch `copy` export (dry-run unless `--allow-writes`, no overwrite without `--force`)
- [x] EXIF viewer (M3-02): bounded pure-stdlib JPEG EXIF reader in `core`, `peekaboo exif` JSON and GUI sidebar rows
- [x] Histogram (M3-03): tile-bounded RGB + luma histogram in `core`, `peekaboo histogram` JSON and GUI sidebar chart computed from prepared tiles
- [ ] Color metadata in info, index L1, MCP and GUI (M3-04)
- [ ] Display color pass: ICC transform with generation-tagged derived tile cache (M3-09)
- [ ] HDR tone mapping in the streaming tile path, opt-in and bounded (M3-10)
- [ ] RAW / HEIC / AVIF / JPEG XL codecs as optional plugins or platform decoders
  - [x] M3-06: magic-number sniffing, `unsupported_format` error and `peekaboo formats` capability report ([CODECS.md](docs/CODECS.md))
  - [x] M3-07: local codec pack sidecar (`packs/codec`: HEIC/AVIF via heifer, JPEG XL via jxl-oxide to PNG; [PACKS.md](docs/PACKS.md#local-codec-pack-m3-07)); platform decoders and RAW remain open (M3-05)

## M4 — Optional AI packs (sidecar processes)

- [x] Local OCR pack (M4-01): macOS Vision sidecar in `packs/ocr/`, offline, no model download; `peekaboo pack run ocr` and MCP `ocr` tool
- [ ] Upscale / denoise pack
- [ ] Background removal pack
- [x] Idle shutdown, on-demand download, no telemetry (M4-04): `peekaboo-packs` sidecar lifecycle + `peekaboo pack` CLI; core viewer stays offline

## Design review follow-ups (2026-12-24)

Full evidence, consequences and recommendations: [docs/DESIGN-REVIEW-2026-12-24.md](docs/DESIGN-REVIEW-2026-12-24.md). All are recorded in `dev-loop/backlog.toml`.

- [x] Open arbitrary image files in the GUI through a bounded image-to-tile ingest pipeline (M1-18, P0)
- [ ] Streaming tile decode for agent commands and real `QuotaManager` enforcement (M1-19, P0)
- [ ] Normalise EXIF orientation across viewer, thumbnails and write paths (M1-20, P0)
- [x] Bound histogram cost: lazy sampling instead of scanning every tile on open (M1-21, P1)
- [ ] Reduce GPU upload churn: partial texture update or frame coalescing (M1-22, P1)
- [ ] Create the window first, load image/EXIF/histogram asynchronously; amend per-platform targets (M1-23, P1)
- [x] MCP parity: `exif`, `histogram`, `formats` read tools, opt-in `batch`, tool annotations (M2-14, P1)
- [x] Windows OCR sidecar using offline `Windows.Media.Ocr` (M4-05, P1): `packs/ocr-windows/`, `peekaboo ocr` alias, per-platform availability matrix
- [ ] Documentation truth pass and known-limitations section (INF-06, P1)

## Code review follow-ups (2026-12-24)

Code-level defects, dishonest affordances and structural smells: [docs/CODE-REVIEW-2026-12-24.md](docs/CODE-REVIEW-2026-12-24.md). All are recorded in `dev-loop/backlog.toml`.

- [ ] Surface render/decode failures in the GUI instead of swallowing them (M1-24, P1)
- [ ] Viewport-aware pan clamping keeps image edges at viewport edges (M1-25, P1)
- [ ] Harden prepared manifests and overview against corrupt or hostile input (M1-26, P1)
- [x] Stop the thumbnail strip behaving like dead navigation before M1-18 lands (M1-27, P1)
- [ ] Move side effects out of `Render::render` and derive canvas size from laid-out bounds (M1-28, P2)
- [ ] Thumbnail pipeline hygiene: bounded queue, key-based failure state, single BGRA copy (M1-29, P2)
- [ ] Streaming renderer: tile-level dirty repaint, background prefetch, keep tiles across overview (M1-30, P2)
- [ ] O(log n)/O(1) tile-cache eviction and reused tile fd or mmap (M1-31, P2)
- [ ] Vectorised histogram accumulation and row-wise blit fast path (M1-32, P2)
- [ ] Trim `peekaboo-gui` dependency bloat and gate GUI binary size (M1-33, P2)
- [ ] Batch plans: typed validated ops, preflight, consistent overwrite policy, atomic writes (M2-15, P2)
- [ ] Implement the watermark batch operation promised by M3-01 (M3-08, P2)
- [ ] CI gate for the GUI: build, smoke open, footprint and binary size on macOS/Windows (INF-07, P2)
- [ ] Windows CLI ceilings and cross-platform pan frame-time benchmark (`benches/frame.rs`) (INF-08, P2)

## Design follow-ups (2026-12-26)

- [ ] Cache budgets and thumbnail store: index-side LRU, fingerprint validation, hysteresis eviction, rename migration, placeholder colours and disk floor (IDX-03)
- [ ] Deterministic natural-order filename sorting shared by strip, list and MCP (BRW-03)
- [ ] Layered neighbour-image prefetch with a dedicated quota bucket (M1-34)
- [ ] Batch write journal, resume and receipts with hardened staging (M2-16)
- [ ] Pack capability status, crash quarantine and manifest path validation (M4-06)
- [ ] Stable Image Info Schema v1 shared by CLI, MCP, index L1 and GUI (INF-09)

## Performance practice follow-ups (2026-12-26)

- [ ] ADR 0002: GPU is the compositor, not the compute engine — record the compute boundary and revisit triggers (INF-11, P2)
- [ ] Profiling playbook: per-platform CPU and frame tools, and the boundary against GPU kernel profilers (INF-10, P2)
- [ ] Report tail frame latency in GUI benchmarks: frame and interval p99 plus a hitch count (BENCH-04, P2)
- [ ] Very large image benchmark (>100 MP): first frame, zoom frame interval, peak RSS, plus a resample-quality regression (BENCH-05, P2)

## Working the roadmap

Every item above (plus the hard rules, distribution plan and spike follow-ups) is tracked with IDs, acceptance criteria and verification commands in [`dev-loop/backlog.toml`](dev-loop/backlog.toml). Read [`dev-loop/README.md`](dev-loop/README.md) for the iteration protocol and run `python3 dev-loop/dev_loop.py next` to pick the next requirement.
