# Architecture

> Status: decided on 2026-12-23. The Cargo workspace split (`core` / `cli` / `mcp` / `app`) is implemented; decoding, tile cache, viewport math, software framebuffer and the CPUI shell are not implemented yet. Every number below is a design target until measured.

## Stack

| Layer | Choice | Why |
| --- | --- | --- |
| UI shell | CPUI 0.4.x (CPU-rendered, immediate mode, Apache-2.0) | 28 MB idle window, 3 MB hello binary, ~100 ms to window, native window / IME / clipboard / dialogs / accessibility, verified on macOS 13+, Windows 10, Linux glibc 2.28 |
| Image canvas | In-house software renderer in `core` (CPU framebuffer, tiled blit) | The canvas is the product; keeping it in `core` makes the shell replaceable |
| Fallback shell | GPUI (Zed) | Only if the M0.5 gate fails |
| Decoding | `image` (png + jpeg) as the M0 baseline; `zune-*` swap decided by benchmark in M2 | Avoids premature dependency churn |
| CLI / MCP | Pure Rust, JSON, MCP over stdio, no UI dependency | Agent-native contract |
| Concurrency | std threads + bounded channels; no async runtime | Fewer moving parts, predictable memory |
| Config | TOML + serde, `dirs` for paths | No runtime, no background service |
| License | MIT for our code; dependencies must be MIT or Apache-2.0 | Keeps the core free forever |

Rejected alternatives and the gate criteria: [adr/0001-ui-stack-and-architecture.md](adr/0001-ui-stack-and-architecture.md).

## Crate layout (Cargo workspace)

```
crates/
  peekaboo-core/   lib   decoding, tile cache, quota manager, viewport math, software framebuffer
  peekaboo-cli/    bin   `peekaboo` — JSON CLI (info, thumb, budget, ...)
  peekaboo-mcp/    bin   `peekaboo-mcp` — thin MCP stdio adapter over core
  peekaboo-app/    bin   `peekaboo-gui` — CPUI shell: window, toolbar, sidebar, shortcuts
  peekaboo-ai-*/   bin   optional sidecars, separate processes, downloaded on demand
```

Dependency direction is one-way: `app → core`, `cli → core`, `mcp → core`. Nothing in `core` may depend on a UI crate, a windowing crate or a network stack. `core` must stay testable headlessly.

## Frame pipeline

1. `core` keeps a decoded-tile cache under a quota; tiles come from a small decode worker pool.
2. The viewport transform (zoom / pan / rotate / fit / 1:1) is pure math in `core`.
3. `core` renders the visible tiles into a CPU framebuffer sized to the canvas, repainting dirty regions only.
4. The shell paints that framebuffer and forwards input events back to `core`.

Because of this split, swapping CPUI for GPUI later touches window setup, widgets and event plumbing — nothing else.

## Memory budget (design targets, unverified)

| Component | Cap |
| --- | --- |
| Window + widget shell (CPUI) | 32 MB |
| Framebuffer (visible canvas, incl. resize target) | 12 MB |
| Tile cache | 48 MB |
| Decode buffers | 24 MB |
| Thumbnail cache | 12 MB |
| Misc (config, stacks, allocator slack) | 12 MB |
| **Default profile total** | **140 MB** |

Profiles: `lean` 96 MB, `default` 140 MB, `roomy` 256 MB. Every large allocation goes through the quota manager; exceeding a cap triggers LRU eviction, never swapping.

Idle target with no image loaded: ≤ 40 MB.

## Hard rules for contributors (including AI agents)

1. **Never decode an entire image into a `Vec<u8>` for display.** Use tiled or streaming decoding. `thumb` is the only temporary exception and must move to scaled decoding.
2. **Never hold a decoded buffer longer than necessary.** Scope it, drop it, let the quota manager account for it.
3. **No runtime, no GC, no WebView, no JS engine, no bundled model weights in the core binary.**
4. **`core` must not depend on any UI or windowing crate.**
5. **New dependencies must be justified in the PR** with their binary-size and memory impact. Prefer `zune-*` over general-purpose `image` features where benchmarks support it.
6. **Any capability added to the GUI must have a CLI/JSON equivalent.**
7. **AI features are opt-in sidecars.** The core viewer must work fully offline with no downloads.
8. **Write operations from agent interfaces are opt-in.** Default to read-only.

## Verification

- Linux: `/usr/bin/time -v`, `heaptrack`, or `/proc/<pid>/status`
- macOS: `/usr/bin/time -l`, `footprint`
- Windows: `GetProcessMemoryInfo`, ETW

Memory benchmarks must assert RSS ceilings in CI. See `benches/`.
