# ADR 0001 — UI stack and crate architecture

- Date: 2026-12-23
- Status: accepted, gated by the M0.5 spike

中文摘要：UI 外壳选 **CPUI**（纯 CPU 渲染、即时模式）；图像画布自己写软件渲染，放在 `core` 里，外壳保持可替换。M0.5 用大图缩放实测验证，不达标就换 GPUI，`core` / `cli` / `mcp` 不受影响。

## Context

Peekaboo is a small, low-memory, cross-platform (macOS / Windows / Linux) image viewer with a machine-readable CLI and MCP surface. The product promise is a tiny resident set, a fast cold start, and one Rust codebase.

Candidates evaluated:

| Option | What it is |
| --- | --- |
| GPUI (Zed) | GPU-accelerated UI framework, pre-1.0, powers Zed |
| gpui-kit (Longbridge) | 75+ component library on top of GPUI |
| NSH (Longbridge) | 8-platform app framework, native controls per OS, TSX or Rust, signed plugin runtime |
| CPUI (DEEIX-AI) | CPU-rendered immediate-mode desktop framework, 40+ components, 0.4.x |
| winit + wgpu by hand | Our original plan: build the shell ourselves |

## Decision

1. **UI shell: CPUI 0.4.x.** Pure CPU rendering, immediate mode, Apache-2.0. Its published numbers fit the promise: 28 MB for an idle 800×600 window, a 3 MB `hello` binary, window visible within ~100 ms on macOS, and window / IME / clipboard / file dialogs / accessibility through the OS APIs. macOS 13+, Windows 10 and Linux (glibc 2.28) are listed as verified.
2. **Image canvas: our own software renderer inside `core`.** Tile blit plus viewport transform into a CPU framebuffer; the shell only paints that framebuffer and forwards input. The canvas is the product, so it must not be owned by a framework.
3. **The shell is replaceable.** Everything the shell provides is limited to window, widgets, dialogs and shortcuts. If the shell changes, decoding, caching, input semantics and the CLI contract stay untouched.
4. **Fallback shell: GPUI.** Used only if the gate below fails.
5. **CLI and MCP stay pure Rust**, JSON output, MCP over stdio, no UI or windowing dependency.
6. **Concurrency:** std threads plus bounded channels for a small decode worker pool. No async runtime.
7. **Config:** TOML + serde, `dirs` for platform paths.
8. **Licensing:** MIT for our code; dependencies must be MIT or Apache-2.0.

## Alternatives considered

| Option | Verdict | Reason |
| --- | --- | --- |
| CPUI | chosen | Lowest baseline footprint and smallest binary of the candidates, one renderer with no GPU driver variance, all three desktop platforms verified, immediate mode suits a viewer |
| GPUI | fallback | Strong custom-shader story and production-proven, but pre-1.0 with API churn, and the baseline footprint for a small app is unpublished |
| gpui-kit | deferred | Large component library that pins the GPUI version; revisit only if we need its heavier widgets |
| NSH | rejected for now | Excellent reach (mobile, TUI, web) and a signed plugin / AI-generated UI runtime, but its GPUI desktop backend is still in development, the Rust-only path is thinly documented, and we do not need mobile in this phase |
| winit + wgpu by hand | rejected | We would rebuild layout, text, IME and accessibility ourselves |

## Gate — M0.5 spike

Pass criteria, measured on macOS (Retina) with a 50 MP JPEG in a full-screen window:

- p95 frame time ≤ 16 ms while panning at 300 % zoom
- footprint ≤ 60 MB with the image loaded at 1:1
- window visible ≤ 150 ms after launch
- CPUI application builds green on `ubuntu-latest`, `windows-latest` and `macos-latest` in CI

If any criterion fails, the shell switches to GPUI. `core`, `cli` and `mcp` are unaffected.

## Consequences

- We accept a young dependency (0.4.x). Mitigations: pin the exact version, keep the shell thin, and keep `core` framework-free.
- CPU rendering means our own framebuffer pipeline must be efficient: tiled decode, cached downscaled levels, and dirty-rect repaint instead of full redraws.
- No plugin or AI-generated UI runtime in the core binary. AI features remain opt-in sidecar processes.
- Until the spike runs, every memory and timing number in the docs is a design target, not a measurement.
