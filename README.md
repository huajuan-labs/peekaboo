# Peekaboo

**A tiny, clean, agent-native image viewer written in Rust.**

中文：一个极省资源、零广告零弹窗的开源看图工具，目标是成为 AI agent 时代的图像入口。

> Status: **early scaffold**. The numbers below are design targets, not yet achieved. We publish reproducible benchmarks as soon as each milestone lands.

## Why

Most image viewers trade your RAM and patience for features you never asked for: background services, pop-ups, bundled installers. Peekaboo takes the opposite approach:

- **Tiny resident set** — target ≤ 40 MB idle window, hard memory budget with LRU eviction
- **Fast cold start** — target < 200 ms to first frame
- **No ads, no bundling, no telemetry, no background process**
- **Agent-native** — a machine-readable CLI today, an MCP server next
- **MIT licensed**, forever free for the core viewer

## Stack (decided, pending the M0.5 spike)

- **UI shell:** [CPUI](https://github.com/DEEIX-AI/cpui) 0.4.x — CPU-rendered, immediate mode, no GPU dependency
- **Image canvas:** our own software renderer inside `core`, so the shell stays replaceable
- **Fallback shell:** GPUI, only if the spike gate fails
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
| [CONTRIBUTING.md](CONTRIBUTING.md) | hard rules and PR workflow |
| [SECURITY.md](SECURITY.md) | reporting, threat model |
| [CHANGELOG.md](CHANGELOG.md) | what changed |

中文索引：架构 → `docs/ARCHITECTURE.md`；选型决策 → `docs/adr/0001-…`；命令行 → `docs/CLI.md`；agent 契约 → `docs/AGENT-NATIVE.md`；开发 → `docs/DEVELOPMENT.md`；基准 → `docs/BENCHMARKS.md`；M0.5 验证 → `docs/SPIKE-M0.5.md`；设计 token → `docs/DESIGN-TOKENS.md`；分发 → `docs/DISTRIBUTION.md`。

## Roadmap

| Stage | Scope | Status |
| --- | --- | --- |
| M0 | Repo, CLI skeleton, benchmarks, CI | in progress |
| M0.5 | CPUI shell spike: 50 MP image, pan/zoom, memory and frame-time gate | planned |
| M1 | CPUI shell + software tile renderer, quota manager, file association | planned |
| M2 | CLI + MCP server (`open_image`, `ocr`, `compare`, `pick_color`) | planned |
| M3 | Batch convert/rename, EXIF, color management | planned |
| M4 | Optional AI packs (OCR, upscale, cutout) as sidecar processes | planned |

## Contributing

Contributions are welcome. Before sending code, read [CONTRIBUTING.md](CONTRIBUTING.md) — especially the hard rules about memory usage. AI-generated code is fine; memory regressions are not.

## License

MIT. See [LICENSE](LICENSE).
