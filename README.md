<p align="center">
  <img src="design/logo/peekaboo.png" alt="Peekaboo logo" width="160" height="160">
</p>

# Peekaboo

**English** | [简体中文](README.zh-CN.md)

**A tiny, clean, agent-native image viewer written in Rust.**

> Status: **alpha (pre-1.0)**. The JSON CLI and MCP stdio server are usable today, and the GPUI viewer shell builds on macOS and Windows (Linux is still a stub, M1-17). `peekaboo-gui <image.jpg>` opens JPEG/PNG files directly through a bounded image-to-tile ingest pipeline (M1-18), while `--cache-dir` remains the explicit path for a prepared tile directory. Known alpha limitations are tracked in [docs/DESIGN-REVIEW-2026-12-24.md](docs/DESIGN-REVIEW-2026-12-24.md): EXIF orientation (1–8) is normalised across inspect, decode, viewer tiles, thumbnails, `pick-color`, `histogram` and `convert`/`batch` (M1-20), with write paths clearing the Orientation tag. Pixel commands (`pick-color`, `histogram`, `compare`, `convert` / `batch`) stream non-interlaced PNG and baseline JPEG without a full frame and honour `--profile` / `PEEKABOO_PROFILE` (M1-19). All numbers below are measured baselines; target misses are recorded explicitly rather than adjusted.
>
> 2026-12-23 (M0.5b GPUI gate re-run): frame time p95 **4.14 ms** (PASS ≤ 16 ms), image working set **12 MB** over the same-build baseline (PASS ≤ 60 MB), 50 MP 1:1 total **251 MB peak / 240 MB steady**, window visible **183 ms** (**FAIL** ≤ 150 ms; bare GPUI window 140.7 ms). [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md) is amended to a baseline-relative criterion (image working set ≤ 60 MB; total ≤ 299 MB peak / ≤ 275 MB steady on this Mac). Our software renderer cleared the frame-time gate at 3.83 ms p95 (CPUI) and 4.14 ms p95 (GPUI). See [the M0.5 report](docs/spikes/m0.5-report.md) and [the M0.5b report](docs/spikes/m0.5b-report.md).
>
> 2026-12-23 (**v0.1.0 baseline**, commit `dcdbadb`, release): GUI window visible **140.2 ms** (now PASS ≤ 150 ms; 50 MP **165.6 ms**), idle `phys_footprint` **141.0 MB**, 50 MP **144.0 MB** (**+3.0 MB over idle**), binaries 2.87 / 2.84 / 3.47 MiB; CLI `info` **2.91 MB / 4.56 ms**, `thumb` 50 MP **31.95 MB / 283.3 ms**, MCP round-trip **2.59 MB / 5.02 ms**. Frozen data: [docs/benchmarks/v0.1.0.json](docs/benchmarks/v0.1.0.json); regression gates, stretch targets and the per-version optimization log live in [docs/BENCHMARKS.md](docs/BENCHMARKS.md). The v0.1.0 baseline milestone also included `aa72859`, which streams JPEG thumbnails through a 1 MiB window and cuts 50 MP `thumb` peak RSS to **11.62 MB** (−63.6 %) at the same wall time.
>
> 2026-12-23 (**post-M3 baseline, commit `d551d65`**, macOS M4, release): GUI window visible **164.2 ms** idle / **219.6 ms** 50 MP, `phys_footprint` **108.0 MB** idle / **189.0 MB** 50 MP, binaries 3.08 / 2.92 / 3.61 MiB; CLI `info` **3.06 MB / 6.00 ms**. **Target misses (recorded, not adjusted):** idle window ≤ 40 MB (GPUI Retina baseline cost, see [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md)), 50 MP peak ≤ 150 MB / ≤ 160 MB gate (+81 MB over idle after the M3-03 background histogram pass), and 50 MP cold start < 200 ms. Data: [docs/benchmarks/v0.1.0-post-m3.json](docs/benchmarks/v0.1.0-post-m3.json); full target-by-target table in [docs/BENCHMARKS.md](docs/BENCHMARKS.md).
>
> 2026-12-24 (**Windows GUI baseline**, Windows reference machine, Windows 11 build 26300, i5-11400, commit `67b6946`, release): `peekaboo-gui` **4.58 MiB**, GUI window visible **284.5 ms** idle / **253.2 ms** 50 MP prepared tiles, peak working set **68.03 MB** idle / **88.23 MB** 50 MP (+20.2 MB). **Target misses (recorded, not adjusted):** idle working set ≤ 40 MB, idle/50 MP window visible (< 200 ms / ≤ 230 ms gate), and `peekaboo-gui` ≤ 4.0 MiB. Data: [docs/benchmarks/v0.1.0-post-m3-windows.json](docs/benchmarks/v0.1.0-post-m3-windows.json).

## Why

Most image viewers trade your RAM and patience for features you never asked for: background services, pop-ups, bundled installers. Peekaboo takes the opposite approach:

- **Tiny resident set** — target ≤ 40 MB idle window, hard memory budget with LRU eviction
- **Fast cold start** — target < 200 ms to first frame
- **No ads, no bundling, no telemetry, no background process**
- **Agent-native** — a JSON CLI and an MCP stdio server today
- **Apache-2.0 licensed** — open-source core with an explicit patent grant, no ads and no telemetry

## Stack (shell confirmed: GPUI)

- **UI shell:** **GPUI** (Zed) — the confirmed shell per [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md), after the CPUI 0.4.3 gate failed on macOS Retina and the M0.5b GPUI spike (baseline, full-display footprint, canvas port, gate re-run) completed. Open gaps: window visible 183 ms vs ≤ 150 ms; macOS and Windows shells are built (M1-16), Linux is still a stub (M1-17)
- **Image canvas:** our own software renderer inside `core`, so the shell stays replaceable (3.83 ms p95 while panning a 50 MP image at 300 % on Retina)
- **Evaluated and gated out:** CPUI 0.4.x — CPU-rendered, immediate mode; its own Retina full-screen window costs 66 MB of IOSurfaces and 160–222 ms to appear
- **CLI / MCP:** pure Rust, JSON, no UI dependency

Decision record, rejected alternatives and gate criteria: [docs/adr/0001-ui-stack-and-architecture.md](docs/adr/0001-ui-stack-and-architecture.md).

## What works today

```bash
cargo run --bin peekaboo --release -- info photo.jpg --pretty
cargo run --bin peekaboo --release -- thumb photo.jpg --size 128
cargo run --bin peekaboo --release -- budget
```

`info` reads **only the image header** — no pixel data is decoded. Output is JSON, ready for Claude, Codex, or your own tooling:

```json
{
  "path": "photo.jpg",
  "format": "Jpeg",
  "width": 4032,
  "height": 3024,
  "color_type": "Rgb8",
  "bytes": 2841932
}
```

Built-in pixel decoding covers **PNG and JPEG** (full JPEG decode streams through `zune-jpeg`; thumbnails use reduced-IDCT decoding). `peekaboo info` and `peekaboo formats` also recognise HEIC/HEIF, AVIF, JPEG XL and common camera RAW signatures from headers, and report each format's capability status; HEIC/AVIF/JXL pixel decoding is offered by an optional local sidecar pack ([`packs/codec`](packs/codec), M3-07) that decodes to PNG. EXIF orientation (1–8) is normalised on decode, thumbnails, conversion and inspection (M1-20); full colour management (ICC) is still in progress. Full field reference: [docs/CLI.md](docs/CLI.md); format policy and licences: [docs/CODECS.md](docs/CODECS.md).

Measured on macOS (release build, v0.1.0 baseline, commit `dcdbadb`): binaries `peekaboo` **2.87 MiB**, `peekaboo-mcp` **2.84 MiB**, `peekaboo-gui` **3.47 MiB**; `info` **2.91 MB / 4.56 ms**, `thumb` on a 50 MP JPEG **31.95 MB / 283.3 ms**, GUI window visible **140.2 ms** (50 MP footprint **144.0 MB**, +3.0 MB over idle). Frozen baseline: [docs/benchmarks/v0.1.0.json](docs/benchmarks/v0.1.0.json); see [docs/BENCHMARKS.md](docs/BENCHMARKS.md) for gates, stretch targets and the optimization log.

## Design principles

1. **Never decode the whole image for display.** Tile-based streaming, viewport + neighbor tiles only.
2. **Every allocation that matters goes through one quota manager.** Exceeding a budget triggers LRU eviction, not swapping.
3. **No GC, no runtime, no WebView.** A single Rust binary.
4. **AI is an optional sidecar, never part of the core.** Model packs are downloaded on demand, idle for 30s then exit.
5. **Machine-readable first.** Any capability the GUI has, the CLI exposes as JSON.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [ROADMAP.md](ROADMAP.md).

## Documentation

| Doc | What it covers |
| --- | --- |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | stack, crate layout, frame pipeline, memory budget, hard rules |
| [docs/adr/0001-ui-stack-and-architecture.md](docs/adr/0001-ui-stack-and-architecture.md) | UI stack decision: GPUI confirmed, CPUI gated out, gate criteria and amendments |
| [docs/CLI.md](docs/CLI.md) | every subcommand, JSON fields, exit codes |
| [docs/AGENT-NATIVE.md](docs/AGENT-NATIVE.md) | CLI/MCP contract, read-only default, planned MCP tools |
| [docs/VIEWING.md](docs/VIEWING.md) | viewing excellence: five dimensions, human/agent parity, shared view state, scanning / index / cache / associations / zoom / format policy |
| [`skills/peekaboo/SKILL.md`](skills/peekaboo/SKILL.md) | host-neutral agent skill for the JSON CLI and MCP stdio server |
| [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) | toolchain, commands, layout, dependency rules, fixtures |
| [docs/BENCHMARKS.md](docs/BENCHMARKS.md) | how to measure, version baselines, regression gates, stretch targets, optimization log |
| [docs/SPIKE-M0.5.md](docs/SPIKE-M0.5.md) | the CPUI spike plan and its pass criteria |
| [docs/DESIGN-TOKENS.md](docs/DESIGN-TOKENS.md) | UI design tokens for the GPUI shell: color, type, spacing, sizes, a11y notes |
| [docs/DISTRIBUTION.md](docs/DISTRIBUTION.md) | artifacts, signing, package managers, release checklist |
| [dev-loop/README.md](dev-loop/README.md) | requirement backlog, iteration protocol, `dev_loop.py` commands |
| [CONTRIBUTING.md](CONTRIBUTING.md) | hard rules and PR workflow |
| [SECURITY.md](SECURITY.md) | reporting, threat model |
| [CHANGELOG.md](CHANGELOG.md) | what changed |

## Roadmap

| Stage | Scope | Status |
| --- | --- | --- |
| M0 | Repo, CLI skeleton, benchmarks, CI | **done** (early v0.1.0 milestone completed; its MIT-era tag and release were retired before going public); manifests staged in repo for the first Apache-2.0 release |
| M0.5 | CPUI shell spike: 50 MP image, pan/zoom, memory and frame-time gate | **done — gate failed on Retina, shell switched to GPUI** |
| M0.5b | GPUI baseline + canvas port, re-run the gate | **done — GPUI confirmed** (frame p95 4.14 ms PASS, image working set 12 MB PASS) |
| M1 | GPUI shell + software tile renderer, quota manager, file association | **in progress** — macOS and Windows shells (M1-16), gestures, file associations, theme generation, arbitrary-image ingest (M1-18) and streaming pixel commands + quota reservations (M1-19) landed, and EXIF orientation is normalised (M1-20); Linux GUI is a stub (M1-17) |
| M2 | CLI + MCP server and agent-native tooling | **in progress** — JSON CLI (11+ subcommands including `view`, `exif`, `formats`), MCP stdio server (read-only default, opt-in writes) and streaming JPEG decode landed |
| M3 | Batch convert/rename, EXIF, histogram, format support | **in progress** — batch dry-run, EXIF viewer, histogram, optional-format sniffing (`formats`) and codec sidecar pack landed; colour management and remaining packs open |
| M4 | Optional AI packs (OCR, upscale, cutout) as sidecar processes | **in progress** — pack lifecycle (M4-04), local macOS Vision OCR sidecar (M4-01) and codec pack (M3-07) landed; upscale/cutout packs open |

Every roadmap item is tracked with acceptance criteria and verification commands in [`dev-loop/backlog.toml`](dev-loop/backlog.toml); `python3 dev-loop/dev_loop.py next` picks the next one.

## Contributing

Contributions are welcome. Before sending code, read [CONTRIBUTING.md](CONTRIBUTING.md) — especially the hard rules about memory usage. AI-generated code is fine; memory regressions are not.

## License

Licensed under the **Apache License, Version 2.0** — see [LICENSE](LICENSE) and [NOTICE](NOTICE).

- Apache-2.0 includes an explicit patent licence from contributors and still allows commercial use and modification. Direct dependencies of our crates are restricted to MIT or Apache-2.0 (`dev-loop/audit.py`).
- **Trademark:** the licence does not grant rights to use the Peekaboo name or logo as trademarks for modified or redistributed builds (see [NOTICE](NOTICE)).
- **Contributions:** external contributions are accepted under the lightweight [Contributor License Agreement](CLA.md), which keeps contributions open under Apache-2.0 while also permitting the Maintainer to include them in future commercial/dual-licensed editions. Signing is a one-line entry in `CLA-SIGNATURES.md` (see [CONTRIBUTING.md](CONTRIBUTING.md)); no bot or GitHub Actions is required.
- **Historical note:** the pre-public `v0.1.0` tag and its MIT-era release binaries were retired (deleted) on 2026-12-24 before going public; the first public release will be Apache-2.0. Dated benchmark records and frozen JSON baselines under `docs/benchmarks/` are kept as measurement history.
