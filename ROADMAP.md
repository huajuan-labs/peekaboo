# Roadmap

## M0 — Foundation (in progress)

- [x] Repository, MIT license, README
- [x] `peekaboo info` — header-only inspection with JSON output
- [x] `peekaboo thumb` — downscaled thumbnail (temporary full-decode implementation)
- [x] `peekaboo budget` — memory policy as machine-readable JSON
- [x] CI: fmt, clippy, tests, release builds on ubuntu / windows / macos
- [x] Architecture and UI stack decision ([ADR 0001](docs/adr/0001-ui-stack-and-architecture.md))
- [x] Workspace split: `core` / `cli` / `mcp` / `app` crates
- [x] Reproducible memory benchmark scripts and first published numbers
- [ ] Package-manager distribution (winget, Scoop, brew cask, AUR)

## M0.5 — UI stack spike (gate for M1)

- [x] CPUI shell: window, toolbar, canvas with custom drawing (spike at `spikes/m05-cpui`)
- [ ] Load a 50 MP JPEG full-screen on Retina, pan at 300 % zoom (Windows 1920×1080 pre-check done; Retina run pending)
- [ ] Measure p95 frame time, footprint and time-to-window; publish the numbers ([Windows pre-check report](docs/spikes/m0.5-report.md) published; macOS Retina numbers pending)
- [ ] Pass / fail against [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md); switch the shell to GPUI if it fails

## M1 — Viewer core

- [ ] In-house software renderer in `core`: tiled blit, zoom / pan / rotate / fit / 1:1
- [ ] Tile decoder and LRU tile cache under a hard quota
- [ ] Streaming display: viewport + neighbor tiles only, dirty-rect repaint
- [ ] Thumbnail strip with scaled decoding for JPEG
- [ ] Keyboard and trackpad gestures
- [ ] File association on macOS, Windows and Linux

## M2 — Agent-native

- [ ] MCP server (`peekaboo-mcp`, stdio) exposing image tools
- [ ] `--json` for every CLI subcommand
- [ ] Watch-folder workflow for screenshot-to-agent pipelines
- [ ] Read-only by default; explicit opt-in for any write operation
- [ ] Decoder swap to `zune-*` if benchmarks justify it

## M3 — Prosumer workflow

- [ ] Batch convert / rename / resize / watermark
- [ ] EXIF viewer and histogram
- [ ] Color management (ICC, HDR tone mapping)
- [ ] RAW / HEIC / AVIF / JPEG XL codecs as optional plugins or platform decoders

## M4 — Optional AI packs (sidecar processes)

- [ ] Local OCR pack (RapidOCR / ONNX)
- [ ] Upscale / denoise pack
- [ ] Background removal pack
- [ ] Idle shutdown, on-demand download, no telemetry
