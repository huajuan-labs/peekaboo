# Peekaboo

**A tiny, clean, agent-native image viewer written in Rust.**

中文：一个极省资源、零广告零弹窗的开源看图工具，目标是成为 AI agent 时代的图像入口。

> Status: **early scaffold**. The numbers below are design targets, not yet achieved. We publish reproducible benchmarks as soon as each milestone lands.
>
> 2026-12-23: the M0.5 CPUI gate **failed on macOS Retina** (1:1 footprint 118.6 MiB vs 60 MB budget, window visible 253–318 ms vs 150 ms); the shell switches to GPUI. The M0.5b GPUI baseline shows the 60 MB absolute budget is unreachable with either shell: a bare 800×600 GPUI window is **102 MB** idle, and a full-display GPUI window with our 3024×1842 framebuffer is **139 MB steady / 189 MB peak** (68.9 MB IOSurface) before any image data. The ≤ 40 MB idle and ≤ 150 MB peak targets are **missed** by the shell baseline itself; [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md) is amended to a baseline-relative criterion (image working set ≤ 60 MB; total ≤ 199 MB steady / ≤ 249 MB peak on this Mac). Our software renderer cleared the frame-time gate at 3.83 ms p95. See [the M0.5 report](docs/spikes/m0.5-report.md) and [the M0.5b report](docs/spikes/m0.5b-report.md).

## Why

Most image viewers trade your RAM and patience for features you never asked for: background services, pop-ups, bundled installers. Peekaboo takes the opposite approach:

- **Tiny resident set** — target ≤ 40 MB idle window, hard memory budget with LRU eviction
- **Fast cold start** — target < 200 ms to first frame
- **No ads, no bundling, no telemetry, no background process**
- **Agent-native** — a machine-readable CLI today, an MCP server next
- **MIT licensed**, forever free for the core viewer

## Stack (M0.5 gate failed on macOS Retina — shell switching to GPUI)

- **UI shell:** **GPUI** (Zed) — the fallback chosen by [ADR 0001](docs/adr/0001-ui-stack-and-architecture.md) after the CPUI 0.4.3 gate failed on 2026-12-23; confirmation pending the M0.5b GPUI spike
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

Supported formats today: PNG and JPEG. Full field reference and planned commands: [docs/CLI.md](docs/CLI.md).

Measured on macOS (release build, commit `1cd9872`): binary **848 KB**, `info` peak RSS **2.4 MB**. CLI only — no GUI number exists yet. See [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

## Design principles

1. **Never decode the whole image for display.** Tile-based streaming, viewport + neighbor tiles only.
2. **Every allocation that matters goes through one quota manager.** Exceeding a budget triggers LRU eviction, not swapping.
3. **No GC, no runtime, no WebView.** A single Rust binary.
4. **AI is an optional sidecar, never part of the core.** Model packs are downloaded on demand, idle for 30s then exit.
5. **Machine-readable first.** Any capability the GUI has, the CLI exposes as JSON.

中文版：Peekaboo（秒看）——打开一张图，Peekaboo！

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [ROADMAP.md](ROADMAP.md).

## Documentation

| Doc | What it covers |
| --- | --- |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | stack, crate layout, frame pipeline, memory budget, hard rules |
| [docs/adr/0001-ui-stack-and-architecture.md](docs/adr/0001-ui-stack-and-architecture.md) | why CPUI, what was rejected, the gate criteria |
| [docs/CLI.md](docs/CLI.md) | every subcommand, JSON fields, exit codes, planned commands |
| [docs/AGENT-NATIVE.md](docs/AGENT-NATIVE.md) | CLI/MCP contract, read-only default, planned MCP tools |
| [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) | toolchain, commands, layout, dependency rules, fixtures |
| [docs/BENCHMARKS.md](docs/BENCHMARKS.md) | how to measure on each OS, measured numbers vs targets |
| [docs/SPIKE-M0.5.md](docs/SPIKE-M0.5.md) | the CPUI spike plan and its pass criteria |
| [docs/DESIGN-TOKENS.md](docs/DESIGN-TOKENS.md) | UI design tokens for the CPUI shell: color, type, spacing, sizes, a11y notes |
| [docs/DISTRIBUTION.md](docs/DISTRIBUTION.md) | artifacts, signing, package managers, release checklist |
| [dev-loop/README.md](dev-loop/README.md) | requirement backlog, iteration protocol, `dev_loop.py` commands |
| [CONTRIBUTING.md](CONTRIBUTING.md) | hard rules and PR workflow |
| [SECURITY.md](SECURITY.md) | reporting, threat model |
| [CHANGELOG.md](CHANGELOG.md) | what changed |

中文索引：架构 → `docs/ARCHITECTURE.md`；选型决策 → `docs/adr/0001-…`；命令行 → `docs/CLI.md`；agent 契约 → `docs/AGENT-NATIVE.md`；开发 → `docs/DEVELOPMENT.md`；基准 → `docs/BENCHMARKS.md`；M0.5 验证 → `docs/SPIKE-M0.5.md`；设计 token → `docs/DESIGN-TOKENS.md`；分发 → `docs/DISTRIBUTION.md`；需求循环 → `dev-loop/`。

## Roadmap

| Stage | Scope | Status |
| --- | --- | --- |
| M0 | Repo, CLI skeleton, benchmarks, CI | in progress (package-manager distribution left) |
| M0.5 | CPUI shell spike: 50 MP image, pan/zoom, memory and frame-time gate | **done — gate failed on Retina, shell switches to GPUI** |
| M0.5b | GPUI baseline + canvas port, re-run the gate | next |
| M1 | GPUI shell + software tile renderer, quota manager, file association | planned |
| M2 | CLI + MCP server (`open_image`, `ocr`, `compare`, `pick_color`) | planned |
| M3 | Batch convert/rename, EXIF, color management | planned |
| M4 | Optional AI packs (OCR, upscale, cutout) as sidecar processes | planned |

Every roadmap item is tracked with acceptance criteria and verification commands in [`dev-loop/backlog.toml`](dev-loop/backlog.toml); `python3 dev-loop/dev_loop.py next` picks the next one.

## Contributing

Contributions are welcome. Before sending code, read [CONTRIBUTING.md](CONTRIBUTING.md) — especially the hard rules about memory usage. AI-generated code is fine; memory regressions are not.

## License

MIT. See [LICENSE](LICENSE).
