<p align="center">
  <img src="design/logo/peekaboo.png" alt="Peekaboo logo" width="160" height="160">
</p>

# Peekaboo

**English** | [简体中文](README.zh-CN.md)

**A tiny, clean, agent-native image viewer written in Rust.**

> Status: **alpha (pre-1.0)**. The JSON CLI and MCP stdio server are usable today. The GPUI viewer shell builds and runs on macOS and Windows (Linux is still a stub, M1-17), and opens JPEG/PNG files directly — `peekaboo-gui <image.jpg>`, or a prepared tile directory with `--cache-dir`. Open work is tracked in [ROADMAP.md](ROADMAP.md); the dated [design review](docs/DESIGN-REVIEW-2026-12-24.md) lists the gaps it found, each mapped to a backlog id. All numbers below are measured baselines; target misses are recorded explicitly rather than adjusted.

<details>
<summary>Measured baselines and gate results (macOS M4 and Windows, December 2026)</summary>

> 2026-12-23 (M0.5b GPUI gate re-run): frame time p95 **4.14 ms** (PASS ≤ 16 ms), image working set **12 MB** over the same-build baseline (PASS ≤ 60 MB), 50 MP 1:1 total **251 MB peak / 240 MB steady**, window visible **183 ms** (**FAIL** ≤ 150 ms; bare GPUI window 140.7 ms). [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md) is amended to a baseline-relative criterion (image working set ≤ 60 MB; total ≤ 299 MB peak / ≤ 275 MB steady on this Mac). Our software renderer cleared the frame-time gate at 3.83 ms p95 (CPUI) and 4.14 ms p95 (GPUI). See [the M0.5 report](docs/spikes/m0.5-report.md) and [the M0.5b report](docs/spikes/m0.5b-report.md).
>
> 2026-12-23 (**v0.1.0 baseline**, commit `dcdbadb`, release): GUI window visible **140.2 ms** (now PASS ≤ 150 ms; 50 MP **165.6 ms**), idle `phys_footprint` **141.0 MB**, 50 MP **144.0 MB** (**+3.0 MB over idle**), binaries 2.87 / 2.84 / 3.47 MiB; CLI `info` **2.91 MB / 4.56 ms**, `thumb` 50 MP **31.95 MB / 283.3 ms**, MCP round-trip **2.59 MB / 5.02 ms**. Frozen data: [docs/benchmarks/v0.1.0.json](docs/benchmarks/v0.1.0.json); regression gates, stretch targets and the per-version optimization log live in [docs/BENCHMARKS.md](docs/BENCHMARKS.md). The v0.1.0 baseline milestone also included `aa72859`, which streams JPEG thumbnails through a 1 MiB window and cuts 50 MP `thumb` peak RSS to **11.62 MB** (−63.6 %) at the same wall time.
>
> 2026-12-23 (**post-M3 baseline, commit `d551d65`**, macOS M4, release): GUI window visible **164.2 ms** idle / **219.6 ms** 50 MP, `phys_footprint` **108.0 MB** idle / **189.0 MB** 50 MP, binaries 3.08 / 2.92 / 3.61 MiB; CLI `info` **3.06 MB / 6.00 ms**. **Target misses (recorded, not adjusted):** idle window ≤ 40 MB (GPUI Retina baseline cost, see [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md)), 50 MP peak ≤ 150 MB / ≤ 160 MB gate (+81 MB over idle after the M3-03 background histogram pass), and 50 MP cold start < 200 ms. Data: [docs/benchmarks/v0.1.0-post-m3.json](docs/benchmarks/v0.1.0-post-m3.json); full target-by-target table in [docs/BENCHMARKS.md](docs/BENCHMARKS.md).
>
> 2026-12-24 (**Windows GUI baseline**, Windows reference machine, Windows 11 build 26300, i5-11400, commit `67b6946`, release): `peekaboo-gui` **4.58 MiB**, GUI window visible **284.5 ms** idle / **253.2 ms** 50 MP prepared tiles, peak working set **68.03 MB** idle / **88.23 MB** 50 MP (+20.2 MB). **Target misses (recorded, not adjusted):** idle working set ≤ 40 MB, idle/50 MP window visible (< 200 ms / ≤ 230 ms gate), and `peekaboo-gui` ≤ 4.0 MiB. Data: [docs/benchmarks/v0.1.0-post-m3-windows.json](docs/benchmarks/v0.1.0-post-m3-windows.json).
>
> 2026-12-26 (**M1-23 window-first async startup**): prepared tiles, header info and EXIF now load on background executors only after the window exists (EXIF previously ran synchronously before window creation for `--cache-dir`); histogram stays lazy. Windows release `peekaboo-gui` builds with the Windows GUI subsystem (no console flash) while `peekaboo view` still captures stderr into structured error JSON. Idle and 50 MP targets are now recorded per platform as an absolute ceiling plus a framework-baseline delta (ADR 0001 Amendment 2026-12-26; `benches/startup.py` measures window-visible and first-pixel-visible on macOS and Windows). Measured numbers, floors and recorded misses live in [docs/BENCHMARKS.md](docs/BENCHMARKS.md) and the amended rule in [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md).

</details>

## Why

Most image viewers trade your RAM and patience for features you never asked for: background services, pop-ups, bundled installers. Peekaboo takes the opposite approach:

- **Bounded resident set** — streams 50 MP JPEGs in bounded memory (50 MP thumbnail: **32 MB peak / 283 ms**); GUI memory and startup are gated by an absolute ceiling plus a baseline-relative delta over the bare GPUI window floor (the old ≤ 40 MB idle promise was unreachable on GPUI's ~100 MB window stack; targets and misses are published in [BENCHMARKS.md](docs/BENCHMARKS.md))
- **Fast triage** — `info` reads only the header: **2.9 MB / 4.6 ms** per file
- **No ads, no bundling, no telemetry, no background process**
- **Agent-native** — a JSON CLI and an MCP stdio server today, read-only by default
- **Apache-2.0 licensed** — open-source core with an explicit patent grant

## Quick start

### Download and install (release v0.1.0)

The first public Apache-2.0 release is on [GitHub Releases](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.1.0) — permanent assets with `SHA256SUMS-*.txt` checksum files (ad-hoc signed on macOS, unsigned elsewhere):

- **macOS (universal: Apple Silicon + Intel)** — [Peekaboo-macos-universal.dmg](https://github.com/huajuan-labs/peekaboo/releases/download/v0.1.0/Peekaboo-macos-universal.dmg) or [Peekaboo-macos-universal.zip](https://github.com/huajuan-labs/peekaboo/releases/download/v0.1.0/Peekaboo-macos-universal.zip): drag `Peekaboo.app` into Applications. First launch: right-click → Open (or System Settings → Privacy & Security → Open Anyway).
- **Windows x86_64** — [Peekaboo-windows-x86_64.zip](https://github.com/huajuan-labs/peekaboo/releases/download/v0.1.0/Peekaboo-windows-x86_64.zip): unzip and run `Peekaboo\peekaboo-gui.exe`; for the SmartScreen warning choose More info → Run anyway. Includes `associate.ps1` for opt-in file associations.
- **Linux x86_64** — [Peekaboo-linux-x86_64.AppImage](https://github.com/huajuan-labs/peekaboo/releases/download/v0.1.0/Peekaboo-linux-x86_64.AppImage) (make executable and run) or [Peekaboo-linux-x86_64.tar.gz](https://github.com/huajuan-labs/peekaboo/releases/download/v0.1.0/Peekaboo-linux-x86_64.tar.gz) (contains `peekaboo`, `peekaboo-mcp` and `peekaboo-gui`). Built on Debian 10 with glibc ≤ 2.28.

Package-manager manifests (Homebrew cask, Scoop, winget, AUR) live in `packaging/` with the v0.1.0 checksums verified in CI, but upstream submission is deferred until after 1.0. If you want rolling pre-release builds instead, the [Snapshot build](https://github.com/huajuan-labs/peekaboo/actions/workflows/snapshot.yml) workflow uploads 7-day artifacts nightly and on demand.

### Build from source

Or build with stable Rust (edition 2024):

```bash
cargo build --release
./target/release/peekaboo info photo.jpg --pretty
./target/release/peekaboo-gui photo.jpg   # macOS and Windows; Linux GUI is still a stub
./target/release/peekaboo view photo.jpg  # or launch the GUI through the CLI
```

To use it from an MCP host, register the stdio server (read-only unless you add `--allow-writes`):

```json
{
  "mcpServers": {
    "peekaboo": {
      "command": "/absolute/path/to/peekaboo-mcp"
    }
  }
}
```

Toolchain prerequisites are in [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md); every subcommand and JSON field is in [docs/CLI.md](docs/CLI.md).

## What works today

- **GUI (macOS, Windows):** opens JPEG/PNG files and folders directly, thumbnail strip, pan/zoom/rotate/fit/1:1, EXIF and histogram sidebars, a settings dialog (strip, sidebar, scroll mode, scan scope, grouping, recent, associations), opt-in file associations
- **CLI (macOS, Windows, Linux):** JSON subcommands for header inspection, thumbnails, EXIF, histograms, pixel sampling, comparison, batch convert/rename, sidecar packs and file associations — see [docs/CLI.md](docs/CLI.md)
- **MCP stdio server:** 9 read-only tools plus 4 opt-in write tools (`--allow-writes`)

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

## How it's built

- **UI shell: GPUI (Zed)** — chosen after the CPUI spike failed the macOS Retina gate; macOS and Windows shells are built (M1-16), Linux is still a stub (M1-17)
- **Image canvas:** our own software renderer inside `core`, so the shell stays replaceable (3.83 ms p95 while panning a 50 MP image at 300 % on Retina)
- **CLI / MCP:** pure Rust, JSON, no UI dependency
- **AI is opt-in sidecars:** separate processes, never linked into the core binary

Decision record, rejected alternatives and gate criteria: [docs/adr/0001-ui-stack-and-architecture.md](docs/adr/0001-ui-stack-and-architecture.md).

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
| M0 | Repo, CLI skeleton, benchmarks, CI | **done** (public Apache-2.0 [`v0.1.0` release](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.1.0) published; manifests refreshed with real release checksums) |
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
- **Historical note:** the pre-public `v0.1.0` tag and its MIT-era release binaries were retired (deleted) on 2026-12-24 before going public; the first public release is Apache-2.0 [`v0.1.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.1.0), rebuilt and published by CI on 2026-12-25. Dated benchmark records and frozen JSON baselines under `docs/benchmarks/` are kept as measurement history.
