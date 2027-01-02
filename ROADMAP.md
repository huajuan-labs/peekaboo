# Roadmap

## M0 — Foundation (done)

- [x] Repository, LICENSE (MIT at M0, relicensed to Apache-2.0 before public release), README
- [x] `peekaboo info` — header-only inspection with JSON output
- [x] `peekaboo thumb` — downscaled thumbnail (JPEG reduced-scale IDCT decode; PNG still full decode + downscale)
- [x] `peekaboo budget` — memory policy as machine-readable JSON
- [x] CI: fmt, clippy, tests, release builds on ubuntu / windows / macos
- [x] CI release artifacts: macOS universal `Peekaboo.app` `.zip`, Windows `.zip`, Linux `.tar.gz` + AppImage (glibc 2.28 baseline) with checksums
- [x] Architecture and UI stack decision ([ADR 0001](docs/adr/0001-ui-stack-and-architecture.md))
- [x] Workspace split: `core` / `cli` / `mcp` / `app` crates
- [x] Reproducible memory benchmark scripts and first published numbers
- [x] Package-manager manifests in repo (winget, Scoop, brew cask, AUR) — v0.2.0 manifests checksum-validated in `packaging/`; upstream channel submission deferred until after 1.0

## M0.5 — UI stack spike (gate for M1) — FAILED, shell switches to GPUI

- [x] CPUI shell: window, toolbar, canvas with custom drawing (spike at `spikes/m05-cpui`)
- [x] Load a 50 MP JPEG full-screen on Retina, pan at 300 % zoom (Windows pre-check + macOS Retina run done)
- [x] Measure p95 frame time, footprint and time-to-window; publish the numbers ([report](docs/spikes/m0.5-report.md))
- [x] Pass / fail against [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md): **FAILED on macOS Retina** (pan frame time PASS; 1:1 footprint and window-visible time FAIL; CI PASS) → switch the shell to GPUI; measured numbers in [BENCHMARKS.md](docs/BENCHMARKS.md) and [spikes/m0.5-report.md](docs/spikes/m0.5-report.md)
- [x] Real 50 MP camera JPEG follow-up (M05-05): 8640×5760 CC BY-SA photo, 300 % / 1:1 pan matches synthetic within noise; footprint deltas explained by tile-grid alignment ([report](docs/spikes/m0.5-report.md#real-50-mp-camera-jpeg-follow-up-m05-05))
- [x] Mmap read-only tile files (M05-06): `RawTileDecoder` maps tile files read-only; real 50 MP footprint drops across 1:1 pan, 300 % pan and static ([report](docs/spikes/m0.5-report.md#mmap-read-only-tile-files-m05-06), [BENCHMARKS](docs/BENCHMARKS.md#optimization-log-by-version))
- [x] Dirty-rect / partial repaint (M05-07): `StreamRenderer::render_dirty` skips unchanged frames and repaints only the union of old/new image rects with clipped blits; app and CPUI spike skip uploads when nothing changed; pan p95 unchanged ([report](docs/spikes/m0.5-report.md#dirty-rect--partial-repaint-m05-07))
- [x] Lazy startup and configurable tile quota (M05-08): first frame loads only visible tiles, ring prefetched from the first viewport change; quota via profile or `PreparedImage::open` ([report](docs/spikes/m0.5-report.md#lazy-startup-and-configurable-tile-quota-m05-08), [BENCHMARKS](docs/BENCHMARKS.md))
- [x] Spike assets cleaned up after review (M05-09): `spikes/m05-cpui/target/` and real-photo fixture deleted; regeneration commands documented in [SPIKE-M0.5.md](docs/SPIKE-M0.5.md#regenerating-the-spike-assets) and the spike README

## M0.5b — GPUI fallback spike (gate for M1 shell)

- [x] GPUI baseline on the Retina Mac: minimal and full-screen window-visible time and footprint breakdown; [report](docs/spikes/m0.5b-report.md), numbers in [BENCHMARKS.md](docs/BENCHMARKS.md)
- [x] If GPUI's Retina swapchain also exceeds 60 MB, amend ADR 0001 with a baseline-relative footprint criterion (amendments 2026-12-23 / 2026-12-23b)
- [x] Port the spike canvas / tile cache to GPUI; re-run 300 % pan p95, 1:1 footprint and window-visible time — render p95 and image working set PASS, window-visible time FAIL; [re-run](docs/spikes/m0.5-report.md#m05b-gpui-gate-re-run-m05b-05), numbers in [BENCHMARKS.md](docs/BENCHMARKS.md)
- [x] Confirm the GPUI shell in ADR 0001, README, ARCHITECTURE and DEVELOPMENT

## M1 — Viewer core

- [x] In-house software renderer in `core`: tiled blit, zoom / pan / rotate / fit / 1:1 (viewport math, framebuffer + tiled blit, LRU tile cache, streaming visible+neighbour display and dirty-rect repaint done)
- [x] Tile decoder and LRU tile cache under a hard quota (`peekaboo-core::cache`)
- [x] Streaming display: viewport + neighbour tiles only (`peekaboo-core::stream`)
- [x] Quota manager enforcing the lean / default / roomy profiles (`peekaboo-core::quota`, `peekaboo budget --profile`)
- [x] `peekaboo-gui` shell: window, toolbar, info sidebar, shortcuts (`crates/peekaboo-app`, GPUI, macOS + Windows + Linux x11/wayland)
- [x] Dirty-rect repaint in the renderer
- [x] Thumbnail strip with scaled decoding for JPEG
- [x] Keyboard and trackpad gestures
- [x] File association on macOS, Windows and Linux
- [x] Publish GUI benchmark numbers (idle, cold start, 50 MP peak) on macOS and Windows (M1-14; macOS + Windows published, misses recorded)
- [x] Windows GPUI shell: remove the macOS-only stub and embed the gpui manifest (M1-16)
- [x] Linux GPUI shell: enable x11/wayland backend and CI system dependencies (M1-17; visible window verified under Xvfb, continuous pan frame ticks require a desktop display link)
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

- [x] Batch convert / rename / resize / watermark (`peekaboo batch`, JSON plan + dry-run)
- [x] Logical archiving and virtual collections (IDX-04): `index groups` by original directory with capture-date / format / resolution / camera / tag overlays, index-stored virtual collections, and batch `copy` export (dry-run unless `--allow-writes`, no overwrite without `--force`)
- [x] EXIF viewer (M3-02): bounded pure-stdlib JPEG EXIF reader in `core`, `peekaboo exif` JSON and GUI sidebar rows
- [x] Histogram (M3-03): tile-bounded RGB + luma histogram in `core`, `peekaboo histogram` JSON and GUI sidebar chart computed from prepared tiles
- [x] Color metadata in info, index L1, MCP and GUI (M3-04)
- [x] Display color pass: ICC transform with generation-tagged derived tile cache (M3-09)
- [x] HDR tone mapping in the streaming tile path, opt-in and bounded (M3-10)
- [x] RAW / HEIC / AVIF / JPEG XL codecs as optional plugins or platform decoders
  - [x] M3-06: magic-number sniffing, `unsupported_format` error and `peekaboo formats` capability report ([CODECS.md](docs/CODECS.md))
  - [x] M3-07: local codec pack sidecar (`packs/codec`: HEIC/AVIF via heifer, JPEG XL via jxl-oxide to PNG; [PACKS.md](docs/PACKS.md#local-codec-pack-m3-07)); M3-05: offline platform decoder shims (macOS ImageIO, Windows WIC) and the CLI/MCP host route — RAW depends on an OS decoder being installed

## M4 — Optional AI packs (sidecar processes)

- [x] Local OCR pack (M4-01): macOS Vision sidecar in `packs/ocr/`, offline, no model download; `peekaboo pack run ocr` and MCP `ocr` tool
- [x] Upscale / denoise pack (M4-02)
- [x] Background removal pack (M4-03)
- [x] Idle shutdown, on-demand download, no telemetry (M4-04): `peekaboo-packs` sidecar lifecycle + `peekaboo pack` CLI; core viewer stays offline

## Design review follow-ups (2026-12-24)

Full evidence, consequences and recommendations: [docs/DESIGN-REVIEW-2026-12-24.md](docs/DESIGN-REVIEW-2026-12-24.md). All are recorded in `dev-loop/backlog.toml`.

- [x] Open arbitrary image files in the GUI through a bounded image-to-tile ingest pipeline (M1-18, P0)
- [x] Streaming tile decode for agent commands and real `QuotaManager` enforcement (M1-19, P0)
- [x] Normalise EXIF orientation across viewer, thumbnails and write paths (M1-20, P0)
- [x] Bound histogram cost: lazy sampling instead of scanning every tile on open (M1-21, P1)
- [x] Reduce GPU upload churn: partial texture update or frame coalescing (M1-22, P1)
- [x] Create the window first, load image/EXIF/histogram asynchronously; amend per-platform targets (M1-23, P1)
- [x] MCP parity: `exif`, `histogram`, `formats` read tools, opt-in `batch`, tool annotations (M2-14, P1)
- [x] Windows OCR sidecar using offline `Windows.Media.Ocr` (M4-05, P1): `packs/ocr-windows/`, `peekaboo ocr` alias, per-platform availability matrix
- [x] Documentation truth pass and known-limitations section (INF-06, P1)

## Code review follow-ups (2026-12-24)

Code-level defects, dishonest affordances and structural smells: [docs/CODE-REVIEW-2026-12-24.md](docs/CODE-REVIEW-2026-12-24.md). All are recorded in `dev-loop/backlog.toml`.

- [x] Surface render/decode failures in the GUI instead of swallowing them (M1-24, P1)
- [x] Viewport-aware pan clamping keeps image edges at viewport edges (M1-25, P1)
- [x] Harden prepared manifests and overview against corrupt or hostile input (M1-26, P1)
- [x] Stop the thumbnail strip behaving like dead navigation before M1-18 lands (M1-27, P1)
- [x] Move side effects out of `Render::render` and derive canvas size from laid-out bounds (M1-28, P2)
- [x] Thumbnail pipeline hygiene: bounded queue, key-based failure state, single BGRA copy (M1-29, P2)
- [x] Streaming renderer: tile-level dirty repaint, background prefetch, keep tiles across overview (M1-30, P2)
- [x] O(log n)/O(1) tile-cache eviction and reused tile fd or mmap (M1-31, P2)
- [x] Vectorised histogram accumulation and row-wise blit fast path (M1-32, P2)
- [x] Trim `peekaboo-gui` dependency bloat and gate GUI binary size (M1-33, P2)
- [x] Batch plans: typed validated ops, preflight, consistent overwrite policy, atomic writes (M2-15, P2)
- [x] Implement the watermark batch operation promised by M3-01 (M3-08, P2)
- [x] Measurement and sampling tools: ruler, palette, region statistics, diff export (VIEW-06, P2)
- [x] CI gate for the GUI: build, smoke open, footprint and binary size on macOS/Windows (INF-07, P2)
- [x] Windows CLI ceilings and cross-platform pan frame-time benchmark (`benches/frame.rs`) (INF-08, P2)

## Design follow-ups (2026-12-26)

- [x] Cache budgets and thumbnail store: index-side LRU, fingerprint validation, hysteresis eviction, rename migration, placeholder colours and disk floor (IDX-03)
- [x] Deterministic natural-order filename sorting shared by strip, list and MCP (BRW-03)
- [x] Layered neighbour-image prefetch with a dedicated quota bucket (M1-34)
- [x] Batch write journal, resume and receipts with hardened staging (M2-16)
- [x] Pack capability status, crash quarantine and manifest path validation (M4-06)
- [x] Stable Image Info Schema v1 shared by CLI, MCP, index L1 and GUI (INF-09)

## Performance practice follow-ups (2026-12-26)

- [x] ADR 0002: GPU is the compositor, not the compute engine — record the compute boundary and revisit triggers (INF-11, P2)
- [x] Profiling playbook: per-platform CPU and frame tools, and the boundary against GPU kernel profilers (INF-10, P2)
- [x] Report tail frame latency in GUI benchmarks: frame and interval p99 plus a hitch count (BENCH-04, P2)
- [x] Very large image benchmark (>100 MP): first frame, zoom frame interval, peak RSS, plus a resample-quality regression (BENCH-05, P2)

## Next requirements (2026-12-30)

- [x] Post-v0.2.0 documentation truth pass (INF-12, P0)
- [x] Verification provenance gate and legacy backfill (INF-13, P1)
- [x] Restore the GUI release binary to the ≤4 MiB product target (M1-35, P1)
- [x] Slideshow mode: interval, loop, random order and keyboard control (BRW-04, P2)
- [x] PSD/PSB composite preview through the codec pack (FMT-05, P1)
- [x] SVG/SVGZ raster preview through the codec pack (FMT-06, P1)
- [x] ICC rendering intent handling in the display colour pass (M3-11, P2)
- [x] Printing on Windows and Linux: system print flow or print-to-PDF (PRINT-02, P1)
- [x] Multi-image print layouts: contact sheet and page presets (PRINT-03, P2)
- [x] Windows local AI parity: upscale/denoise and background removal (M4-07, P1)
- [x] Generic local AI backend bridge for Linux and other hosts (M4-08, P2)
- [x] Close >100 MP footprint and window-visible gate misses (BENCH-06, P1)
- [x] Tail latency and headless pan coverage: Windows zoom p99, Linux Xvfb pan (BENCH-07, P1)

## Agent capability gaps (2027-01-01)

Multimodal agent perception / grounding / editing / verification gaps, with acceptance criteria and verification commands in `dev-loop/backlog.toml` and the four-stage comparison in [docs/AGENT-CAPABILITY-CHECKLIST.md](docs/AGENT-CAPABILITY-CHECKLIST.md):

- [ ] P0: `AGENT-01` MCP image content return, `AGENT-02` opt-in URL input, `AGENT-03` scoped write permissions
- [x] P1: `AGENT-04` crop/rotate/flip
- [x] P1: `AGENT-05` annotation
- [x] P1: `AGENT-06` perceptual hash dedup
- [x] P1: `AGENT-07` strip_metadata
- [x] P1: `AGENT-08` typed watch events
- [ ] P2: `AGENT-09` WebP/AVIF output + animated frames, `AGENT-10` MCP progress/resources, `AGENT-11` Linux OCR bridge

## Agent editing architecture (2027-01-01)

Deterministic-core + open-source-sidecar direction recorded in [ADR 0004](docs/adr/0004-agent-image-editing-sidecars.md) and tracked in `dev-loop/backlog.toml`:

- [x] P1: `AGENT-12` sidecar contract and pack governance
- [x] P1: `AGENT-14` IOPaint erase/inpaint/outpaint pack
- [x] P1: `AGENT-15` rembg CPU cutout pack
- [ ] P2: `AGENT-13` deterministic L2 colour grading/filters, `AGENT-16` optional GPU super-resolution and instruction-edit packs

## GUI parity and MCP surface completeness (2027-01-01)

- [x] P0: `AGENT-17` expose existing GUI local AI edit protocols (`retouch` / `agent plan` / `upscale` / `bgremove`) to CLI and MCP — shipped as MCP tools `plan_edits` (read-only) / `retouch_image` / `upscale_image` / `remove_background` and CLI subcommands `plan` / `retouch` / `upscale` / `bgremove` over a shared offline `peekaboo-sidecar` protocol driver with GUI-parity validation, structured errors, `--allow-writes` gating, output-to-new-PNG-only and OCR-style crash-loop quarantine
- [x] P1: `AGENT-18` MCP pack lifecycle tools
- [x] P1: `AGENT-19` streaming watch over MCP
- [ ] P2: `AGENT-20` MCP index/cache/measure-diff export parity, `AGENT-21` MCP protocol currency and integration tests

## Generative engine optimization (2027-01-01)

- [x] P1: `GEO-01` `llms.txt` + `llms-full.txt` machine entry, `GEO-03` README fact card and EN/ZH naming consistency
- [ ] P2: `GEO-02` citable FAQ/comparison pages from measured numbers, `GEO-04` agent-skill marketplace packaging, `GEO-05` AI visibility baseline and hit tracking

(Note: Google Search does not read `llms.txt` per its 2026-12 Search Central guidance; the GEO work is fact consistency and citable data, not keyword tricks.)

## Human-use polish (2027-01-01)

The viewing surface is already product-grade (UX/BRW/VIEW/PRINT green); the gaps are first-run friction, interaction inertia, language, and a real editing workbench.

- [ ] P0: `UXH-01` signed + notarized release (builds on done `DIST-03` tooling), `UXH-02` Homebrew/winget/scoop distribution
- [x] P1: `UXH-04` GUI i18n layer (EN/ZH, Settings → Interface Language, persisted in preferences.json)
- [x] P1: `UXH-05` interactive non-destructive editing workbench (rotate/flip in export stack, editable op list with reorder/toggle/remove, live preview, undo/redo, GUI/CLI golden-image parity)
- [x] P1: `UXH-08` native-style context menus on canvas, thumbnail strip and folder tree (every item maps to an existing command with a shortcut equivalent; edge-aware placement never obscures the image)
- [x] P1: `UXH-09` clipboard support (copy image as PNG, file path, sampled `#rrggbb` colour) and file-manager reveal, available from menus and shortcuts
- [x] P1: `UXH-10` persistent searchable shortcut/command palette (`?`, Help menu, grouped by viewing / editing / browsing / file, generated from the single registry)
- [x] P1: `UXH-11` automated usability walkthrough and visual polish review against the fixed task set (`docs/ux/task-set.md`, `docs/ux/walkthrough-report.md`; no human sessions)
- [x] P1: `UXH-03` explicit check-for-updates (user-initiated only, no background network)
- [ ] P2: `UXH-06` deferred human-browsing features (similarity/duplicates, EXIF timeline & location, OCR text layer), `UXH-07` in-app feedback entry without telemetry, `UXH-12` CLI/MCP print parity

## Product positioning (2027-01-01, ADR 0005)

One main line, two modes: an exceptionally good viewer by default, a capable photo editor on demand, sharing one non-destructive `EditOp` stack with agents. Hard contracts (no telemetry/daemon/auto-network, no silent overwrite, footprint ceilings) are preserved; consumer-grade features are an explicit candidate pool rather than exclusions.

- [ ] P2 (candidate pool, needs product prioritisation): `POOL-01` templates / one-tap beauty / filter recipes, `POOL-02` stickers / assets / collages, `POOL-03` portrait retouch, `POOL-04` favourites / ratings / file organisation, `POOL-05` video and frame export, `POOL-06` GUI colour management, `POOL-07` terminal viewing and OCR text layer

## Working the roadmap

Every item above (plus the hard rules, distribution plan and spike follow-ups) is tracked with IDs, acceptance criteria and verification commands in [`dev-loop/backlog.toml`](dev-loop/backlog.toml). Read [`dev-loop/README.md`](dev-loop/README.md) for the iteration protocol and run `python3 dev-loop/dev_loop.py next` to pick the next requirement.
