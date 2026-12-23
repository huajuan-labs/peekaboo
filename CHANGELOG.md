# Changelog

All notable changes are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/). The project is pre-1.0, so anything may change.

## [Unreleased]

### Added

- M0.5 CPUI spike: `spikes/m05-cpui/` (pinned `cpui = 0.4.3`), tile preparation, 32 MiB LRU cache, `Frame::pixels` canvas, 300 % pan benchmark and cross-platform CI workflow.
- M0.5b GPUI baseline spike: `spikes/m05b-gpui/` (minimal 800×600 window and full-display `gpui_fullscreen` with a 3024×1842 software framebuffer, `gpui = 0.2.2` pinned, `runtime_shaders`) and `docs/spikes/m0.5b-report.md` — minimal window visible 170.5 ms median, idle `phys_footprint` 102 MB; full-display window with framebuffer 140.7 ms, 139 MB steady / 189 MB peak (68.9 MB IOSurface + 21.2 MB framebuffer + 25.3 MB GPU texture).
- M05B-04 GPUI port: `spikes/m05b-gpui` is now a library (`canvas`, `prep`, `viewport` — the M0.5 software renderer, 32 MiB LRU tile cache and viewport math) plus the `gpui_viewer` binary that displays our framebuffer through `RenderImage`/`img()` and forwards drag/wheel/keys; regression tests cover fit zoom, 1 px tile seams and eviction-before-draw.
- `peekaboo-core::viewport` — pure viewport math: zoom, pan, quarter-turn rotation, fit, 1:1, zoom-at-anchor, visible tile range and tile destination rects (`ceil` edges); headless unit tests carry over the fit-zoom and 1 px seam regressions across fit / 1:1 / rotate / fractional pan.
- `peekaboo-core::render` — RGBA8 `Framebuffer`, `TileRef`, nearest-neighbour `blit_tile` (clips to the framebuffer, `ceil` destination rects so adjacent tiles abut) and `blit_overview` for low-zoom letterboxed overview drawing; headless tests cover seams/holes across fit / 1:1 / rotate / fractional pan, clockwise rotation of tile quadrants, edge clipping and overview letterboxing.
- `peekaboo-core::cache` — `TileGrid`, `TileData`, `TileDecoder` (`RawTileDecoder` for the offline raw-RGBA tile format, `RegionDecoder` over an in-memory buffer) and a bounded byte-quota LRU `TileCache` with `with_tile` (load → draw → release) so eviction never leaves holes; tests cover the quota invariant, LRU order, oversized-tile rejection and the eviction-before-draw regression under a tiny quota and rotation.
- `peekaboo-core::stream` — `StreamRenderer` streaming display: overview below 60 % zoom, otherwise prefetch the one-tile neighbour ring, blit only visible tiles inside `with_tile`, then release every tile outside visible + neighbours (`TileCache::retain_tiles`); a 50 MP image at 300 % decodes 12 of 204 tiles and keeps only those resident (tests cover panning release, overview path, tiny-quota drawing and off-screen viewports).
- `peekaboo-core::quota` — `Profile` (lean 96 MB / default 140 MB / roomy 256 MB), `Budget::for_profile`, `QuotaManager` with per-category caps, RAII `Reservation` guards (resizable) and `QuotaError`; `peekaboo budget [--profile …]` now prints the enforced caps and rejects unknown profiles.
- `peekaboo thumb` — now emits JSON on stdout (`{"path": "<out>"}`) instead of a bare path; `--json` is accepted on every subcommand (before or after the name) and forces compact single-line JSON, so all three subcommands satisfy the machine-readable contract.
- Read-only by default (M2-11): `peekaboo thumb` now requires `--allow-writes` (denied writes exit 1 with a stderr error and no stdout), and `core::write_thumbnail` refuses to overwrite the input file even when `--out` points at it; MCP write tools share the same `--allow-writes` grant.
- `peekaboo-core::ops` + MCP write tools — `convert_image` and `rename_image` honour `DecodeLimits` and never overwrite the input or an existing destination; exposed as MCP `convert` / `rename` tools (3 read-only + 3 write tools total). Write tools are off by default, require `--allow-writes`, and return a structured `is_error: true` result when denied.
- `peekaboo-mcp` — MCP stdio server (newline-delimited JSON-RPC 2.0, protocol `2024-11-05`, no SDK dependency): `initialize`, `ping`, `tools/list`, `tools/call`; read-only tools `image_info`, `list_images`, `budget` over `peekaboo-core`, plus `thumbnail` gated behind `--allow-writes` (write tools disabled by default). No threads, network or background processes; 10 unit tests + stdio smoke test.
- `peekaboo-core::decode` — explicit `DecodeLimits` (max dimensions 32,768 px, buffer cap from the profile's `decode_buffers_mb`: 16 / 24 / 48 MB) enforced before any pixel allocation via `image::Limits` and `zune_jpeg` options; `DecodeError` reports oversized dimensions, allocation limits, truncated headers and I/O errors; `inspect`, `decode_limited` and `write_thumbnail_with_limits` now honour the caps (tests cover crafted decompression-bomb headers, explicit caps and truncated headers).
- `peekaboo-core::thumb` — `peekaboo thumb` decodes JPEG at a native reduced IDCT scale (1/2, 1/4 or 1/8, the most reduced scale that still covers `--size`) instead of the full image; a 50 MP JPEG thumbnail peaks at 31.3 MB RSS instead of 168.5 MB. New direct dependency `zune-jpeg` (already linked through `image`, same 0.5.17 version, MIT / Apache-2.0 / Zlib): +16 bytes on the release binary.
- `peekaboo-core::prepared` — `PreparedImage::open(dir, quota_bytes)` reads a prepared tile directory (`manifest.json` + raw RGBA tiles + overview PNG) and renders through `StreamRenderer`, so the viewer never decodes the original image. Uses the workspace `serde_json` already linked by the CLI.
- `peekaboo-app` — `peekaboo-gui [--cache-dir DIR] [--profile …]` GPUI shell: custom title bar with toolbar (fit, 1:1, zoom −/+, rotate, zoom readout), canvas painting the core framebuffer, info sidebar (image info, memory budget, discoverable shortcuts, read-only status), thumbnail-strip placeholder, and keyboard shortcuts forwarded to core `Viewport` operations. macOS-only GPUI dependency (`=0.2.2`, the version validated by the M0.5b spike, MIT/Apache-2.0); other platforms build a stub binary. `gpui` enables `image` 0.25 default codecs in the shell build (core/CLI/MCP binaries are unaffected); `serde_json` is dev-only.
- `peekaboo-app::theme` — hand-synced subset of `design/tokens.json` (M1-10 replaces it with the generated module).
- M05B-05 GPUI gate re-run (`docs/spikes/m0.5-report.md` §M0.5b GPUI gate re-run): 300 % pan p95 render **4.14 ms** / frame interval 8.65 ms (PASS), 50 MP 1:1 **251 MB peak / 240 MB steady** = 12 MB image working set over the 239 MB same-build baseline (PASS), window visible **183 ms** (FAIL ≤ 150 ms). Fixed a 22 MB/frame `RenderImage` sprite-atlas leak found during the port (`7a5506a`). ADR 0001 re-baselined (2026-12-23b): total ≤ 299 MB peak / ≤ 275 MB steady.
- macOS window-visible measurement tool `spikes/m05-cpui/tools/measure_window_visible.swift` (CGWindowList, 2 ms poll).
- **dev loop:** `dev-loop/backlog.toml` with all requirements (ids, acceptance, verify commands, dependencies), `dev-loop/dev_loop.py` (`lint` / `status` / `list` / `show` / `next` / `start` / `verify` / `done` / `reopen`) and `dev-loop/README.md` iteration protocol; CI workflow `.github/workflows/dev-loop.yml`. `done` now gates on `verify` (re-runs it, records `verified_at` / `verified_head`, override only via `--skip-verify --note`), and `start` records an exclusive session claim (`--session` / `$DEV_LOOP_SESSION`) so concurrent agents cannot claim or close the same item without `--force`.
- Repository scaffold: README, MIT license, CI on ubuntu / windows / macos, issue templates.
- `peekaboo info` — header-only inspection with JSON output.
- `peekaboo thumb` — downscaled thumbnail (temporary full-decode implementation).
- `peekaboo budget` — memory policy as JSON.
- Architecture and UI stack decision: [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md).
- Documentation set: CLI reference, development guide, benchmarks, agent-native contract, distribution plan, M0.5 spike plan, security policy.
- Design tokens for the CPUI shell ([docs/DESIGN-TOKENS.md](docs/DESIGN-TOKENS.md), `design/tokens.json`), extracted from the Ardot UI draft.
- Cargo workspace split into `peekaboo-core`, `peekaboo-cli`, `peekaboo-mcp` and `peekaboo-app`, keeping the `peekaboo` binary and JSON contract unchanged.
- Reproducible benchmark scripts (`benches/mem.ps1`, `benches/mem.sh`, `benches/gen_fixture.py`) and Windows CLI measurements.

### Changed

- `peekaboo_core::render::BACKGROUND_RGB` now matches design token `bg-canvas` (`#050506`), so the core letterbox and the shell canvas use the same colour.
- M0.5 gate evaluated on macOS Retina: 300 % pan p95 3.83 ms (pass), 1:1 footprint 118.6 MiB and window-visible 253–318 ms (both fail — CPUI baseline costs), CI green. Per ADR 0001 the shell switches to GPUI; M0.5b GPUI baseline spike added to the roadmap and backlog.
- ADR 0001 amended (2026-12-23): the 60 MB absolute footprint gate is replaced by a baseline-relative criterion — image working set ≤ 60 MB over the measured GPUI full-display baseline (139 MB steady / 189 MB peak), total ≤ 199 MB steady / ≤ 249 MB peak on the reference Mac; the ≤ 40 MB idle and ≤ 150 MB peak product targets are recorded as missed by the shell baseline.
- `docs/adr/0001-ui-stack-and-architecture.md`, `docs/spikes/m0.5-report.md`, `ROADMAP.md`, `README.md`, `docs/ARCHITECTURE.md`, `docs/DEVELOPMENT.md`, `docs/BENCHMARKS.md` and `docs/DESIGN-TOKENS.md` updated for the gate outcome.

### Fixed

- `info` now uses the `image` 0.25 decoder API (`into_decoder`), which fixes a build failure on `image` 0.25.10.
