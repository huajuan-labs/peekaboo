# Architecture

## Memory budget (design targets)

| Component | Cap |
| --- | --- |
| Process baseline | 12 MB |
| Thumbnail cache | 16 MB |
| Decode buffers | 24 MB |
| Tile cache | 48 MB |
| GPU textures | 24 MB |
| **Total** | **124 MB** |

Users can choose a lower profile (64 MB) or a higher one (256 MB). Every large allocation goes through the quota manager; exceeding a cap triggers LRU eviction.

## Module boundaries

- `core` — decoding, tile cache, quota manager, image info. No UI dependencies. Must be testable headlessly.
- `view` — winit + wgpu viewport. Renders tiles supplied by `core`.
- `cli` — machine-readable interface. Every capability exposed to the GUI must also be available here as JSON.
- `mcp` — thin adapter over `cli` tools. Protocol code must not leak into `core`.
- `ai-packs` — separate processes, downloaded on demand, killed after idle. Never linked into the main binary.

## Hard rules for contributors (including AI agents)

1. **Never decode an entire image into a `Vec<u8>` for display.** Use tiled or streaming decoding.
2. **Never hold a decoded buffer longer than necessary.** Scope it, drop it, let the quota manager account for it.
3. **No runtime, no GC, no WebView, no bundled model weights in the core binary.**
4. **New dependencies must be justified in the PR** with their binary-size and memory impact. Prefer `zune-*` over general-purpose `image` features where possible.
5. **Any capability added to the GUI must have a CLI/JSON equivalent.**
6. **AI features are opt-in sidecars.** The core viewer must work fully offline with no downloads.
7. **Write operations from agent interfaces are opt-in.** Default to read-only.

## Verification

- Linux: `/usr/bin/time -v`, `heaptrack`, or `/proc/<pid>/status`
- macOS: `/usr/bin/time -l`, `footprint`
- Windows: `GetProcessMemoryInfo`, ETW

Memory benchmarks must assert RSS ceilings in CI. See `benches/`.
