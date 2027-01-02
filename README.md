<p align="center">
  <img src="design/logo/peekaboo.png" alt="Peekaboo logo" width="160" height="160">
</p>

# Peekaboo

**English** | [简体中文](README.zh-CN.md)

**A tiny, clean, agent-native image viewer written in Rust.**

### Fact card

- **Name:** Peekaboo (秒看)
- **Definition:** A tiny, clean, agent-native image viewer written in Rust.
- **Current release:** **v0.3.0** — **Apache-2.0** (see [CHANGELOG.md](CHANGELOG.md))
- **Status:** **alpha (pre-1.0)**; JSON CLI and MCP stdio server usable today, GPUI viewer shell builds and runs on macOS, Windows and Linux (X11/Wayland)
- **Stack:** Rust (edition 2024), GPUI viewer shell, JSON CLI, MCP stdio server; no GC, no runtime, no WebView, no background daemon
- **Key measured numbers (v0.3.0 baseline, macOS M4):** binaries 3.80 / 3.46 / 5.75 MiB (`peekaboo` / `peekaboo-mcp` / `peekaboo-gui`), CLI `info` 4.05 MB / 11.67 ms, MCP round-trip 3.22 MB / 9.26 ms, idle footprint 122.0 MB, 50 MP footprint 240.0 MB (sidebar 208.0 MB); see [BENCHMARKS.md](docs/BENCHMARKS.md) and [v0.3.0.json](docs/benchmarks/v0.3.0.json).
- **Known limitations:** recorded idle-window, 50 MP footprint and GUI binary-size misses are kept unlowered in [BENCHMARKS.md](docs/BENCHMARKS.md); full ICC CMM / HDR and extra codecs are absent from core (opt-in `codec` pack for HEIC/AVIF/JXL/PSD/SVG/RAW).
<!-- END FACT CARD -->

> Status: **alpha (pre-1.0)**. The JSON CLI and MCP stdio server are usable today. The GPUI viewer shell builds and runs on macOS, Windows and Linux (X11/Wayland, M1-17), and opens JPEG/PNG files directly — `peekaboo-gui <image.jpg>`, or a prepared tile directory with `--cache-dir`. The current public release is **v0.3.0** (all 164 tracked requirements done at release time); completed work is tracked in [ROADMAP.md](ROADMAP.md), and the dated [design review](docs/DESIGN-REVIEW-2026-12-24.md) lists the gaps it found, each mapped to a backlog id. All measured numbers, regression gates, framework floors and recorded target misses live in [BENCHMARKS.md](docs/BENCHMARKS.md) and the frozen JSON baselines under `docs/benchmarks/`.

<details>
<summary>Measurement history and gate results (macOS M4 and Windows, December 2026)</summary>

> **UI stack gate (M0.5 / M0.5b):** the CPUI spike failed the macOS Retina footprint and window-visible gates; the GPUI re-run passed the frame-time and image-working-set gates but missed the window-visible gate. [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md) records the amended baseline-relative criterion; see [the M0.5 report](docs/spikes/m0.5-report.md) and [the M0.5b report](docs/spikes/m0.5b-report.md).
>
> **v0.1.0 baseline** (`dcdbadb`, release, frozen in [docs/benchmarks/v0.1.0.json](docs/benchmarks/v0.1.0.json)): includes streaming JPEG thumbnails through a bounded window (`aa72859`).
>
> **Post-M3 macOS baseline** (`d551d65`, frozen in [docs/benchmarks/v0.1.0-post-m3.json](docs/benchmarks/v0.1.0-post-m3.json)): recorded idle-window, 50 MP peak and cold-start misses are listed without lowering the targets.
>
> **Windows GUI baseline** (`67b6946`, frozen in [docs/benchmarks/v0.1.0-post-m3-windows.json](docs/benchmarks/v0.1.0-post-m3-windows.json)): recorded working-set, binary-size and window-visible misses are listed without lowering the targets.
>
> **v0.3.0 baseline** (`a77c5f0`, release, frozen in [docs/benchmarks/v0.3.0.json](docs/benchmarks/v0.3.0.json)): binaries 3.80 / 3.46 / 5.75 MiB, CLI `info` 4.05 MB / 11.67 ms, MCP round-trip 3.22 MB / 9.26 ms, idle footprint 122.0 MB, 50 MP footprint 240.0 MB (sidebar 208.0 MB); recorded misses (idle window 313.0 ms over a 270.6 ms bare GPUI floor, 50 MP footprint, GUI binary size) are listed without lowering the targets.
>
> **v0.2.0 baseline** (`ae8bd19`, release, frozen in [docs/benchmarks/v0.2.0.json](docs/benchmarks/v0.2.0.json)): binaries 3.80 / 3.46 / 5.68 MiB, CLI `info` 3.92 MB / 6.43 ms, MCP round-trip 3.20 MB / 8.36 ms, idle footprint 174.0 MB, 50 MP footprint 208.0 MB; recorded misses (idle window 217.0 ms, 50 MP footprint, GUI binary size) are listed without lowering the targets.
>
> **M1-23 window-first async startup:** prepared tiles, header info and EXIF load on background executors only after the window exists; the histogram stays lazy. Windows release `peekaboo-gui` uses the GUI subsystem (no console flash) while `peekaboo view` captures stderr into structured error JSON. Idle and 50 MP targets are recorded per platform as an absolute ceiling plus a framework-baseline delta (`benches/startup.py`).
>
> **BENCH-06 >100 MP profile and startup re-baseline** (`279aaba`): on a loaded M4 host (load 56.2), the 108 MP prepared GUI peaks at 226.0 MB `phys_footprint` while the 50 MP fixture peaks at 222.0 MB and the headless core peaks at 59.78 MB RSS, so the footprint is canvas-buffer dominated rather than source-size dominated; a separate >100 MP profile budget (steady ≤ 240 MB, peak ≤ 260 MB) is recorded alongside the unchanged default ≤ 140 / ≤ 160 MB gates. External window-visible medians (idle 331.1 ms, 50 MP 298.4 ms) sit above the absolute ceilings because the bare GPUI floor is 343.8 ms on that host; paired deltas are −12.6 / −26.1 ms and all 8 `benches/startup.py --gate` baseline-relative checks pass. Windows startup is now measured in CI on the current commit.
>
> **BENCH-07 headless pan/zoom coverage and Windows zoom tail budget:** `benches/frame.py --headless-core` drives the same synthetic pan/zoom sweeps through `PreparedImage::render_dirty` on Linux hosts where Xvfb has no display-link ticks, reporting `path: "headless-core-render"` and `coalescing: "not-applicable"` (pan gated at ≤ 16 ms p95; zoom reported). On the 50 MP headless core path (2880×1712, no coalescing) Linux CI pan p95/p99 is 1.325 / 1.385 ms with 0 hitches and zoom 24.758 / 25.072 ms with 0 hitches, while macOS pan is 1.846 / 2.602 ms with 0 hitches and zoom 16.986 / 21.380 ms with 1 hitch; the shared `windows-latest` 108 MP anchored zoom misses (25.0 / 25.0 ms at `c8883c9`, 20.91 / 27.50 ms at `4646d6f`, `gate_pass: false`) are documented with an explicit ADR 0001 amendment adding a ≤ 30 ms CI-runner regression budget while keeping the ≤ 16 ms product gate unchanged.

All numbers, floors and misses: [docs/BENCHMARKS.md](docs/BENCHMARKS.md); amended rule: [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md).

</details>

## Why

Most image viewers trade your RAM and patience for features you never asked for: background services, pop-ups, bundled installers. Peekaboo takes the opposite approach:

- **Bounded resident set** — streams 50 MP JPEGs in bounded memory; GUI memory and startup are gated by an absolute ceiling plus a baseline-relative delta over the bare GPUI window floor (the old ≤ 40 MB idle promise was unreachable on GPUI's window stack; targets and misses are published in [BENCHMARKS.md](docs/BENCHMARKS.md))
- **Fast triage** — `info` reads only the header, never pixel data (numbers in [BENCHMARKS.md](docs/BENCHMARKS.md))
- **No ads, no bundling, no telemetry, no background process**
- **Agent-native** — a JSON CLI and an MCP stdio server today, read-only by default
- **Apache-2.0 licensed** — open-source core with an explicit patent grant

## Quick start

### Download and install (release v0.3.0)

The latest public Apache-2.0 release is [`v0.3.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.3.0) on GitHub Releases — permanent assets with `SHA256SUMS-*.txt` checksum files (Developer ID signed + notarized on macOS when signing secrets are configured, ad-hoc signed otherwise; Authenticode signed on Windows under the same policy); the earlier [`v0.2.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.2.0) and [`v0.1.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.1.0) releases stay available:

- **macOS (universal: Apple Silicon + Intel)** — [Peekaboo-macos-universal.dmg](https://github.com/huajuan-labs/peekaboo/releases/download/v0.3.0/Peekaboo-macos-universal.dmg) or [Peekaboo-macos-universal.zip](https://github.com/huajuan-labs/peekaboo/releases/download/v0.3.0/Peekaboo-macos-universal.zip): drag `Peekaboo.app` into Applications. First launch: right-click → Open (or System Settings → Privacy & Security → Open Anyway).
- **Windows x86_64** — [Peekaboo-windows-x86_64.zip](https://github.com/huajuan-labs/peekaboo/releases/download/v0.3.0/Peekaboo-windows-x86_64.zip): unzip and run `Peekaboo\peekaboo-gui.exe`; with a signed release SmartScreen stays silent, otherwise choose More info → Run anyway. Includes `associate.ps1` for opt-in file associations.
- **Linux x86_64** — [Peekaboo-linux-x86_64.AppImage](https://github.com/huajuan-labs/peekaboo/releases/download/v0.3.0/Peekaboo-linux-x86_64.AppImage) (make executable and run) or [Peekaboo-linux-x86_64.tar.gz](https://github.com/huajuan-labs/peekaboo/releases/download/v0.3.0/Peekaboo-linux-x86_64.tar.gz) (contains `peekaboo`, `peekaboo-mcp` and `peekaboo-gui`). Built on Debian 10 with glibc ≤ 2.28.

Package-manager one-liners (manifests live in `packaging/` with CI-verified v0.3.0 checksums; the commands go live once the upstream submissions described in [docs/DISTRIBUTION.md](docs/DISTRIBUTION.md) merge):

- **macOS** — `brew install --cask peekaboo`
- **Windows** — `winget install HuajuanLabs.Peekaboo` or `scoop install peekaboo`
- **Linux (AUR)** — `yay -S peekaboo-bin`

If you want rolling pre-release builds instead, the [Snapshot build](https://github.com/huajuan-labs/peekaboo/actions/workflows/snapshot.yml) workflow uploads 7-day artifacts nightly and on demand.

### Build from source

Or build with stable Rust (edition 2024):

```bash
cargo build --release
./target/release/peekaboo info photo.jpg --pretty
./target/release/peekaboo-gui photo.jpg   # macOS, Windows and Linux (X11/Wayland)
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

- **GUI (macOS, Windows):** opens JPEG/PNG files and folders directly, thumbnail strip, pan/zoom/rotate/fit/1:1, EXIF and histogram sidebars, a settings dialog (strip, sidebar, scroll mode, scan scope, grouping, recent, associations, print layouts), opt-in file associations, macOS system print panel (⌘P fit / ⇧⌘P actual size) and multi-image print layouts with preview (⌘⌥P, 1-up / 2-up / 4-up / 3×3 contact sheet, [docs/PRINTING.md](docs/PRINTING.md))
- **CLI (macOS, Windows, Linux):** JSON subcommands for header inspection, thumbnails, EXIF, histograms, pixel sampling, comparison, batch convert/rename/resize/copy, logical grouping and virtual collections, index/cache maintenance, sidecar packs and file associations — see [docs/CLI.md](docs/CLI.md)
- **MCP stdio server:** 11 read-only tools plus 8 opt-in write tools (`--allow-writes`) — see [docs/AGENT-NATIVE.md](docs/AGENT-NATIVE.md)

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

Built-in pixel decoding covers **PNG and JPEG** (full JPEG decode streams through `zune-jpeg`; thumbnails use reduced-IDCT decoding). `peekaboo info` and `peekaboo formats` also recognise HEIC/HEIF, AVIF, JPEG XL, PSD/PSB, SVG/SVGZ and common camera RAW signatures from headers, and report each format's capability status (including installed packs); HEIC/AVIF/JXL pixel decoding, PSD/PSB merged-composite preview (8/16-bit RGB and grayscale, no layer editing) and static SVG/SVGZ raster preview (`resvg`, scripts and external resources disabled, system fonts only) are offered by an optional local sidecar pack ([`packs/codec`](packs/codec), M3-07 / FMT-05 / FMT-06) that decodes to PNG. EXIF orientation (1–8) is normalised on decode, thumbnails, conversion and inspection (M1-20); embedded ICC profiles are parsed header-only for `color` metadata, `--color-space srgb` normalisation of matrix + TRC profiles (M3-04), and a generation-tagged display colour pass that transforms each tile once into a derived cache while raw tiles and the disk cache stay colour-neutral (M3-09); an opt-in PQ/HLG → SDR tone map in the derived tile pass (M3-10), and selectable relative-colorimetric / perceptual ICC rendering intent (M3-11). Full field reference: [docs/CLI.md](docs/CLI.md); format policy and licences: [docs/CODECS.md](docs/CODECS.md).

Release binaries, CLI/MCP round-trips and GUI footprint are measured on macOS and Windows with reproducible commands; see [BENCHMARKS.md](docs/BENCHMARKS.md) for tables, gates, stretch targets and the optimization log, plus [docs/benchmarks/v0.1.0.json](docs/benchmarks/v0.1.0.json), [docs/benchmarks/v0.2.0.json](docs/benchmarks/v0.2.0.json) and [docs/benchmarks/v0.3.0.json](docs/benchmarks/v0.3.0.json) for the frozen v0.1.0, v0.2.0 and v0.3.0 data.

## Design principles

1. **Never decode the whole image for display.** Tile-based streaming, viewport + neighbor tiles only.
2. **Every allocation that matters goes through one quota manager.** Exceeding a budget triggers LRU eviction, not swapping.
3. **No GC, no runtime, no WebView.** A single Rust binary.
4. **AI is an optional sidecar, never part of the core.** Bundled packs are installed explicitly offline (no automatic download or update check); a manifest `url` pack is fetched only with explicit `--allow-download`. Sidecars run as separate processes and exit after an idle timeout. See [PACKS.md](docs/PACKS.md).
5. **Machine-readable first.** Any capability the GUI has, the CLI exposes as JSON.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [ROADMAP.md](ROADMAP.md).

## How it's built

- **UI shell: GPUI (Zed)** — chosen after the CPUI spike failed the macOS Retina gate; macOS, Windows and Linux shells are built (M1-16, M1-17)
- **Image canvas:** our own software renderer inside `core`, so the shell stays replaceable (frame-time results in [BENCHMARKS.md](docs/BENCHMARKS.md))
- **CLI / MCP:** pure Rust, JSON, no UI dependency
- **AI is opt-in sidecars:** separate processes, never linked into the core binary

Decision record, rejected alternatives and gate criteria: [docs/adr/0001-ui-stack-and-architecture.md](docs/adr/0001-ui-stack-and-architecture.md).

## Known limitations

- **GUI ingest status:** arbitrary JPEG/PNG files open directly through a bounded ingest pipeline (M1-18), with EXIF orientation normalisation and a reduced preview before full tiles; HEIC/HEIF, AVIF, JPEG XL, PSD/PSB composite, static SVG/SVGZ raster and RAW still require an explicitly installed local `codec` pack or remain unsupported, and prepared tile directories remain available via `--cache-dir`. See [docs/CLI.md](docs/CLI.md), [docs/CODECS.md](docs/CODECS.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#ingest-pipeline).
- **Platform coverage:** the Windows, macOS and Linux (X11/Wayland) GPUI shells are built (M1-16, M1-17), but per-platform footprint and startup target misses are recorded honestly in [BENCHMARKS.md](docs/BENCHMARKS.md). Windows Precision Touchpad pinch uses the Ctrl+wheel subclass path and has not been confirmed on physical hardware; Linux has no native magnify event and uses Ctrl+wheel zoom.
- **Colour management:** header-only ICC metadata, sRGB normalisation and a display colour pass for matrix + TRC profiles (sRGB, Display P3, Adobe RGB) are implemented (M3-04, M3-09); the pass is derived-cached per display generation and keeps raw tiles and the disk cache colour-neutral. Relative-colorimetric (default) and perceptual ICC rendering intents are selectable in GUI settings, CLI/MCP colour view options and the co-viewing control channel, and are part of the derived cache key (M3-11). Unsupported profiles report `color_unmanaged: true` and skip the pass; an opt-in PQ/HLG → SDR tone map (default off, derived-cached) compresses HDR highlights, while unsupported HDR transfer functions stay untransformed. Perceptual mapping is a bounded CPU soft-shoulder approximation rather than a full ICC CMM lookup-table evaluation.
- **Browsing and editing:** the GUI is a viewer with bounded non-destructive edits (export writes a copy). The thumbnail wall, full-screen slideshow, magnifier/minimap, channel view, A/B comparison, virtual collections and multi-image print layouts with preview have landed (BRW-01, BRW-04, VIEW-02, VIEW-03, IDX-04, PRINT-03).

## Documentation

| Doc | What it covers |
| --- | --- |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | stack, crate layout, frame pipeline, memory budget, hard rules |
| [docs/adr/0001-ui-stack-and-architecture.md](docs/adr/0001-ui-stack-and-architecture.md) | UI stack decision: GPUI confirmed, CPUI gated out, gate criteria and amendments |
| [docs/CLI.md](docs/CLI.md) | every subcommand, JSON fields, exit codes |
| [docs/AGENT-NATIVE.md](docs/AGENT-NATIVE.md) | CLI/MCP contract, read-only default, MCP tool list |
| [docs/VIEWING.md](docs/VIEWING.md) | viewing excellence: five dimensions, human/agent parity, shared view state, scanning / index / cache / associations / zoom / format policy |
| [`skills/peekaboo/SKILL.md`](skills/peekaboo/SKILL.md) | host-neutral agent skill for the JSON CLI and MCP stdio server |
| [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) | toolchain, commands, layout, dependency rules, fixtures |
| [docs/BENCHMARKS.md](docs/BENCHMARKS.md) | how to measure, version baselines, regression gates, stretch targets, optimization log |
| [docs/SPIKE-M0.5.md](docs/SPIKE-M0.5.md) | the CPUI spike plan and its pass criteria |
| [docs/DESIGN-TOKENS.md](docs/DESIGN-TOKENS.md) | UI design tokens for the GPUI shell: color, type, spacing, sizes, a11y notes |
| [docs/PRINTING.md](docs/PRINTING.md) | print shortcuts, fit vs 1:1 behaviour, multi-image layout presets, read-only source guarantee |
| [docs/RETOUCH.md](docs/RETOUCH.md) | local AI retouch line-JSON protocol, backend setup, cancellation and output safety |
| [docs/AGENT-EDIT.md](docs/AGENT-EDIT.md) | local AI chat-edit agent plan protocol, validation, undo and offline default |
| [docs/UPSCALE.md](docs/UPSCALE.md) | on-demand upscale / denoise / deblur sidecar protocol and output guarantees |
| [docs/BG-REMOVE.md](docs/BG-REMOVE.md) | on-demand background removal sidecar protocol, fill options and output guarantees |
| [docs/DISTRIBUTION.md](docs/DISTRIBUTION.md) | artifacts, signing, package managers, release checklist |
| [dev-loop/README.md](dev-loop/README.md) | requirement backlog, iteration protocol, `dev_loop.py` commands |
| [CONTRIBUTING.md](CONTRIBUTING.md) | hard rules and PR workflow |
| [SECURITY.md](SECURITY.md) | reporting, threat model |
| [CHANGELOG.md](CHANGELOG.md) | what changed |

## Roadmap

| Stage | Scope | Status |
| --- | --- | --- |
| M0 | Repo, CLI skeleton, benchmarks, CI | **done** (public Apache-2.0 [`v0.1.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.1.0), [`v0.2.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.2.0) and [`v0.3.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.3.0) releases published; manifests refreshed with real release checksums) |
| M0.5 | CPUI shell spike: 50 MP image, pan/zoom, memory and frame-time gate | **done — gate failed on Retina, shell switched to GPUI** |
| M0.5b | GPUI baseline + canvas port, re-run the gate | **done — GPUI confirmed** (frame-time and image-working-set gates passed, window-visible gate failed; see [BENCHMARKS.md](docs/BENCHMARKS.md)) |
| M1 | GPUI shell + software tile renderer, quota manager, file association | **done** — macOS, Windows and Linux (x11/wayland) GPUI shells, gestures and zoom bounds, settings page, light chrome, magnifier / minimap / channel view, A/B compare, animated image playback, shared view state, thumbnail pipeline, tile prefetch, lazy startup, arbitrary-image ingest and EXIF orientation landed |
| M2 | CLI + MCP server and agent-native tooling | **done** — JSON CLI (including `view`, `exif`, `formats`, `index`, `cache`, `collection`, `measure`, `watch`), MCP stdio server with read-only and opt-in write tools, batch journal/resume, streaming pixel commands and stable Image Info Schema v1 landed |
| M3 | Batch convert/rename, EXIF, histogram, format support | **done** — batch dry-run/journal/resume, EXIF viewer, histogram, colour metadata, display colour pass, opt-in HDR tone mapping, optional-format sniffing (`formats`), codec pack capability contract, offline platform decoder shims + CLI/MCP host route (M3-05) and logical grouping / virtual collections (IDX-04) landed |
| M4 | Optional AI packs (OCR, upscale, cutout) as sidecar processes | **done** — pack lifecycle (M4-04) and quarantine (M4-06), local macOS Vision and Windows OCR sidecars (M4-01/M4-05), Windows GDI+ enhancement/background-removal sidecars (M4-07), codec pack (M3-07), on-demand upscale/denoise/deblur (M4-02), background removal (M4-03), local retouch (PLUG-03) and chat-edit (PLUG-04) packs landed |

Every roadmap item is tracked with acceptance criteria and verification commands in [`dev-loop/backlog.toml`](dev-loop/backlog.toml); `python3 dev-loop/dev_loop.py next` picks the next one.

## Contributing

Contributions are welcome. Before sending code, read [CONTRIBUTING.md](CONTRIBUTING.md) — especially the hard rules about memory usage. AI-generated code is fine; memory regressions are not.

## License

Licensed under the **Apache License, Version 2.0** — see [LICENSE](LICENSE) and [NOTICE](NOTICE).

- Apache-2.0 includes an explicit patent licence from contributors and still allows commercial use and modification. Direct dependencies of our crates are restricted to MIT or Apache-2.0 (`dev-loop/audit.py`).
- **Trademark:** the licence does not grant rights to use the Peekaboo name or logo as trademarks for modified or redistributed builds (see [NOTICE](NOTICE)).
- **Contributions:** external contributions are accepted under the lightweight [Contributor License Agreement](CLA.md), which keeps contributions open under Apache-2.0 while also permitting the Maintainer to include them in future commercial/dual-licensed editions. Signing is a one-line entry in `CLA-SIGNATURES.md` (see [CONTRIBUTING.md](CONTRIBUTING.md)); no bot or GitHub Actions is required.
- **Historical note:** the pre-public `v0.1.0` tag and its MIT-era release binaries were retired (deleted) on 2026-12-24 before going public; the first public release is Apache-2.0 [`v0.1.0`](https://github.com/huajuan-labs/peekaboo/releases/tag/v0.1.0), rebuilt and published by CI on 2026-12-25. Dated benchmark records and frozen JSON baselines under `docs/benchmarks/` are kept as measurement history.
