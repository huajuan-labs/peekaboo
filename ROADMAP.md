# Roadmap

## M0 — Foundation (in progress)

- [x] Repository, MIT license, README
- [x] `leanview info` — header-only inspection with JSON output
- [x] `leanview thumb` — downscaled thumbnail (temporary full-decode implementation)
- [x] `leanview budget` — memory policy as machine-readable JSON
- [x] CI: fmt, clippy, tests, release builds
- [ ] Reproducible memory benchmark scripts and first published numbers
- [ ] Package-manager distribution (winget, Scoop, brew cask, AUR)

## M1 — Viewer core

- [ ] `winit` window + `wgpu` renderer
- [ ] Tile decoder and LRU tile cache under a hard quota
- [ ] Streaming display: viewport + neighbor tiles only
- [ ] Pan / zoom / rotate / fit / 1:1 / compare
- [ ] Thumbnail strip with DCT-scale decoding for JPEG
- [ ] File association and Explorer context menu (Windows)

## M2 — Agent-native

- [ ] MCP server exposing image tools
- [ ] `--json` for every CLI subcommand
- [ ] Watch-folder workflow for screenshot-to-agent pipelines
- [ ] Read-only by default; explicit opt-in for any write operation

## M3 — Prosumer workflow

- [ ] Batch convert / rename / resize / watermark
- [ ] EXIF viewer and histogram
- [ ] Color management (ICC, HDR tone mapping)
- [ ] RAW / HEIC / AVIF / JPEG XL codec plugins

## M4 — Optional AI packs (sidecar processes)

- [ ] Local OCR pack (RapidOCR / ONNX)
- [ ] Upscale / denoise pack
- [ ] Background removal pack
- [ ] Idle shutdown, on-demand download, no telemetry
