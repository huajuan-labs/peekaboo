# ADR 0002 — GPU is the compositor, not the compute engine

- Date: 2026-12-26
- Status: accepted; refreshed 2026-12-28 with the M3-09 display colour pass and M3-10 measured tone-map numbers; revisit triggers updated 2026-12-31 with BENCH-06 > 100 MP numbers
- Related: [ADR 0001](0001-ui-stack-and-architecture.md), [ARCHITECTURE.md](../ARCHITECTURE.md) §Frame pipeline, [BENCHMARKS.md](../BENCHMARKS.md)

## Decision

1. **Compressed decode and pixel passes stay in the CPU streaming tile path.** `peekaboo-core` owns JPEG/PNG streaming decode, viewport transforms, dirty-rect blitting, and the display colour passes (M3-09 matrix + TRC transform, M3-10 opt-in PQ/HLG → SDR tone map). Colour transforms run once per tile into a generation-tagged derived cache inside the existing tile-cache cap (40% reserved for derived tiles); raw tiles and the on-disk prepared cache stay colour-neutral.
2. **The GPU only uploads and composes.** GPUI 0.2.2 `RenderImage` is immutable and exposes no partial texture update, so the shell uploads only when core reports a dirty rect and swaps in a fresh texture. `FrameCoalescer` (M1-22) bounds rapid partial dirty frames to at most one render + upload per 33 ms while keeping full repaints and the first frame after idle immediate; composition reuses the previous `RenderImage` bytes and rewrites only dirty rows RGBA → BGRA, with no persistent staging buffer.
3. **No compute-shader path is added before a measured trigger.** The project does not introduce Metal / D3D12 / Vulkan compute kernels for decode, resample, histogram or colour conversion until one of the numeric revisit triggers below fires and [BENCHMARKS.md](../BENCHMARKS.md) records the numbers first.

## Reasons

- **Entropy decoding is serial and GPU-unfriendly.** Huffman/arithmetic decoding and PNG unfiltering have data-dependent branches and serial dependencies; they map poorly to SIMD-wide compute dispatch. Scaling JPEG IDCT and streaming PNG box filtering already keep 50 MP work bounded on the CPU without holding a full frame ([ARCHITECTURE.md](../ARCHITECTURE.md) §Ingest pipeline, [BENCHMARKS.md](../BENCHMARKS.md) v0.1.0 CLI `thumb` 50 MP peak RSS 11.73 MB / 292.6 ms).
- **CPU→GPU upload is a full-frame copy for one screen of work.** Because GPUI 0.2.2 cannot update a texture sub-rect, a compute pass would have to read decoded tiles back or upload the full canvas again; the CPU dirty-row RGBA → BGRA composition path already avoids a persistent full-canvas staging allocation (~18.8 MB at 2880×1712, M1-22).
- **Decoded pixels held in VRAM conflict with the footprint quotas.** ADR 0001's amended per-platform ceilings constrain steady `phys_footprint` on macOS (≤ 275 MB, peak ≤ 299 MB) and working set on Windows (≤ 150 MB) for a 50 MP prepared tile set. Resident decoded tiles in VRAM would add a second, less reclaimable copy of a working set that mmap'd clean file-backed raw tiles let the OS reclaim at will ([BENCHMARKS.md](../BENCHMARKS.md) §Hard ceilings).
- **A compute-shader path multiplies the platform test surface on hosts without GPU CI.** Metal, D3D12 and Vulkan shader compilation, driver variance and fallback paths would have to be validated on three operating systems where CI currently has no GPU; the same effort buys bounded CPU streaming that is testable headlessly in `cargo test -p peekaboo-core`.
- **Measured colour-pass cost is already inside the frame gate.** The M3-10 opt-in PQ/HLG tone map walks 204 tiles of the 8688×5792 50 MP geometry in 409.2 ms (2.01 ms/tile, tone map off 225.8 ms / 1.11 ms/tile) with peak raw + derived resident 49,819,648 B inside the 48 MiB tile-cache cap, using 256-entry EOTF and 4096-entry ACES+sRGB LUTs built once per pass ([BENCHMARKS.md](../BENCHMARKS.md) §M3-10, macOS Apple M4, commit `63b8d0a`). The earlier per-pixel `powf` version measured 3350.9 ms (16.4 ms/tile) and was replaced by the LUT approach rather than moved to the GPU.

## Numeric revisit triggers

Any one of the following, with numbers recorded in [BENCHMARKS.md](../BENCHMARKS.md) first, re-opens this decision:

1. **Pan or zoom resample over the 16 ms gate** on a reference machine (measured p95 frame time while panning at 300 % on macOS M4 and the Windows reference machine).
2. **Per-frame HDR or wide-gamut transform measured over the 16 ms gate** (M3-10) for a visible tile set on a reference machine, after the LUT / derived-cache optimisations have been exhausted.
3. **A source class where tile build dominates**, for example > 100 MP images where streaming decode or tile preparation is the measured bottleneck rather than upload or composition. BENCH-06 (commit `279aaba`, [BENCHMARKS.md](../BENCHMARKS.md) §BENCH-06) re-measured 12000×9000: core cold first frame 947.54 ms and tile preparation 2354.62 ms are one-time open costs, headless core peak RSS 59.78 MB fits the default profile, and GUI pan frame p95 is 7.37 ms — so **tile build does not dominate steady frames and this trigger remains not fired**. The same measurement records a canvas-buffer-dominated 108 MP GUI `phys_footprint` peak of 226.0 MB (50 MP 222.0 MB on the same commit) and a loaded-host 108 MP zoom frame p95 of 20.17 ms (render 15.22 ms; Windows CI previously 25.0 ms), which are recorded as ADR 0001 / INF-11 review signals with a per-profile >100 MP budget amendment; the decision to keep the GPU as compositor only is unchanged.
4. **A pack that needs GPU acceleration** (M4-02 upscale / denoise) — such a pack runs as an isolated sidecar and does not move core decode or compositing onto the GPU by itself.

## Separate route: OS fixed-function decoders

OS fixed-function decoders are a **separate platform-decoder route owned by M3-05**, not blocked by this decision: macOS ImageIO (already used by `peekaboo-app::macos_imageio` for formats core does not decode, bounded to a proxy inside `DecodeLimits`) and Windows WIC HEIF/AV1 extensions with a runtime probe. They decode compressed formats through host APIs and feed the same ingest pipeline; they are neither a compute-shader path nor a change to the GPU compositor boundary.
