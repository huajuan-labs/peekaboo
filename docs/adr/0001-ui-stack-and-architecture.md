# ADR 0001 — UI stack and crate architecture

- Date: 2026-12-23
- Status: accepted; **M0.5 gate FAILED on macOS Retina (2026-12-23) — the shell switches to GPUI per the gate rule below**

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

## Gate result — 2026-12-23

Measured on macOS Retina (MacBook Pro Apple M4, 3024×1964, `scale_factor = 2.0`, full-screen canvas 3024×1842) with the synthetic 50 MP JPEG, 5 runs per scenario. Full data: [docs/spikes/m0.5-report.md](../spikes/m0.5-report.md).

| Criterion | Threshold | Result | Verdict |
| --- | --- | --- | --- |
| p95 frame time, pan 300 % | ≤ 16 ms | software render p95 **3.83 ms**; paint p95 3.84 ms; frame interval p95 8.45 ms | PASS |
| Footprint at 1:1 | ≤ 60 MB | `phys_footprint` **118.6 MiB** static (151.2 MiB after pan); max RSS 188.1 MiB | **FAIL** |
| Window visible after launch | ≤ 150 ms | 50 MP app **253–318 ms** median; bare `hello_cpui` baseline **172.9 ms** median | **FAIL** |
| CI builds on ubuntu / windows / macos | green | `Spike M0.5 (CPUI)` success on all three (`6c285da`) | PASS |

The two failures are CPUI 0.4.3 baseline costs on a Retina full-screen window, not renderer costs: CPUI owns **3 × 22.0 MB IOSurfaces** (66 MB) for its window backing — above the whole 60 MB budget before any image data — and even the image-less `hello_cpui` window takes 160–222 ms to appear on this machine.

Per the gate rule above, **the shell switches to GPUI**. Before porting the canvas, milestone **M0.5b** runs a GPUI baseline spike on the same Retina Mac (window-visible time, full-screen footprint breakdown); if GPUI's own Retina swapchain also makes 60 MB unattainable, this ADR is amended with a baseline-relative footprint criterion. `core`, `cli` and `mcp` stay unaffected.

## Consequences

- We accept a young dependency (0.4.x). Mitigations: pin the exact version, keep the shell thin, and keep `core` framework-free.
- CPU rendering means our own framebuffer pipeline must be efficient: tiled decode, cached downscaled levels, and dirty-rect repaint instead of full redraws.
- No plugin or AI-generated UI runtime in the core binary. AI features remain opt-in sidecar processes.
- Until the spike runs, every memory and timing number in the docs is a design target, not a measurement. (The M0.5 spike has now run; see the gate result above and the spike report.)
