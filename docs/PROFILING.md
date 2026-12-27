# Profiling playbook

One minimal recipe per platform for answering "where did the time / memory go?" in Peekaboo. Every measured number lives in [BENCHMARKS.md](BENCHMARKS.md) (with platform, commit and exact command); this playbook only names the tool, the question it answers and which benchmark row it explains. Run release binaries (`cargo build --release`) unless you are debugging a build failure.

## Compute boundary (read first)

[ADR 0002](adr/0002-gpu-compute-boundary.md) sets the boundary: compressed decode, viewport transforms, histograms and display colour passes (M3-09 matrix + TRC, M3-10 opt-in PQ/HLG tone map) run in the **CPU streaming tile path**, with derived colour tiles cached under the existing tile-cache quota; the **GPU only uploads and composes** (GPUI 0.2.2 immutable `RenderImage`, full-canvas upload bounded by `FrameCoalescer`, M1-22).

Consequence for tool choice: start with CPU sampling / allocation tracers and frame-interval timers. **CUDA-level GPU kernel profilers (Nsight Compute / Nsight Systems) are not adopted** until a compute-shader path exists and one of ADR 0002's numeric revisit triggers fires. OS fixed-function decoders (macOS ImageIO, Windows WIC in M3-05) are a separate platform-decoder route and are profiled with the host's own CPU/system tools.

## macOS — Instruments

```bash
cargo build --release
python3 benches/gen_fixture.py --width 1024 --height 1024 --out target/fixtures/1024.png
python3 benches/gen_prepared.py --width 8688 --height 5792 --out target/fixtures/prepared50mp
open -a Instruments
# Or capture a one-shot Time Profiler trace:
instruments -t "Time Profiler" ./target/release/peekaboo-gui --cache-dir target/fixtures/prepared50mp
```

- **Time Profiler** — "Which core function dominates decode, blit or the M3-09/M3-10 tile colour pass?" Explains the CLI `thumb` / `info` wall times and GUI `first_pixel_ms` / pan p95 rows in [BENCHMARKS.md](BENCHMARKS.md).
- **Allocations** — "What allocates per frame or per tile, and does the derived colour cache stay inside the tile-cache cap?" Explains `phys_footprint` idle / 50 MP and working-set-over-idle rows; `footprint -p <pid>` gives the `phys_footprint` figure used by `benches/baseline.py`.
- **Metal System Trace** — "Is the GPU upload/composite step the bottleneck, or is the UI waiting on CPU tile work?" Explains pan p95 and window-visible / first-pixel gates; GPUI 0.2.2 performs upload + composite only, so a long Metal pass here usually points to upload size rather than compute.
- Pair with `python3 benches/startup.py --runs 5 --gate` and `python3 benches/frame.py` for the gated numbers in [BENCHMARKS.md](BENCHMARKS.md).

## Windows — samply, WPS/ETW, and a GPU frame capture

```powershell
cargo build --release
samply record -- .\target\release\peekaboo.exe info target\fixtures\1024.png
# System-wide CPU / virtual-allocation / file-IO ETW trace for the GUI:
wpr -start CPU -start VirtualAllocation -start FileIO
# ... run peekaboo-gui.exe with --cache-dir or an image, then:
wpr -stop target\fixtures\peekaboo.etl
# GPU frame capture (PIX or RenderDoc):
RenderDocCmd capture -- .\target\release\peekaboo-gui.exe --cache-dir target\fixtures\prepared50mp
```

- **samply** — "Which CPU stack dominates the command?" Explains the Windows CLI rows (`info`, `thumb`, `budget`) in [BENCHMARKS.md](BENCHMARKS.md).
- **WPS / ETW (`wpr` + Windows Performance Analyzer)** — "Where do working-set growth, pool allocations and slow file reads come from?" Explains `WorkingSet64` / `PeakWorkingSet64` from `benches/mem.ps1` and `benches/gui.ps1`, including the 50 MP working-set-over-idle rows.
- **PIX or RenderDoc GPU frame capture** — "How long is the upload + composite frame, and is any unexpected GPU work present?" Explains pan p95 and frame-interval rows from `benches/frame.py`; per ADR 0002 there should be no compute dispatch from Peekaboo itself.
- If the trace points to the Windows OCR / codec sidecar, profile that separate process (`packs/ocr-windows`, `packs/codec`) rather than the viewer core.

## Linux — perf and samply

```bash
cargo build --release
python3 benches/gen_fixture.py --width 1024 --height 1024 --out target/fixtures/1024.png
perf record -g -- ./target/release/peekaboo info target/fixtures/1024.png
perf report
samply record -- ./target/release/peekaboo info target/fixtures/1024.png
```

- **perf** (`record -g` / `report`, `stat`) — "Which CPU path dominates decode, histogram or tile blitting, and how many cycles / cache misses does it take?" Explains CLI and core streaming numbers in [BENCHMARKS.md](BENCHMARKS.md).
- **samply** — "What is the flamegraph of the same run, with symbols resolved through the local build?" Same rows, complementary view; useful when comparing a suspected regression against a frozen baseline.
- `benches/mem.sh` provides the peak-RSS/linked command summary; Linux GUI pan p95 and frame interval remain unmeasured until a Linux reference machine runs `benches/frame.py` (see the honest gaps in [BENCHMARKS.md](BENCHMARKS.md)).

## Reading the results

1. Compare against the frozen baseline and hard ceilings in [BENCHMARKS.md](BENCHMARKS.md) before changing code.
2. If CPU tile build is the bottleneck, optimise inside `peekaboo-core` (streaming bands, LUTs, derived cache) first — see the M3-10 tone-map row for how a per-pixel `powf` regression was removed.
3. If upload/composite is the bottleneck, check `FrameCoalescer` and dirty-rect coverage in `peekaboo-app` before considering any GPU compute path.
4. Only if a measured number crosses an [ADR 0002](adr/0002-gpu-compute-boundary.md) revisit trigger should the GPU compute boundary be reopened; record the new number in [BENCHMARKS.md](BENCHMARKS.md) first.
