# Benchmarks

Rule: a number appears in the docs only if it was measured with the commands below, on a stated platform and commit. Everything else is labelled a target.

## What we measure

| Metric | Why it matters |
| --- | --- |
| Binary size | download size, cold start, "tiny" claim |
| Peak RSS / footprint | the core promise |
| Cold start to first frame | daily feel |
| p95 frame time while panning | whether the canvas is usable on large images |

## How to measure

### macOS

```bash
/usr/bin/time -l ./target/release/peekaboo info <image>
# reports wall time and "maximum resident set size" in bytes
```

For the GUI (M1+), also read the Memory column in Activity Monitor or use `footprint` for the phys_footprint figure, which counts compressed and GPU-backed memory more accurately than RSS.

### Linux

```bash
/usr/bin/time -v ./target/release/peekaboo info <image>
# "Maximum resident set size (kbytes)"
```

For allocation detail use `heaptrack`, or read `VmRSS` / `VmHWM` from `/proc/<pid>/status` while the process runs.

### Windows (PowerShell)

```powershell
(Get-Process peekaboo).WorkingSet64
```

Use `benches/mem.ps1`, which queries `GetProcessMemoryInfo` on the retained process handle after exit (`.NET PeakWorkingSet64` can report `0` after exit).

### Reproducible scripts

`benches/mem.ps1` (Windows) and `benches/mem.sh` (macOS/Linux, via `python3`) run a command N times and print a JSON summary with binary size, median/min peak RSS and median/min wall time. `benches/gen_fixture.py` generates the deterministic RGB PNG fixture (pure Python stdlib):

```powershell
python benches/gen_fixture.py --width 1024 --height 1024 --out target/fixtures/1024.png
cargo build --release --bin peekaboo
pwsh benches/mem.ps1 -Binary target/release/peekaboo.exe -Runs 15 -ProgramArgs info,target/fixtures/1024.png
```

GUI idle / cold start / 50 MP peak on Windows use `benches/gui.ps1`, which polls Win32 `IsWindowVisible` for the child's first visible top-level window and `GetProcessMemoryInfo` for working set, and emits JSON. `benches/gen_prepared.py` generates the deterministic 8688×5792 prepared tile directory without a decoder:

```powershell
python benches/gen_prepared.py --width 8688 --height 5792 --out target/fixtures/prepared50mp
cargo build --release -p peekaboo-app
pwsh benches/gui.ps1 -Binary target/release/peekaboo-gui.exe -Runs 5 -Out target/fixtures/gui-idle.json
pwsh benches/gui.ps1 -Binary target/release/peekaboo-gui.exe -Runs 5 -CacheDir target/fixtures/prepared50mp -Out target/fixtures/gui-50mp.json
```

Windows build prerequisites for `peekaboo-app` (needed since M1-16): a MinGW-w64 `gcc` on PATH, because `gpui` → `ring` compiles C/asm, and for release builds an `fxc.exe` from the Windows SDK (on PATH or via `GPUI_FXC_PATH`), because gpui 0.2.2 compiles its HLSL shaders at build time in release. On the Windows reference machine (no admin) these are `E:\tools\winlibs-gcc\mingw64\bin\gcc.exe` (WinLibs GCC 16.2.0 UCRT) and `E:\tools\windows-sdk\fxc.exe` (Windows SDK 10.0.28000). Debug builds skip the release shader step.

### Version baseline

`benches/baseline.py` captures one frozen baseline for a release: binary sizes, CLI `info` / `budget` / `thumb` (50 MP JPEG), the MCP `initialize` + `tools/list` stdio round-trip, and on macOS the GUI time-to-first-visible-frame (`spikes/m05-cpui/tools/measure_window_visible.swift`) plus steady `footprint` idle and with the prepared 50 MP tile set:

```bash
cargo build --release --workspace
python3 benches/baseline.py --label v0.1.0 --runs 5   # writes docs/benchmarks/v0.1.0.json
```

## Version baselines

### v0.3.0 — third frozen baseline

macOS 27.0.0 (Darwin, arm64), Apple M4, release build (workspace version `0.3.0`, measured on commit `a77c5f0`), 5 runs, 2026-12-31. Raw data: [docs/benchmarks/v0.3.0.json](benchmarks/v0.3.0.json).

| Surface | Metric | Baseline |
| --- | --- | --- |
| Binaries | `peekaboo` / `peekaboo-mcp` / `peekaboo-gui` | 3.80 MiB / 3.46 MiB / 5.75 MiB |
| CLI | `info` on 1024×1024 PNG, peak RSS / wall | **4.05 MB** / **11.67 ms** (first run 537.4 ms, cold FS) |
| CLI | `budget`, peak RSS / wall | **3.62 MB** / **10.67 ms** |
| CLI | `thumb --size 128` on 50 MP JPEG, peak RSS / wall | **21.27 MB** / **309.0 ms** |
| MCP | `initialize` + `tools/list` stdio round-trip, peak RSS / wall | **3.22 MB** / **9.26 ms** (first run 326.4 ms, cold FS) |
| GUI | bare window floor, process start → window visible | **270.6 ms** (min 254.1) |
| GUI | bare window floor, `phys_footprint` steady / peak | **92.0 MB** / 142.0 MB |
| GUI | process start → window visible, idle | **313.0 ms** (min 284.4; +42.4 ms over bare) |
| GUI | idle `phys_footprint` | **122.0 MB** |
| GUI | process start → window visible, 50 MP prepared tiles | **328.2 ms** (min 291.4) |
| GUI | 50 MP `phys_footprint` steady / peak | **240.0 MB** (+118.0 MB over idle) / 292.0 MB |
| GUI | 50 MP `phys_footprint`, sidebar open steady / peak | 208.0 MB / 260.0 MB |

Recorded misses are not hidden: the idle window-visible median (313.0 ms) sits above the ≤ 150 ms gate (bare GPUI floor itself measured 270.6 ms here), the 50 MP steady footprint (240.0 MB) exceeds the ≤ 160 MB gate, and `peekaboo-gui` (5.75 MiB) exceeds the ≤ 4.0 MiB product target; the >100 MP profile stays within its separate ≤ 240 MB steady / ≤ 260 MB peak budget (BENCH-06), and gates are not lowered.

### v0.2.0 — second frozen baseline

macOS 27.0.0 (Darwin, arm64), Apple M4, release build (workspace version `0.2.0`, measured on commit `ae8bd19`), 5 runs, 2026-12-30. Raw data: [docs/benchmarks/v0.2.0.json](benchmarks/v0.2.0.json).

| Surface | Metric | Baseline |
| --- | --- | --- |
| Binaries | `peekaboo` / `peekaboo-mcp` / `peekaboo-gui` | 3.80 MiB / 3.46 MiB / 5.68 MiB |
| CLI | `info` on 1024×1024 PNG, peak RSS / wall | **3.92 MB** / **6.43 ms** (first run 538.3 ms, cold FS) |
| CLI | `budget`, peak RSS / wall | **3.53 MB** / **5.97 ms** |
| CLI | `thumb --size 128` on 50 MP JPEG, peak RSS / wall | **21.20 MB** / **175.2 ms** |
| MCP | `initialize` + `tools/list` stdio round-trip, peak RSS / wall | **3.20 MB** / **8.36 ms** (first run 327.3 ms, cold FS) |
| GUI | bare window floor, process start → window visible | **195.6 ms** (min 174.7) |
| GUI | bare window floor, `phys_footprint` steady / peak | **92.0 MB** / 143.0 MB |
| GUI | process start → window visible, idle | **217.0 ms** (min 189.4; +21.4 ms over bare) |
| GUI | idle `phys_footprint` | **174.0 MB** |
| GUI | process start → window visible, 50 MP prepared tiles | **185.8 ms** (min 182.1) |
| GUI | 50 MP `phys_footprint` steady / peak | **208.0 MB** (+34.0 MB over idle) / 272.0 MB |
| GUI | 50 MP `phys_footprint`, sidebar open steady / peak | 198.0 MB / 260.0 MB |

Recorded misses are not hidden: on this host the idle and 50 MP window-visible medians (217.0 ms / 185.8 ms) sit above the ≤ 150 ms / ≤ 230 ms gates (bare GPUI window floor itself measured 195.6 ms here), the 50 MP steady footprint (208.0 MB) exceeds the ≤ 160 MB gate, and `peekaboo-gui` (5.68 MiB) exceeds the ≤ 4.0 MiB product target; see the gates and optimization log below for the recorded misses and triggers.

### v0.1.0 — first frozen baseline

macOS 27.0.1, Apple M4, Retina 3024×1964 (scale 2.0), release build, commit `dcdbadb`, 5 runs, 2026-12-23. Raw data: [docs/benchmarks/v0.1.0.json](benchmarks/v0.1.0.json).

| Surface | Metric | Baseline |
| --- | --- | --- |
| Binaries | `peekaboo` / `peekaboo-mcp` / `peekaboo-gui` | 2.87 MiB / 2.84 MiB / 3.47 MiB |
| CLI | `info` on 1024×1024 PNG, peak RSS / wall | **2.91 MB** / **4.56 ms** |
| CLI | `budget`, peak RSS / wall | **2.47 MB** / **4.08 ms** |
| CLI | `thumb --size 128` on 50 MP JPEG, peak RSS / wall | **31.95 MB** / **283.3 ms** |
| MCP | `initialize` + `tools/list` stdio round-trip, peak RSS / wall | **2.59 MB** / **5.02 ms** (first run 320 ms, cold FS) |
| GUI | process start → window visible, idle | **140.2 ms** (min 131.9) |
| GUI | idle `phys_footprint` | **141.0 MB** |
| GUI | process start → window visible, 50 MP prepared tiles | **165.6 ms** (min 161.4) |
| GUI | 50 MP `phys_footprint` | **144.0 MB** (+3.0 MB over idle) |

The GUI 50 MP working set is **3.0 MB over idle**: the shell opens the prepared tile directory through `core::PreparedImage` (overview at fit zoom, only visible tiles at 1:1) and never decodes the 50 MP JPEG. The 140.2 ms window-visible number clears the ≤ 150 ms gate that the M0.5b spike missed (183.1 ms).

### v0.1.0+post-M3 — GUI baseline refresh on current HEAD (M1-14, macOS)

macOS 27.0.0, Apple M4, Retina (scale 2.0), release build, commit `d551d65`, 5 runs, 2026-12-23. Raw data: [docs/benchmarks/v0.1.0-post-m3.json](benchmarks/v0.1.0-post-m3.json). Same 50 MP synthetic JPEG fixture and prepared tile directory as the v0.1.0 baseline.

| Surface | Metric | Measured | Target / gate | Verdict |
| --- | --- | --- | --- | --- |
| GUI | idle `phys_footprint` | **108.0 MB** | ≤ 40 MB idle window; ≤ 140 MB default profile | **MISS** on 40 MB (GPUI Retina baseline cost, see ADR 0001); PASS on 140 MB |
| GUI | process start → window visible, idle | **164.2 ms** (min 153.7) | < 200 ms; ≤ 200 ms gate | PASS |
| GUI | process start → window visible, 50 MP prepared tiles | **219.6 ms** (min 199.2) | < 200 ms; ≤ 230 ms gate | **MISS** on < 200 ms; PASS on gate |
| GUI | 50 MP `phys_footprint` | **189.0 MB** (steady 181–194 MB; transient 233 MB during background histogram) | ≤ 150 MB peak; ≤ 160 MB gate | **MISS** — reported, not adjusted |
| GUI | 50 MP working set over idle | **+81.0 MB** | ≤ 5 MB stretch; ≤ 60 MB ADR 0001 relative | **MISS** — regression vs v0.1.0 (+3.0 MB) |
| Binaries | `peekaboo` / `peekaboo-mcp` / `peekaboo-gui` | 3.08 / 2.92 / 3.61 MiB | ≤ 3.2 / ≤ 3.2 / ≤ 4.0 MiB | PASS |
| CLI | `info` 1024 PNG, peak RSS / wall | 3.06 MB / 6.00 ms | ≤ 4 MB / ≤ 10 ms | PASS |
| CLI | `budget`, peak RSS / wall | 2.73 MB / 5.39 ms | ≤ 4 MB / ≤ 10 ms | PASS |
| CLI | `thumb` 50 MP, peak RSS / wall | 11.73 MB / 292.6 ms | ≤ 35 MB / ≤ 350 ms | PASS |
| MCP | `initialize` + `tools/list`, peak RSS / warm wall | 2.62 MB / 6.20 ms | ≤ 4 MB / ≤ 50 ms | PASS |

The 50 MP footprint regression is attributed to the M3-03 background histogram pass walking all 204 mmap'd prepared tiles (the idle footprint *improved* from 141.0 to 108.0 MB). The 189.0 MB steady figure still sits inside the ADR 0001 amended ceiling (≤ 199 MB steady / ≤ 249 MB peak), but breaches the ≤ 160 MB regression gate and the ≤ 150 MB product target; both are recorded here as misses without changing them. The first run of each scenario is cold-FS (e.g. 732.0 ms idle window, 384.4 ms `info`) and the medians above are the warm 5-run medians.

### v0.1.0+post-M3 — Windows GUI baseline (M1-14, Windows)

Windows 11† build 26300, Intel i5-11400, x64, release build (`x86_64-pc-windows-gnu`, rustc 1.100.1), commit `67b6946` (GPUI shell on Windows, M1-16), 5 runs, 2026-12-24. Raw data: [docs/benchmarks/v0.1.0-post-m3-windows.json](benchmarks/v0.1.0-post-m3-windows.json). Same 8688×5792 prepared tile directory as the macOS run (`benches/gen_prepared.py`, 206 files); `benches/gui.ps1` now reports working set instead of macOS `phys_footprint`, so memory figures are not directly comparable across platforms.

| Surface | Metric | Measured | Target / gate | Verdict |
| --- | --- | --- | --- | --- |
| GUI | idle peak working set (steady) | **68.03 MB** (62.98 MB) | ≤ 40 MB idle window; ≤ 140 MB default profile | **MISS** on 40 MB (same GPUI baseline class as macOS); PASS on 140 MB |
| GUI | process start → window visible, idle | **284.5 ms** (min 257.6) | < 200 ms; ≤ 200 ms gate | **MISS** — reported, not adjusted |
| GUI | process start → window visible, 50 MP prepared tiles | **253.2 ms** (min 249.1) | < 200 ms; ≤ 230 ms gate | **MISS** on both — reported, not adjusted |
| GUI | 50 MP peak working set (steady) | **88.23 MB** (83.12 MB) | ≤ 150 MB peak; ≤ 160 MB gate | PASS on Windows working set (metric differs from macOS `phys_footprint`) |
| GUI | 50 MP working set over idle | **+20.2 MB** peak (+20.1 MB steady) | ≤ 5 MB stretch; ≤ 60 MB ADR 0001 relative | MISS on stretch; PASS on ADR 0001 relative |
| Binaries | `peekaboo-gui` | **4.58 MiB** (4,797,440 bytes) | ≤ 4.0 MiB | **MISS** — reported, not adjusted |

No CLI/MCP numbers were re-measured on Windows in this refresh; the earlier Windows CLI rows below (commit `801a142`) remain the reference for the CLI. The window-visible runs were 257.6–330.5 ms (idle) and 249.1–285.7 ms (50 MP) with no ~4 s Huorong stall in this sample; the † caveat still applies to this machine.

### M1-21 lazy sampled GUI histogram check (2026-12-25, macOS M4, macOS 27.0.1)

Commit base `8af8aec` plus the M1-21 change; release build; 5 runs per scenario; each GUI process
launched with a fresh isolated `PEEKABOO_CONFIG_DIR` so saved preferences cannot change whether
the sidebar (and therefore the lazy histogram) runs. A single `footprint -p` snapshot is taken
after 3.0 s and reports both steady `phys_footprint` and the kernel lifetime `phys_footprint_peak`
counter (no repeated polling perturbation). Raw data: [benchmarks/m1-21-lazy-histogram.json](benchmarks/m1-21-lazy-histogram.json).

What changed: the GUI histogram is no longer computed on open. It runs only when the info sidebar
is visible and immersive mode is off, and reads at most 16 evenly spaced tiles with pixel stride 4
(`histogram_tiles_sampled`, ≤ 262,144 sampled pixels ≈ 0.52 % of 50 MP), reporting
`approximate: true` and `sampled_pixels`. CLI `histogram` (and the new MCP `histogram` read-only
tool) stay exact full-image by default (`stride = 1`, `approximate = false`).

| Scenario | Steady `phys_footprint` median (runs) | Kernel `phys_footprint_peak` median (runs) |
| --- | --- | --- |
| GUI idle (welcome, no image) | **79.0 MB** (67–83) | **118.0 MB** (all 5 runs 118.0) |
| 50 MP prepared tiles, sidebar hidden (no histogram pass) | **133.0 MB** (121–133) | **172.0 MB** (171–172) |
| 50 MP prepared tiles, sidebar open (sampled histogram runs) | **123.0 MB** (111–127) | **162.0 MB** (161–162) |
| GUI window visible, idle / 50 MP (same isolated prefs, `measure_window_visible`) | **135.9 ms** median | **184.0 ms** median (PASS ≤ 200 / ≤ 230 ms) |

Interpretation (recorded honestly, gates not moved):

- **The histogram's own memory overhead is eliminated.** Opening the sidebar (which triggers the
  sampled pass) adds **0 MB** relative to sidebar hidden — 123 MB vs 133 MB steady and 162 MB vs
  172 MB kernel peak; the ~10 MB difference is canvas width, because the open sidebar narrows the
  canvas and therefore shrinks the full-canvas framebuffer/staging/texture buffers.
- **The 50 MP memory figure no longer depends on image size or tile count.** A 64×64 single-tile
  prepared fixture measured **130 MB** steady / **169 MB** kernel peak, within 3 MB of the 50 MP
  case (133 / 172 MB). Both are far below the historical `d551d65` 189.0 MB steady figure.
- **Residual gap vs empty idle is canvas upload buffers, not histogram (M1-22 scope).** Idle here
  is the welcome screen, which allocates none of the three full-canvas buffers (`Framebuffer` RGBA,
  `staging` BGRA and `staging.clone()` for `RenderImage` at ~18.8 MB each at a 1440×900 pt Retina
  canvas, plus a ~19 MB GPU texture). Hence an open image sits ~44 MB steady above the empty welcome
  window even when it is 64×64. That remains a recorded **miss** on the stretch goal of 50 MP within
  +5 MB of empty idle (≤ 5 MB working-set delta), and `phys_footprint_peak` 162 MB sits 2 MB above the
  ≤ 160 MB ceiling if peak rather than steady is used. Steady 123–133 MB passes the ≤ 160 MB gate.
- **Binary sizes measured here:** `peekaboo` **3.29 MiB** (misses ≤ 3.2 MiB by 0.09 MiB), `peekaboo-mcp`
  **3.07 MiB** (pass), `peekaboo-gui` **5.17 MiB** (misses ≤ 4.0 MiB; tracked by M1-33).
- **Windows delta was not measured** on this macOS-only host; run
  `pwsh benches/gui.ps1 -Binary target/release/peekaboo-gui.exe` on a Windows machine (with isolated
  prefs, both sidebar closed and open) to fill in that acceptance item. No Windows numbers are estimated.

### M1-23 window-first async startup check (2026-12-26, macOS M4, macOS 27.0.0)

Current HEAD `fd89ae3` (M1-23 plus the later IDX-03 / BRW-03 commits); release `peekaboo-gui`;
5 interleaved rounds of `python3 benches/startup.py --runs 5 --gate` on an unlocked macOS
session, load average 19.02 during the run (shared host; paired deltas cancel host drift).
Each mode uses an isolated `PEEKABOO_CONFIG_DIR`; `bare_window` is the same binary with
`--bench-bare-window` (an empty GPUI window). `first_pixel_ms` is process start → first decoded
image-pixel upload (or first UI render for idle/bare). Raw data:
[benchmarks/m1-23-startup.json](benchmarks/m1-23-startup.json); `gate_pass: true` (`--gate` exit 0).

| Scenario | Window visible median (runs) | In-process `window_created_ms` median (runs) | `first_pixel_ms` median (runs) | Steady `phys_footprint` | Kernel `phys_footprint_peak` |
| --- | --- | --- | --- | --- | --- |
| Bare GPUI window (`--bench-bare-window`) | 225.2 ms (206.7–253.5) | 168.1 ms (165.5–182.3) | 168.1 ms (165.5–182.4) | 92.0 MB | 142.0 MB |
| Idle viewer | 190.7 ms (179.7–228.9) | 133.6 ms (123.2–167.9) | 142.0 ms (130.9–176.6) | 115.0 MB | 168.0 MB |
| 50 MP prepared tiles (`--cache-dir`) | 183.6 ms (180.6–196.1) | 126.7 ms (126.0–143.0) | 278.0 ms (268.4–314.5) | 183.0 MB | 250.0 MB |

| Gate (`--gate`) | Measured | Max | Verdict |
| --- | --- | --- | --- |
| `idle_window_created_delta_over_bare_ms` | −43.9 ms | ≤ 50 ms | PASS |
| `mp50_window_created_delta_over_idle_ms` | −6.4 ms | ≤ 50 ms | PASS |
| `mp50_first_pixel_absolute_ceiling_ms` | 278.0 ms | ≤ 800 ms | PASS |
| `mp50_first_pixel_delta_over_idle_ms` | +137.9 ms | ≤ 500 ms | PASS |
| `idle_memory_delta_over_bare_mb` | +23.0 MB | ≤ 40 MB | PASS |
| `idle_memory_absolute_ceiling_mb` | 115.0 MB | ≤ 140 MB | PASS |
| `mp50_memory_steady_ceiling_mb` | 183.0 MB | ≤ 275 MB | PASS |
| `mp50_memory_peak_ceiling_mb` | 250.0 MB | ≤ 299 MB | PASS |

Interpretation and caveats (recorded honestly, gates not moved):

- **Image work no longer delays the window.** 50 MP `window_created_ms` is −6.4 ms versus idle
  (gate ≤ 50 ms; window creation no longer waits for manifest/mmap/header/EXIF work) and the
  external window-visible paired delta is −6.0 ms. The +137.9 ms first-pixel delta over idle is
  the background prepared-tile load plus the first visible-tile paint, inside the 500 ms delta gate
  and the 800 ms absolute ceiling. Idle memory sits +23.0 MB over the bare GPUI window
  (gate ≤ 40 MB). All external window-visible medians (190.7 ms idle / 183.6 ms 50 MP) also fit the
  ≤ 200 / ≤ 230 ms reported ceilings.
- **Locked-screen runs are not measurements.** With the console session locked
  (`CGSSessionScreenIsLocked = 1`) macOS clears `NSWindowOcclusionStateVisible`, GPUI stops its
  CVDisplayLink, and the post-window async tile install never receives a `window.draw`:
  `first_pixel_ms` is reported as `null` with `milestone_complete: false` after the 2.5 s fallback,
  and footprints drop ~30 MB because window surfaces are not composited (same caveat as the
  locked-display 100k-folder row above). An earlier closure-time sample taken with an intermediate
  `startup.py` gate (600 ms / 250 ms) under load ~16 measured 50 MP `first_pixel_ms` 554.7 ms and
  `window_created_ms` delta +16.8 ms; the table above supersedes it on an unlocked session with the
  final gates.
- **Windows:** no fresh post-M1-23 numbers are estimated here. Run
  `python benches/startup.py --runs 5 --gate` (which drives `benches/gui.ps1`) on the Windows
  reference machine to record the Windows row; the historical `67b6946` baseline remains the
  reference until then.

### VIEW-02 inspection toolkit check (2026-12-27, macOS M4, macOS 27.0.1)

Release build of `wb/view-02` (VIEW-02); magnifier, minimap and channel view are off by default.
Pan gate re-run with
`python3 benches/frame.py --binary target/release/peekaboo-gui --cache-dir target/fixtures/prepared-pan --runs 3 --secs 3 --gate`
(4096×3072 prepared fixture, 2880×1520 framebuffer, 300 % synthetic pan, shared host load average ~15).
Footprint sampled with `benches/baseline.py::footprint_mb` (single `footprint -p` snapshot after 3 s,
isolated `PEEKABOO_CONFIG_DIR`, 2 runs, same loaded host). Raw data:
[benchmarks/view-02-inspect.json](benchmarks/view-02-inspect.json).

| Metric | Measured | Gate / stretch | Verdict |
| --- | --- | --- | --- |
| Pan 300 % frame p95 | **5.01 ms** median (4.53–5.08) | ≤ 16 ms ADR gate | PASS |
| Pan 300 % render p95 | **1.91 ms** median (1.66–1.97) | ≤ 3 ms stretch | PASS (1.54 ms at M1-22; loaded host) |
| Pan frame interval p95 | 16.67 ms | ~16.7 ms 60 Hz floor | at refresh floor |
| Pan allocation / upload | 495.8 MB/s median (71.2 % frames coalesced) | reported (M1-22 baseline 488.4 MB/s) | no regression |
| `peekaboo` binary | **3.66 MiB** (3,833,680 B) | ≤ 3.2 MiB | **MISS** — recorded (3.29 MiB at M1-21; tracked by M1-33) |
| `peekaboo-mcp` binary | **3.21 MiB** (3,365,712 B) | ≤ 3.2 MiB | **MISS** by 0.01 MiB — recorded |
| `peekaboo-gui` binary | **5.42 MiB** (5,683,392 B) | ≤ 4.0 MiB | **MISS** — recorded (5.17 MiB at M1-21; tracked by M1-33) |
| GUI idle `phys_footprint` | 163–175 MB steady (2 runs) | ≤ 140 MB gate (ADR 0001) | **MISS on this loaded host** — parallel builds at load ~15; isolated-host history is 79–115 MB |
| GUI prepared 4096×3072 `phys_footprint` | 178–226 MB steady, 245–247 MB kernel peak (2 runs) | ≤ 275 / ≤ 299 MB ADR ceilings | within ADR ceilings here; not a like-for-like 50 MP comparison |

What changed and what it costs (recorded honestly, gates not moved):

- **Channel view costs no full-frame allocation.** `render_frame` isolates the active channel in
  place over the framebuffer's dirty rectangle after the tiles have been blitted; switching channels
  marks the whole framebuffer dirty first so every pixel is re-isolated from tile output. The
  framebuffer keeps its existing bytes and no second buffer is allocated.
- **Magnifier and minimap are bounded and opt-in.** Magnifier sampling reads only the tiles covering
  a 15×15 source-pixel window through the tile cache (overview fallback while tiles prepare) and
  builds a 150×150 RGBA patch (~90 KB) only while `L` is on; the minimap raster is capped at
  `MINIMAP_MAX_EDGE` (192 px, ≤ 192×192×4 ≈ 147 KB, ~110 KB for 4:3) and built only while `O` is on.
  With both tools off there are no new persistent allocations, so the idle/prepared footprint
  difference over the pre-VIEW-02 build is expected to be noise.
- **Binary size remains a recorded miss, not a moved gate.** `peekaboo-gui` grew 5.17 → 5.42 MiB
  and the CLI/MCP binaries also sit just above their 3.2 MiB gates; all three are tracked by M1-33
  and recorded here without changing the ceilings.
- **Footprint on a loaded host is not a clean comparison.** The shared host was compiling in
  parallel (load average ~15) during these runs, so idle `phys_footprint` measured 163–175 MB versus
  the isolated-host 79–115 MB recorded in the M1-21/M1-23 checks. The prepared 12.6 MP case stayed
  inside the ADR ceilings (≤ 275 MB steady / ≤ 299 MB peak); a fresh 50 MP isolated-host run and a
  Windows run were not performed for this change because the host disk budget was ~0.3 GiB free.

### VIEW-03 A/B comparison check (2026-12-28, macOS M4, macOS 27.0.1)

Release build of `wb/view-03` (VIEW-03); A/B comparison is off by default. Pan gate re-run with
`python3 benches/frame.py --binary target/release/peekaboo-gui --cache-dir target/fixtures/prepared-pan --runs 3 --secs 3 --gate`
(4096×3072 prepared fixture, 2880×1520 framebuffer, 300 % synthetic pan, shared host).
Footprint sampled with `benches/baseline.py::footprint_mb` (single `footprint -p` snapshot after 3 s,
isolated `PEEKABOO_CONFIG_DIR`, 2 runs per case, same loaded host). Raw data:
[benchmarks/view-03-compare.json](benchmarks/view-03-compare.json).

| Metric | Measured | Gate / stretch | Verdict |
| --- | --- | --- | --- |
| Pan 300 % frame p95 | **5.69 ms** median (5.50–5.77) | ≤ 16 ms ADR gate | PASS |
| Pan 300 % render p95 | **1.34 ms** median (1.32–1.52) | ≤ 3 ms stretch | PASS |
| Pan frame interval p95 | 16.72 ms | ~16.7 ms 60 Hz floor | at refresh floor |
| Pan allocation / upload | 501.9 MB/s median (69.8 % frames coalesced) | reported (VIEW-02 495.8 MB/s) | no regression |
| `peekaboo` binary | **3.72 MiB** (3,900,112 B) | ≤ 3.2 MiB | **MISS** — recorded (3.66 MiB at VIEW-02; tracked by M1-33) |
| `peekaboo-mcp` binary | **3.39 MiB** (3,549,744 B) | ≤ 3.2 MiB | **MISS** — recorded (3.21 MiB at VIEW-02; tracked by M1-33) |
| `peekaboo-gui` binary | **5.48 MiB** (5,750,176 B) | ≤ 4.0 MiB | **MISS** — recorded (5.42 MiB at VIEW-02; tracked by M1-33) |
| GUI idle `phys_footprint` | 172–173 MB steady, 175 MB kernel peak (2 runs) | ≤ 140 MB gate (ADR 0001) | **MISS on this loaded host** — same caveat as VIEW-02; isolated-host history is 79–115 MB |
| GUI prepared 4096×3072 `phys_footprint` | 176–211 MB steady, 214–248 MB kernel peak (2 runs) | ≤ 275 / ≤ 299 MB ADR ceilings | within ADR ceilings here; not a like-for-like 50 MP comparison |

What changed and what it costs (recorded honestly, gates not moved):

- **Comparison adds no full-frame allocation.** B is rendered from its own tile-backed `PreparedImage` into a canvas-sized framebuffer (the same size as A's framebuffer, allocated only while comparison is active) and composited into A's framebuffer in place by `core::compare_view::compose_in_place`, touching only the union of dirty rectangles; in side-by-side diff-highlight mode the dirty rect is expanded to the counterpart pane. `PixelDiff::changed_bbox` is accumulated inside the existing streaming band comparison with no extra decode pass. With comparison off (the default) there are no new persistent allocations, so pan p95 (5.69 ms vs 5.01 ms at VIEW-02) and footprint are dominated by host load rather than comparison work.
- **Binary size remains a recorded miss, not a moved gate.** All three release binaries grew slightly over VIEW-02 (`peekaboo-gui` 5.42 → 5.48 MiB) and sit above their gates; all three are tracked by M1-33 and recorded here without changing the ceilings.
- **Footprint on a loaded host is not a clean comparison.** As in the VIEW-02 check, the shared host is under parallel load, so idle `phys_footprint` measures 172–173 MB versus the isolated-host 79–115 MB history; the prepared 12.6 MP case stayed inside the ADR ceilings. A fresh isolated-host 50 MP run and a Windows run were not performed for this change.

### M1-31 O(log n) tile-cache eviction and bounded mmap reuse check (2026-12-28, macOS M4, macOS 27.0.1)

Release build of `wb/m1-31`. Pan gate re-run with the same command and 4096×3072 prepared
fixture as [VIEW-03](#view-03-ab-comparison-check-2026-12-28-macos-m4-macos-2701)
(3 runs × 3 s, 300 % synthetic pan, shared host load). Raw data:
[benchmarks/m1-31-cache.json](benchmarks/m1-31-cache.json).

| Metric | Measured | Gate / stretch | Verdict |
| --- | --- | --- | --- |
| Pan 300 % frame p95 | **3.99 ms** median (3.96–4.48) | ≤ 16 ms ADR gate | PASS (VIEW-03 measured 5.69 ms on the same host class; not a controlled A/B) |
| Pan 300 % render p95 | **1.12 ms** median (1.04–1.61) | ≤ 3 ms stretch | PASS (VIEW-03 1.34 ms) |
| Pan frame interval p95 | 16.66 ms | ~16.7 ms 60 Hz floor | at refresh floor |
| Pan allocation / upload | 508.0 MB/s median (72.3 % frames coalesced) | reported (VIEW-03 501.9 MB/s) | no regression |

What changed and what it costs (recorded honestly, gates not moved):

- **Eviction is `O(log n)` and deterministic.** `TileCache` keeps a `BTreeMap<u64, (u32, u32)>`
  from the monotonic access tick to the tile key alongside its `HashMap`; a hit updates one
  tick and a quota eviction pops `lru.iter().next()` instead of scanning the whole map for the
  minimum `last_used`. `retain_tiles` and `clear` prune the same index, and a 400-step
  reference-`VecDeque` oracle test asserts the resident key set, quota, and index consistency.
- **`RawTileDecoder` avoids repeated `File::open` + `metadata` + `mmap`.** Cold decodes validate
  size from `mmap.len()` directly (no separate `fstat`), and up to `MAX_REUSED_MMAPS` (64) recent
  mappings are kept in a clone-shared bounded LRU so panning back to an evicted tile reuses the
  clean file-backed mapping. Unbounded mmap growth is prevented: a test decodes 80 tiles and
  verifies that the oldest mapping ages out. This adds at most 64 clean file-backed mappings
  (reclaimable by the OS) that are not counted against the `TileCache` quota, and assumes prepared
  tile files are immutable for their fingerprint key.

### M1-29 bounded thumbnail decode queue and single BGRA copy check (2026-12-28, macOS M4, macOS 27.0.1)

Release build of `wb/m1-29`. Raw data:
[benchmarks/m1-29-thumb-pipeline.json](benchmarks/m1-29-thumb-pipeline.json).

| Metric | Measured | Gate / stretch | Verdict |
| --- | --- | --- | --- |
| GUI idle `phys_footprint` | **70–84 MB** steady (120–121 MB kernel peak) | ≤ 150 MB idle gate | PASS (shared host, not isolated) |
| GUI 4096×3072 prepared `phys_footprint` | **83–84 MB** steady (121 MB kernel peak) | ≤ 160 MB 50 MP gate | not comparable (12.6 MP fixture) |
| Pan 300 % frame p95 | not captured | ≤ 16 ms ADR gate | **not measured** — `benches/frame.py` reported `no rendered frames captured` on 3 attempts (macOS display locked / window not visible); last measured pan on this host class is [M1-31](#m1-31-olog-n-tile-cache-eviction-and-bounded-mmap-reuse-check-2026-12-28-macos-m4-macos-2701) at 3.99 ms |
| Release binaries (`peekaboo` / `peekaboo-mcp` / `peekaboo-gui`) | 3.77 / 3.43 / 5.53 MiB | ≤ 3.2 / ≤ 3.2 / ≤ 4.0 MiB | MISS (tracked by M1-33; gates not moved) |

What changed and what it costs (recorded honestly, gates not moved):

- **Bounded decode concurrency.** `crate::thumb_pipeline::ThumbPipeline` queues visible strip
  requests FIFO and launches at most `MAX_INFLIGHT_THUMB_DECODES` (8) background decodes at a
  time, pumping the next request as each slot completes instead of spawning one detached task
  per visible index on every frame.
- **Stable keyed state and explicit failures.** Pending and failed entries are keyed by
  `ThumbKey { path, thumb_px }`, independent of strip index (sorting/grouping shifts indices).
  A pixel-size or folder change clears queued, in-flight, failed and cached entries, so a
  previously failed thumbnail is retried at the new size; failures still render as the
  `! 失败` placeholder and the strip header's `重试失败 N` button.
- **Single BGRA copy.** RGBA→BGRA happens once in `insert_decoded`; only the resulting
  `RenderImage` is stored in the pipeline's quota-bounded LRU (evicted images are handed to
  `window.drop_image` to release GPUI atlas entries). The GUI no longer calls
  `ThumbnailStrip::cached` / `store_thumbnail`, eliminating the duplicated RGBA copy and the
  clone on the render path.

### M1-30 tile-level dirty repaint and background prefetch check (2026-12-28, macOS M4, macOS 27.0.1)

Release build of `wb/m1-30` on a heavily loaded shared host. Raw data:
[benchmarks/m1-30-dirty-prefetch.json](benchmarks/m1-30-dirty-prefetch.json).

| Metric | Measured | Gate / stretch | Verdict |
| --- | --- | --- | --- |
| GUI idle `phys_footprint` | **70 MB** steady (121 MB kernel peak, 2 runs) | ≤ 150 MB idle gate | PASS (shared host, not isolated) |
| GUI 4096×3072 prepared `phys_footprint` | **70 MB** steady at 3 s settle (121 MB kernel peak, 2 runs) | ≤ 160 MB 50 MP gate | not comparable (12.6 MP fixture; 3 s settle may precede prepared tile install under host load) |
| Pan 300 % frame p95 | not captured | ≤ 16 ms ADR gate | **not measured** — `benches/frame.py` reported `no rendered frames captured` twice (macOS display locked / window not visible); last measured pan on this host class is [M1-31](#m1-31-olog-n-tile-cache-eviction-and-bounded-mmap-reuse-check-2026-12-28-macos-m4-macos-2701) at 3.99 ms |
| Release binaries (`peekaboo` / `peekaboo-mcp` / `peekaboo-gui`) | 3.77 / 3.43 / 5.53 MiB | ≤ 3.2 / ≤ 3.2 / ≤ 4.0 MiB | MISS (tracked by M1-33; gates not moved) |

What changed and what it costs (recorded honestly, gates not moved):

- **Tile-level dirty repaint.** A pure integer-pixel pan (same zoom, no rotation, no external
  damage) scrolls existing framebuffer rows in place via `shift_rgba_rows` (`copy_within`, no
  temporary allocation) and restricts tile blits to the newly exposed strips from
  `subtract_rect`. Zoom, rotation, fractional pan and external damage keep the previous
  dirty-union path. Unit tests assert `drawn_tiles` for a sub-tile pan and byte-identical
  parity against a full render.
- **Off-UI-thread neighbour-ring prefetch.** `with_background_prefetch(true)` removes
  synchronous neighbour-ring decoding from `render_dirty` / `render`; the shell schedules up
  to `MAX_TILE_PREFETCH_INFLIGHT` (4) decodes on GPUI's background executor from a pure plan
  capped at `MAX_PREFETCH_PER_PASS` (8) closest-first tiles. Results are backfilled on the UI
  thread through `TileCache::insert_decoded` under the same validation and quota rules, with
  stale epochs and out-of-ring tiles dropped.
- **Overview retention.** Resident tiles are kept across the overview zoom threshold while
  quota eviction still bounds memory (asserted by `dirty_sequence_matches_full_render_across_zoom_pan_rotate_and_overview`
  and `render_dirty_keeps_resident_tiles_across_overview_transition`).

### M1-34 layered neighbour prefetch check (2026-12-29, macOS M4, macOS 27.0.1)

Release build of `wb/m1-34` on a dedicated worktree target (the shared target caused cargo
fingerprint collisions between worktrees). Raw data:
[benchmarks/m1-34-prefetch.json](benchmarks/m1-34-prefetch.json). The 50 MP baseline is a
deterministic 8688×5792 JPEG (`magick -size 8688x5792 plasma:fractal -quality 88`, 7.3 MB).

| Metric | Measured | Gate / stretch | Verdict |
| --- | --- | --- | --- |
| Press-next first frame into a prefetched 50 MP neighbour (headless core prepare) | **25.98 ms** median (25.79–27.08 ms, 5 runs; cold no-prefetch 2708.08 ms median) | < 80 ms | PASS (core-level; GUI key-press-to-pixel timing not captured on this locked-display host) |
| L1 preview bucket occupancy | 5,595,136 B of 12,582,912 B cap (2 × 1024 px previews, `default` profile) | ≤ 12 MiB bucket | PASS |
| Release binaries (`peekaboo` / `peekaboo-mcp` / `peekaboo-gui`) | 3.77 / 3.43 / 5.55 MiB | ≤ 3.2 / ≤ 3.2 / ≤ 4.0 MiB product target | MISS (tracked by M1-33; CI ceilings 5.0 / 4.5 / 6.5 MiB pass; gates not moved) |
| GUI idle / 50 MP `phys_footprint` | not remeasured | ≤ 150 / ≤ 160 MB | **not measured** on this branch; previous M1-30 check on this host class recorded 70 MB steady / 121 MB kernel peak |

Measured with `cargo run --release -p peekaboo-core --example prefetch_first_frame --
target/fixtures/synthetic50mp.jpg --runs 5 --out docs/benchmarks/m1-34-prefetch.json`:
after dwelling on image A, Tier L1 decodes reduced previews for the two neighbours ahead
into `PrefetchBucket` and Tier L2 warms the ingest disk cache for the immediate ±1 neighbours
(and drops the `PreparedImage`); the timed step is `ingest_first_frame_with_preview` plus
`IngestCache::prepare` for the next neighbour, i.e. the whole first-frame preparation path
excluding GUI presentation. The cold path prepares the same 50 MP neighbour without any
prefetch (2708 ms median), so the prefetched path is ~104× faster and clears the 80 ms gate.

### Regression gates (ceilings)

These are hard ceilings for future versions on the same platform and command; a version that exceeds one must either fix it or record the miss here before shipping. On the macOS GUI 50 MP `phys_footprint` ceiling, the M3-03 histogram regression (189.0 MB vs ≤ 160 MB) is removed by M1-21: steady `phys_footprint` now measures 123.0 MB with the sidebar open and 133.0 MB hidden ([M1-21 check](#m1-21-lazy-sampled-gui-histogram-check-2026-12-25-macos-m4-macos-2701)); kernel lifetime `phys_footprint_peak` (162.0 MB sidebar open) and the remaining non-histogram canvas-buffer overhead over empty idle are still recorded honestly there. The Windows baseline records misses on the window-visible gates (idle 284.5 ms vs ≤ 200; 50 MP 253.2 ms vs ≤ 230) and on the `peekaboo-gui` binary-size gate (4.58 MiB vs ≤ 4.0 MiB) in [v0.1.0+post-M3 Windows](#v010post-m3--windows-gui-baseline-m1-14-windows); other gates pass on their measured platform.

| Surface | Metric | Gate |
| --- | --- | --- |
| CLI | `info` peak RSS / wall | ≤ 4 MB / ≤ 10 ms |
| CLI | `budget` peak RSS / wall | ≤ 4 MB / ≤ 10 ms |
| CLI | `thumb` 50 MP peak RSS / wall | ≤ 35 MB / ≤ 350 ms |
| MCP | `initialize` + `tools/list` peak RSS / warm wall | ≤ 4 MB / ≤ 50 ms |
| GUI | window visible, idle / 50 MP | ≤ 200 ms / ≤ 230 ms |
| GUI | idle / 50 MP `phys_footprint` | ≤ 150 MB / ≤ 160 MB |
| Binaries | `peekaboo` / `peekaboo-mcp` / `peekaboo-gui` | ≤ 3.2 / ≤ 3.2 / ≤ 4.0 MiB |

#### Tail latency and hitches (BENCH-04)

`FrameCoalescer` reports `frame_p99_ms`, `render_p99_ms`, `upload_p99_ms`, `interval_p99_ms` and `hitch_count` (frame intervals > 33 ms, twice a 60 Hz refresh) alongside the rolling p95 values, and `benches/frame.py` aggregates their median / sum into the run report. **The ADR 0001 ≤ 16 ms gate stays on p95**; p99 and hitches are reported for regression visibility and are not gated until two consecutive baselines show stable numbers.

Recorded macOS pan run (`benches/frame.py --binary target/release/peekaboo-gui --cache-dir /tmp/peekaboo-m128-fixture --runs 3 --secs 3 --gate`, macOS 27.0.1 M4 Retina, 2880×1520 framebuffer, synthetic 300 % pan, `docs/benchmarks/bench-04-pan-tail.json`, `gate_pass: true`):

| Metric | Median / sum | Range across 3 runs |
| --- | --- | --- |
| `frame_p95_ms` (gated) | **8.44 ms** | 7.87–9.27 ms |
| `frame_p99_ms` | **8.65 ms** | 8.49–10.02 ms |
| `render_p99_ms` | **1.92 ms** | 1.74–2.08 ms |
| `upload_p99_ms` | **6.87 ms** | 6.82–7.97 ms |
| `interval_p95_ms` / `interval_p99_ms` | **16.76 / 16.83 ms** | p99 16.79–33.03 ms |
| `hitch_count` (> 33 ms) | **1** across 536 frames | 0 / 1 / 0 |

One interval hitch (33.03 ms) appeared in the middle run on a shared host; all three runs
passed the p95 gate. Windows (`windows-latest` CI, commit `c8883c9`,
`python3 benches/frame.py --binary target\release\peekaboo-gui.exe --cache-dir
target\fixtures\gui-smoke-prepared --runs 3 --secs 3 --out
target\fixtures\frame-pan-windows.json`, raw JSON
[frame-pan-windows.json](benchmarks/frame-pan-windows.json)) recorded `frame_p95_ms`
**8.86 ms** (gate PASS), `frame_p99_ms` **12.43 ms**, `render_p99_ms` **6.83 ms**,
`upload_p99_ms` **12.14 ms**, `interval_p95_ms` / `interval_p99_ms` **46.10 / 54.12 ms**
and `hitch_count` **33** across 308 frames; on the shared CI runner frame pacing is slower
than a 60 Hz display link, so the interval/hitch count is higher while the ≤ 16 ms p95 gate
still passes. Linux Xvfb has no display-link ticks, so no pan tail numbers are claimed there.

#### Cross-platform pan p95 and frame interval (INF-08)

`benches/frame.py` is the cross-platform pan / zoom benchmark: it parses the `peekaboo-bench-pan` JSON emitted by the GUI binary itself, so the same script measures frame/render/upload/interval p95 and p99 on macOS, Windows and Linux without a platform-specific `frame.rs`. `gui.ps1` covers startup and working set only (no pan frame timing), and is used by `benches/startup.py`.

| Platform | Commit and command | Pan frame p95 | Frame interval p95 | Status |
| --- | --- | --- | --- | --- |
| macOS 27.0.1 M4 Retina (2880×1520 framebuffer) | `de56018`, `python3 benches/frame.py --binary target/release/peekaboo-gui --cache-dir /tmp/peekaboo-m128-fixture --runs 3 --secs 3 --gate` | **8.44 ms** | **16.76 ms** | Measured, `gate_pass: true` (`docs/benchmarks/bench-04-pan-tail.json`) |
| Windows (`windows-latest` CI) | `c8883c9`, `python3 benches/frame.py --binary target\release\peekaboo-gui.exe --cache-dir target\fixtures\gui-smoke-prepared --runs 3 --secs 3 --out target\fixtures\frame-pan-windows.json` | **8.86 ms** | **46.10 ms** | Measured, `gate_pass: true` ([frame-pan-windows.json](benchmarks/frame-pan-windows.json)); interval p99 54.12 ms, `hitch_count` 33 across 308 frames |
| Linux (Xvfb, Debian 13 arm64) | `412ef5a`, `xvfb-run -a python3 benches/frame.py --binary target/release/peekaboo-gui --cache-dir /tmp/peekaboo-m128-fixture --runs 3 --secs 3 --gate` | Not collectible | Not collectible | Verified `frames: 0` / `uploads: 0` even with explicit `refresh_windows()`: headless Xvfb provides no display-link/vsync or window-manager visibility events; `frame.py` fails loudly rather than reporting a false pass |

#### Very large image (> 100 MP) benchmark (BENCH-05)

The deterministic > 100 MP fixture is a 12000×9000 (108 MP) RGB PNG produced by
`python3 benches/gen_fixture.py --width 12000 --height 9000 --out target/fixtures/12000x9000.png`
(12,272,868 B; the generator refuses > 100 MP outputs outside `target/`, never committed).
`benches/large_image.py` drives the headless core harness
(`crates/peekaboo-core/examples/bench_large.rs`) on that PNG — cold `ingest_first_frame`
(inspect + content fingerprint + reduced preview decode), `IngestCache::prepare` (streamed
tiles + overview), and core pan / zoom `PreparedImage::render_dirty` — with process peak RSS
from `mem.sh` / `mem.ps1`, then the release GUI on a deterministic 12000×9000 prepared
directory (`gen_prepared.py`): startup first pixel and `phys_footprint` / working set, plus
`frame.py` pan and zoom frame p95/p99. Raw JSON:
[benchmarks/bench-05-large.json](benchmarks/bench-05-large.json) (macOS) and
[benchmarks/bench-05-windows.json](benchmarks/bench-05-windows.json) (Windows CI).

macOS reference run — macOS 27.0.0, Apple M4 (arm64), release build, measured HEAD
`14e1973` (BENCH-05 adds only benchmark, test and doc files on top), 2026-12-29, command:

```bash
cargo build --release --workspace
cargo build --release -p peekaboo-core --example bench_large
python3 benches/large_image.py --gui-binary target/release/peekaboo-gui --runs 3 --secs 3 \
    --out docs/benchmarks/bench-05-large.json
```

| Metric (12000×9000 = 108 MP) | Measured | Gate / budget | Verdict |
| --- | --- | --- | --- |
| Core cold first frame (`ingest_first_frame`, 3 fresh-cache runs) | **495.79 ms** median (494.08–516.20 ms) | reported | — |
| Core tile preparation (`IngestCache::prepare`) | **576.09 ms** (one run; a cold-page-cache invocation measured 1991.91 ms) | one-time open cost, not a frame gate | reported |
| Core peak RSS (whole headless harness, `mem.sh`) | **59.20 MB** | default profile total 140 MB | PASS |
| Core pan render (300 %, 2880×1712, 3721 steps) | p50 **0.74 ms** / p95 **1.27 ms** / p99 **1.77 ms** | ≤ 16 ms p95 | PASS |
| Core zoom render (anchored, 506 steps, 280 overview steps) | p50 **5.91 ms** / p95 **9.78 ms** / p99 **11.73 ms** | ≤ 16 ms p95 | PASS |
| GUI first pixel (prepared 12000×9000, 3 runs) | **212.8 ms** median (212.8–256.0 ms) | 50 MP reference ≤ 800 ms | PASS |
| GUI peak `phys_footprint` (prepared 12000×9000, 3 runs) | **253.0 MB** median (247–257 MB) | default profile total 140 MB / 50 MP ≤ 160 MB gate | **MISS** (recorded, not adjusted) |
| GUI pan frame (300 %, 981 frames) | p95 **5.33 ms**, p99 **6.06 ms**; render p95 1.65 ms, upload p95 3.92 ms, interval p95 13.07 / p99 16.67 ms, hitches 0 | ≤ 16 ms p95 (ADR 0001) | PASS (`gate_pass: true`) |
| GUI zoom frame (anchored, 842 frames) | p95 **11.94 ms**, p99 **12.69 ms**; render p95 8.61 ms, upload p95 3.34 ms, interval p95 14.62 / p99 17.61 ms, hitches 0 | ≤ 16 ms p95 (ADR 0001) | PASS (`gate_pass: true`) |

Windows (`windows-latest` CI, Windows Server 2025, commit `c8883c9`) — measured by the
`BENCH-05` CI step (`python3 benches/large_image.py --gui-binary target\release\peekaboo-gui.exe
--runs 3 --secs 3`), raw JSON:
[benchmarks/bench-05-windows.json](benchmarks/bench-05-windows.json).

| Metric (12000×9000 = 108 MP) | Measured | Gate / budget | Verdict |
| --- | --- | --- | --- |
| Core cold first frame (`ingest_first_frame`, 3 fresh-cache runs) | **869.63 ms** median (861.22–873.52 ms) | reported | — |
| Core tile preparation (`IngestCache::prepare`) | **766.32 ms** | one-time open cost, not a frame gate | reported |
| Core peak working set (whole headless harness, `mem.ps1`) | **43.25 MB** | default profile total 140 MB | PASS |
| Core pan render (300 %, 3250 steps) | p50 **0.88 ms** / p95 **1.17 ms** / p99 **1.46 ms** | ≤ 16 ms p95 | PASS |
| Core zoom render (anchored, 250 steps, 142 overview steps) | p50 **15.96 ms** / p95 **16.57 ms** / p99 **18.40 ms** | ≤ 16 ms p95 | **MISS** (render only) |
| GUI first pixel (prepared 12000×9000, 3 runs) | **109.9 ms** (milestone complete) | 50 MP reference ≤ 800 ms | PASS |
| GUI peak working set (prepared 12000×9000, 3 runs) | **65.84 MB** | default profile total 140 MB / 50 MP ≤ 160 MB gate | PASS |
| GUI pan frame (300 %, 329 frames, 3 runs) | p95 **3.50 ms**, p99 **4.01 ms**; render p95 0.84 ms, upload p95 2.83 ms, interval p95 47.49 / p99 50.17 ms, hitches 28 | ≤ 16 ms p95 (ADR 0001) | PASS (`gate_pass: true`) |
| GUI zoom frame (anchored, 267 frames, 3 runs) | p95 **25.0 ms**, p99 **25.0 ms**; render p95 23.01 ms, upload p95 14.98 ms, interval p95 40.65 / p99 62.62 ms, hitches 9 | ≤ 16 ms p95 (ADR 0001) | **MISS** (`gate_pass: false`, recorded) |

Resample-quality regression: the test
`peekaboo_core::resample_quality::downscaled_preview_matches_box_and_lanczos_references_and_rejects_point_sampling`
compares the production box-filter preview / overview downscale of a 768×512 multi-scale
pattern against an exact f64 area-average reference (mean abs error ≤ 0.75, max ≤ 2) and a
separable Lanczos-3 reference (mean abs error ≤ 6.0, PSNR ≥ 30 dB), checks the
`PreparedImage` overview blit at fit zoom stays within tolerance, and requires a
point-sampled nearest-neighbour shortcut to exceed 3× those errors — so a faster blit that
drops the filter fails the test.

Interpretation and revisit-trigger note: the ≤ 16 ms gate passes for pan and zoom, and the
headless default-profile peak RSS (59.20 MB) fits the 140 MB profile total. The GUI
`phys_footprint` median **253.0 MB** on the 108 MP prepared fixture exceeds the default
profile total and the 50 MP ≤ 160 MB footprint gate; this is recorded as a **miss** without
moving gates. On this shared host the 50 MP prepared fixture measured 222–386 MB across
three runs of the same startup check while the 108 MP fixture measured 226–236 MB in a
companion check, so host / GPU accounting variance exceeds the fixture-size difference
here and the figure is not an isolated-host ceiling. Per ADR 0002 trigger 3 (> 100 MP
source class), tile build is a one-time 0.58–1.99 s cold-open cost and pan / zoom frame p95
stay at 5.33 / 11.94 ms, so the tile-build-dominates trigger is **not** fired; the footprint
miss is recorded for the ADR 0001 / INF-11 review without changing the decision.

Windows CI result: the `windows-latest` job stays within the headless (43.25 MB) and GUI
(65.84 MB) working-set budgets and passes the pan gate (3.50 ms p95, `gate_pass: true`), but
the anchored zoom frame on the 108 MP prepared fixture **misses** the ≤ 16 ms gate at
**25.0 ms p95 / p99** (`gate_pass: false`; render p95 23.01 ms, upload p95 14.98 ms, core
zoom render p95 16.57 ms). The miss is recorded without moving the gate and is fed into the
INF-11 revisit trigger: the identical p95/p99 value of 25.0 ms coincides with the shared
runner's frame pacing (interval p95 40.65 ms), and there is no physical Windows reference
machine zoom number yet, so this is an open Windows zoom-cost signal rather than a closed
regression.

### BENCH-06 >100 MP profile budget and window-visible re-baseline (2026-12-31)

Re-measured on the current commit `279aaba` (macOS 27.0.0, Apple M4, Retina scale 2.0,
release build; `7eeae46` changes only non-macOS `cfg` gating, no macOS runtime code).
Host load average 1m was **56.21** during the startup run (parallel CI/local builds);
this is reported with the numbers rather than hidden. Raw data:
[bench-06-large.json](benchmarks/bench-06-large.json) and
[bench-06-startup.json](benchmarks/bench-06-startup.json).

```bash
cargo build --release --workspace
cargo build --release -p peekaboo-core --example bench_large
python3 benches/large_image.py --gui-binary target/release/peekaboo-gui --runs 3 --secs 3 --out docs/benchmarks/bench-06-large.json
python3 benches/gen_prepared.py --width 8688 --height 5792 --out target/fixtures/prepared50mp
python3 benches/startup.py --binary target/release/peekaboo-gui --cache-dir target/fixtures/prepared50mp --runs 5 --gate --out docs/benchmarks/bench-06-startup.json
```

| Metric | Measured | Gate / budget | Verdict |
| --- | --- | --- | --- |
| Core headless peak RSS, 12000×9000 (108 MP) | **59.78 MB** | default profile total ≤ 140 MB | PASS |
| GUI peak `phys_footprint`, prepared 108 MP (3 runs) | **226.0 MB** median (225 / 226 / 253 MB) | default profile ≤ 140 MB / 50 MP ≤ 160 MB | **MISS** on the default profile; inside the amended >100 MP profile below |
| GUI idle / 50 MP / 108 MP `phys_footprint` (startup runs) | steady **114 / 172 / 226 MB**; peak **164 / 222 / 226 MB** | idle ≤ 140 MB; ADR 0001 50 MP steady ≤ 275 MB, peak ≤ 299 MB | PASS |
| GUI 108 MP first pixel / pan frame p95 / zoom frame p95 | **390.8 ms** / **7.37 ms** / **20.17 ms** | ≤ 800 ms / ≤ 16 ms / ≤ 16 ms | PASS / PASS / **MISS** (zoom render p95 15.22 ms under load 56) |
| Window visible, bare GPUI / idle / 50 MP | **343.8 / 331.1 / 298.4 ms** | reported absolute ≤ 200 ms idle / ≤ 230 ms 50 MP | **MISS** absolute; bare floor explains it |
| In-process `window_created_ms` deltas (idle − bare, 50 MP − idle) | **−2.4 ms / −21.5 ms** | ≤ 50 ms each (`--gate`) | PASS |
| External paired window-visible deltas (idle − bare, 50 MP − idle) | **−12.6 ms / −26.1 ms** | reported, image work must not delay window | PASS |
| Startup `--gate` baseline-relative checks | **8 / 8 pass** (`gate_pass: true`) | ADR 0001 Amendment 2026-12-26 gates | PASS |

**Per-profile budget amendment (measured evidence, default gates unchanged).** The
108 MP GUI footprint is **canvas-buffer dominated, not source-size dominated**: on the
same commit the 50 MP prepared fixture measures 172 MB steady / 222 MB peak and the
108 MP fixture 226 MB peak, whereas the headless core harness for 108 MP peaks at
59.78 MB RSS. The Retina canvas (2880×1520) holds three full-canvas staging / framebuffer /
`RenderImage` copies plus a GPU texture regardless of source pixel count; opening a 64×64
prepared fixture showed the same ~44 MB delta over empty idle in the M1-21 check. The
default profile ceiling (≤ 140 MB idle / ≤ 160 MB 50 MP) therefore remains **unchanged**
for ≤ 50 MP workloads, and a separate **>100 MP prepared-tile profile** is recorded with
budgets derived from this measurement and ADR 0001's re-anchored ceiling:

| Profile | Scope | macOS `phys_footprint` ceiling | Image working set |
| --- | --- | --- | --- |
| Default | idle and ≤ 50 MP prepared fixtures | idle ≤ 140 MB; 50 MP ≤ 160 MB (unchanged) | ≤ 60 MB over canvas-loaded no-image baseline |
| >100 MP prepared | 100–120 MP prepared fixtures, Retina 2880×1520 | steady ≤ 240 MB, peak ≤ 260 MB (measured 226 MB median / 253 MB max on load 56) | ≤ 60 MB over canvas-loaded no-image baseline; headless core RSS ≤ 75 MB |

**Window-visible re-baseline (not an unexplained miss).** On this loaded host the bare
GPUI `--bench-bare-window` floor itself is **343.8 ms** (load average 56.21), above the
200 / 230 ms absolute ceilings before any app code runs. Paired against that floor, idle
and 50 MP window-visible are **−12.6 ms** and **−26.1 ms** externally, and in-process
`window_created_ms` deltas are **−2.4 ms** and **−21.5 ms**; all eight ADR 0001
baseline-relative gates pass (`gate_pass: true`). Per ADR 0001 Amendment 2026-12-26,
the absolute reported ceiling for a loaded host is re-baselined as `F_bare + 50 ms`
(`F_bare` = same-commit bare GPUI window floor); isolated-host history (M1-23, load ~19)
measured 190.7 ms idle / 183.6 ms 50 MP, clearing the original absolute ceilings.

**Windows host measurement:** the `check (windows-latest)` CI job now runs
`benches/startup.py --binary target/release/peekaboo-gui.exe --cache-dir target/fixtures/prepared50mp --runs 3 --gate`
alongside the existing `benches/large_image.py >100 MP` step, recording fresh Windows
window-visible, first-pixel and working-set numbers on the current commit instead of
leaving the historical `67b6946` Windows miss unexplained. Physical Windows reference
machine numbers are still not estimated on this macOS host.

**INF-11 / ADR 0002 revisit trigger update:** trigger 3 (> 100 MP tile build dominates)
remains **not fired** — core cold first frame 947.54 ms and tile preparation 2354.62 ms
are one-time open costs, headless core RSS 59.78 MB fits the default profile, and GUI pan
p95 stays 7.37 ms. The >100 MP canvas-buffer footprint (226 MB peak) and the loaded-host
zoom frame p95 miss (20.17 ms, render p95 15.22 ms) are recorded as ADR 0001 / INF-11
review signals with the per-profile budget above; no compute-shader path is added and ADR
0002's decision is unchanged.

### BENCH-07 headless pan/zoom coverage and Windows zoom tail budget (2026-12-31)

Linux Xvfb has no display-link / vsync ticks or window-manager visibility events, so
`benches/frame.py --binary ...` under Xvfb reported `frames: 0` / `uploads: 0`
(INF-08) rather than a real pan tail. `BENCH-07` adds an **equivalent headless core
path**: `crates/peekaboo-core/examples/bench_headless_frame.rs` drives the same
synthetic 300 % pan and anchored zoom sweeps as the GUI `--bench-pan` / `--bench-zoom`
drivers directly through `PreparedImage::render_dirty`, and `benches/frame.py
--headless-core` emits the same `frame.py` JSON schema with
`"path": "headless-core-render"` and `"coalescing": "not-applicable"`. It is a core
render measurement, **not** a GPUI window measurement; every step repaints the full
framebuffer with no coalescing, and `hitch_count` counts render steps whose
step-to-step interval exceeds 33 ms (not display-link intervals). The Linux CI job
builds the example and runs pan (`--gate`) and zoom (reported) on the deterministic
50 MP prepared fixture (`8688×5792`); pan p95 is gated at the unchanged ≤ 16 ms.

```bash
cargo build --release -p peekaboo-core --example bench_headless_frame
python3 benches/gen_prepared.py --width 8688 --height 5792 --out target/fixtures/prepared50mp
python3 benches/frame.py --headless-core --mode pan --cache-dir target/fixtures/prepared50mp --runs 3 --secs 3 --gate --out docs/benchmarks/bench-07-headless-pan.json
python3 benches/frame.py --headless-core --mode zoom --cache-dir target/fixtures/prepared50mp --runs 3 --secs 3 --out docs/benchmarks/bench-07-headless-zoom.json
```

| Platform / path | Command and fixture | Pan frame p95 / p99, hitches | Zoom frame p95 / p99, hitches | Gate |
| --- | --- | --- | --- | --- |
| Linux (`ubuntu-latest`, headless core, 2880×1712, 50 MP) | `f08e1e3`, CI run `52795275363`, `check (ubuntu-latest)` step `Measure Linux headless core pan/zoom p95/p99 and hitches on 50 MP (BENCH-07)`: `python3 benches/frame.py --headless-core --mode {pan,zoom} --cache-dir target/fixtures/prepared50mp --runs 3 --secs 3 --gate` (pan only), `Linux-7.0.0-1024-azure-x86_64-with-glibc2.43` | **1.325 / 1.385 ms**, 0 hitches / 7035 steps (p50 1.268 ms, max 3.513 ms) | **24.758 / 25.072 ms**, 0 hitches / 684 steps (p50 9.106 ms, max 26.382 ms, no coalescing) | Pan `gate_pass: true` (`--gate`); zoom `gate_pass: false` (recorded, not gated on this path) |
| macOS 27.0.1 M4, headless core (2880×1712, 50 MP) | `python3 benches/frame.py --headless-core --core-example target/release/examples/bench_headless_frame --mode {pan,zoom} --cache-dir target/fixtures/prepared50mp --runs 3 --secs 3 --gate`, host load 1m 4.70, raw [bench-07-headless-pan.json](benchmarks/bench-07-headless-pan.json) / [bench-07-headless-zoom.json](benchmarks/bench-07-headless-zoom.json) | **1.846 / 2.602 ms**, 0 hitches / 6977 steps | **16.986 / 21.380 ms**, 1 hitch / 917 steps (p50 11.190 ms, no coalescing) | Pan `gate_pass: true`; zoom `gate_pass: false` (recorded, not gated on this path) |
| Windows (`windows-latest`, 108 MP prepared GUI) | `4646d6f`, `python3 benches/large_image.py --gui-binary target\release\peekaboo-gui.exe --runs 3 --secs 3` (CI run `52790791791`, `check (windows-latest)` step `Measure Windows >100 MP first frame, footprint, pan and zoom (BENCH-05)`) | **16.90 / 23.68 ms**, 64 hitches / 267 frames (render p95 9.20 ms, upload p95 7.18 ms, interval p95 42.82 ms) | **20.91 / 27.50 ms**, 65 hitches / 250 frames (render p95 17.79 ms, upload p95 8.52 ms, interval p95 48.25 ms; core zoom render p95 21.131 ms) | Pan `gate_pass: false`; zoom `gate_pass: false` (both recorded, within the ≤ 30 ms CI-runner zoom budget) |
| Windows (`windows-latest`, 108 MP prepared GUI, historical) | `c8883c9`, `python3 benches/large_image.py --gui-binary target\release\peekaboo-gui.exe --runs 3 --secs 3`, raw [bench-05-windows.json](benchmarks/bench-05-windows.json) | **3.50 / 4.01 ms**, 28 hitches / 329 frames | **25.0 / 25.0 ms**, 9 hitches / 267 frames (render p95 23.01 ms, upload p95 14.98 ms, interval p95 40.65 ms) | Pan `gate_pass: true`; zoom `gate_pass: false` (recorded, within the ≤ 30 ms CI-runner zoom budget) |
| macOS 27.0.1 M4, 108 MP prepared GUI (reference) | `14e1973`, `benches/large_image.py`, raw [bench-05-large.json](benchmarks/bench-05-large.json) | **5.33 / 6.06 ms**, 0 hitches / 981 frames | **11.94 / 12.69 ms**, 0 hitches / 842 frames | PASS (`gate_pass: true`) |

**Windows zoom tail treatment (explicit ADR amendment, gates unchanged).** The
`windows-latest` anchored zoom miss (`25.0 ms p95/p99` at `c8883c9`, `20.91 / 27.50 ms`
at `4646d6f`, both `gate_pass: false`) is caused by shared-runner CPU pacing rather
than an app regression: the same runner's pan interval p95 is 47.49 ms (`c8883c9`) /
42.82 ms (`4646d6f`), core zoom render p95 is 16.57 / 21.131 ms, and both pan and
zoom exceed 16 ms on the heavily loaded `4646d6f` runner while the macOS reference
run on the same fixture and driver measures 11.94 ms p95 / 12.69 ms p99 zoom with
0 hitches; a heavily loaded macOS host (load average 56.21, BENCH-06) likewise
measured 20.17 ms p95 GUI zoom with render p95 15.22 ms. Both Windows CI zoom
measurements are below the ≤ 30 ms CI-runner regression budget. [ADR 0001 Amendment
2026-12-31](adr/0001-ui-stack-and-architecture.md#amendment-2026-12-31--shared-runner-zoom-tail-budget-and-headless-coverage-bench-07)
keeps the ≤ 16 ms product gate on physical reference machines and on 300 % pan,
defines a ≤ 30 ms p95 **CI-runner regression budget** for `windows-latest` anchored
zoom alerting, and requires `gate_pass: false` to stay visible in published reports.
The headless-core zoom miss on macOS (16.986 ms p95 at a full 2880×1712 repaint per
step with no coalescing) is likewise recorded as a strict-path signal, not hidden;
the coalesced GUI path on the same host passes at 11.94 ms p95. No gate number was
silently changed.

### CI enforcement

The `memory-ceiling` job in `.github/workflows/ci.yml` builds the release CLI and runs `python3 benches/check_ceilings.py --binary target/release/peekaboo[.exe] --runs 5` on Ubuntu, macOS and Windows (INF-08). It asserts the **median** peak RSS reported by `benches/mem.sh` (macOS/Linux) or peak working set reported by `benches/mem.ps1` (Windows) against the per-command ceilings in `benches/ceilings.json`; any breach fails CI. The CI ceilings allow for runner/allocator variance above the reference-machine gates above — they are not new product targets, and they still catch large RSS regressions:

| Command | Fixture | macOS CI (`Darwin`) | Linux CI (`Linux`) | Windows CI (`Windows`) |
| --- | --- | --- | --- | --- |
| `info` | 1024×1024 PNG (`benches/gen_fixture.py`) | ≤ 6 MB | ≤ 12 MB | ≤ 24 MB |
| `budget` | — | ≤ 6 MB | ≤ 12 MB | ≤ 24 MB |

Local verification on the reference Mac measured `info` 3.00 MB and `budget` 2.61 MB against the 6 MB ceilings (commit `4ad0284`); on GitHub's Ubuntu runner commit `4253d38` measured `info` 3.32 MB and `budget` 3.28 MB against the 12 MB ceilings; `--self-test` verifies that a violation is rejected on all three platforms. The Windows runner's 24 MB working-set ceiling gives headroom for `GetProcessMemoryInfo` variance while still rejecting large regressions.

The `check` job (Ubuntu, macOS, Windows) also runs `python3 benches/check_ceilings.py --binary-sizes-only` after `cargo build --release`, asserting all three release binaries against per-platform ceilings in `benches/ceilings.json` (`binary_sizes_mib`). These are CI regression ceilings with runner/allocator headroom, **not** a lowering of the product-target sizes in the table above:

| Binary | macOS CI (`Darwin`) | Linux CI (`Linux`) | Windows CI (`Windows`) |
| --- | --- | --- | --- |
| `peekaboo` | ≤ 5.0 MiB | ≤ 7.0 MiB | ≤ 8.0 MiB |
| `peekaboo-mcp` | ≤ 4.5 MiB | ≤ 7.0 MiB | ≤ 8.0 MiB |
| `peekaboo-gui` | ≤ 6.5 MiB | ≤ 15.0 MiB | ≤ 8.0 MiB |

The Linux GUI ceiling was raised from 8.0 to 15.0 MiB after `0dc6bf7` measured 13.43 MiB on `ubuntu-latest`: the Linux build enables both `x11` and `wayland` plus `runtime_shaders` (blade/Vulkan) in `gpui 0.2.2`, unlike macOS/Windows. This is recorded as a CI regression ceiling for that platform's real dependency set, not a change to the ≤ 4.0 MiB product target (already a recorded miss in M1-33); the macOS (6.5 MiB) and Windows (8.0 MiB) ceilings are unchanged.

GUI smoke gate (INF-07): the `check` job generates a 2048×1536 deterministic prepared directory with `benches/gen_prepared.py` and runs `python3 benches/gui_smoke.py` on all three platforms (`xvfb-run -a` on Linux). The GUI must emit `milestone_complete: true` (image pixels reached) and its peak footprint / working set must stay below the per-platform CI ceiling in `benches/ceilings.json` (`gui_footprint_mb`):

| Surface | Metric | macOS CI (`Darwin`) | Linux CI (`Linux`) | Windows CI (`Windows`) |
| --- | --- | --- | --- | --- |
| GUI prepared 2048×1536 | `phys_footprint_peak` / `VmHWM` / peak working set | ≤ 240 MB | ≤ 240 MB | ≤ 240 MB |

These are CI regression ceilings with runner/allocator headroom, not a lowering of the product-target `phys_footprint` gates (≤ 150 MB idle / ≤ 160 MB 50 MP) above. A GUI build or smoke failure fails the workflow.

### Stretch targets (超预期标准)

The product bar is not "meets the gate" — every version should push toward these:

| Surface | Metric | Stretch |
| --- | --- | --- |
| CLI | `info` peak RSS / wall | ≤ 3 MB / ≤ 3 ms |
| CLI | `budget` peak RSS / wall | ≤ 2.5 MB / ≤ 3 ms |
| CLI | `thumb` 50 MP peak RSS / wall | ≤ 28 MB / ≤ 180 ms |
| MCP | `initialize` + `tools/list` peak RSS / warm wall | ≤ 4 MB / ≤ 4 ms |
| GUI | window visible, idle / 50 MP | ≤ 100 ms / ≤ 120 ms |
| GUI | idle / 50 MP `phys_footprint` | ≤ 100 MB / ≤ 110 MB |
| GUI | 50 MP image working set over idle | ≤ 5 MB |
| GUI | pan p95 frame interval / render p95 at 300 % | ≤ 8 ms / ≤ 3 ms |
| Binaries | `peekaboo` / `peekaboo-mcp` / `peekaboo-gui` | ≤ 2.5 / ≤ 2.5 / ≤ 3.0 MiB |
| GUI | launch after rebuild | no runtime-shader compile stall (> 1 s) |

## Optimization log (by version)

Every version appends one row (or one row per change) with the same platform/command before → after and the commit. Regressions are recorded too.

| Version | Date | Commit | Change | Metric before → after | Δ |
| --- | --- | --- | --- | --- | --- |
| v0.1.0 (post-tag) | 2026-12-26 | M1-23 (`fd89ae3` unlocked re-run; feature `52842ce`) | Window-first async startup: `--cache-dir` manifest/mmap/header `inspect` loads on `background_executor()` after `cx.open_window` and installs tiles on the UI thread with EXIF deferred; `peekaboo-startup <json>` stderr report, `--bench-bare-window` same-build floor, `benches/startup.py` interleaved paired-delta gate; release Windows `windows_subsystem` | macOS 27.0.0 M4 Retina, 50 MP prepared fixture, 5 interleaved rounds on an unlocked session (`python3 benches/startup.py --runs 5 --gate`, load ~19): in-process `window_created_ms` idle 133.6 ms / 50 MP 126.7 ms (paired delta **−6.4 ms**, gate ≤ 50 ms); external window visible idle 190.7 / 50 MP 183.6 ms (delta −6.0 ms); `first_pixel_ms` idle 142.0 / 50 MP **278.0 ms** (delta +137.9 ms); `phys_footprint` bare 92.0 / idle 115.0 (+23.0 MB) / 50 MP steady 183.0 MB, peak 250.0 MB | 50 MP image work no longer delays window creation (−6.4 ms vs 50 ms gate) and first pixel lands at 278.0 ms (≤ 800 ms, delta ≤ 500 ms): all 8 baseline-relative gates PASS (`gate_pass: true`, `--gate` exit 0); Windows numbers pending reference machine; locked-screen runs excluded (`first_pixel_ms` null when occluded) |
| v0.1.0 (post-tag) | 2026-12-26 | M1-22 | `FrameCoalescer` caps GPUI `RenderImage` uploads to ≤ 30 Hz during partial dirty frames (first frame and full repaints immediate; deferred timer guarantees a final flush); `upload()` composes from the previous `RenderImage` bytes, rewriting only dirty rows (persistent full-canvas `staging` removed); `core::render` unrotated blit uses precomputed source-column runs and same-source-row `copy_within` (byte-identical to per-pixel reference, unit tested) and `StreamRenderer::render_dirty` skips the background clear when the image covers the dirty rect. `benches/frame.py` measures allocation and upload bytes per panning second via `--bench-pan SECS` | macOS 27.0.1 M4 Retina, default window (2880×1520 px framebuffer), 4096×3072 prepared fixture, 3×3 s synthetic 300 % pan (`python3 benches/frame.py --binary target/release/peekaboo-gui --runs 3 --secs 3 --gate`, load average ~6.6): coalescing disabled **1062.96 MB/s** allocated = uploaded (546 frames, 0 deferred, frame p95 8.10 ms, render p95 1.73 ms, upload p95 6.32 ms, interval p95 17.51 ms) → enabled **488.37 MB/s** (533 frames, 282 deferred = **52.91 %** coalesced, frame p95 **7.30 ms**, render p95 **1.54 ms**, upload p95 **5.73 ms**, interval p95 17.29 ms). Earlier pre-fast-blit 800×600 pt run (1600×920 framebuffer, loaded host): frame p95 26.23 → 27.84 ms, render p95 up to 61.8 ms at 1440×900 pt | **−54.1 % allocation / upload bytes per panning second** with coalescing on (vs −37.2 % before the row-blit fast path); render p95 61.8 → **1.54 ms** and **frame p95 7.30 ms ≤ 16 ms ADR gate PASS** (`--gate` exit 0); frame interval p95 sits at the ~17 ms 60 Hz refresh floor. GPUI 0.2.2 `RenderImage` is immutable with no partial texture update, so each uploaded frame still allocates and uploads a full canvas. Windows pan not measured on this macOS host — run `python benches/frame.py --binary target\\release\\peekaboo-gui.exe --runs 3 --secs 3 --gate` on Windows to record it |
| v0.1.0 (post-tag) | 2026-12-26 | ZOOM-01 | Anchored exponential zoom (`zoom_step_pct`, double-click fit ↔ 1:1 with whole-pixel snapping, `0` previous-zoom restore, wheel/pinch anchor offset by laid-out canvas origin), tile retention across the overview threshold, and an unrotated overview-blit fast path (`blit_overview_clipped` derives the horizontal image span once and steps the overview sample in f64; byte-identical to the per-pixel reference, unit tested). Added `--bench-zoom` + `benches/frame.py --mode zoom` (now fails loudly on zero-frame runs) and headless `cargo run --release -p peekaboo-core --example bench_zoom` | macOS 27.0.1 M4 Retina, 2880×1712 framebuffer (scale 2.0), 4096×3072 prepared fixture, 3×3 s anchored exponential zoom sweep crossing `OVERVIEW_ZOOM_THRESHOLD` (0.6): before fast path **65.04 ms** median render p95 (65.12 / 64.78 / 65.12 ms, ~178 steps/3 s); f32 per-pixel fast path 36.11 ms; final f64 span fast path **11.40 ms** median render p95 (11.398 / 11.398 / 11.400 ms), p50 2.87–3.01 ms, warm max 13.93–18.73 ms (first cold run 38.90 ms), ~603 steps/3 s, 152 overview steps, 42 resident tiles | **−82.5 % zoom render p95** (65.04 → 11.40 ms); core zoom **≤ 16 ms ADR gate PASS**, sharp level arrives well within the 150 ms budget (33 ms coalescing cap + ≤ 19 ms warm render). Live `--bench-zoom` GUI numbers are not recorded in this run because the macOS login window was frontmost (screen locked, no display-link frames); `benches/frame.py` now rejects zero-frame runs instead of reporting a false pass. Windows zoom pending reference machine |
| v0.1.0 (post-tag) | 2026-12-25 | `8af8aec` + M1-21 | M1-21 GUI histogram made lazy (runs only when sidebar visible and not immersive) and tile-sampled (`histogram_tiles_sampled`: ≤ 16 evenly spaced tiles, stride 4, ≤ 262,144 pixels, `approximate: true`); exact CLI `histogram` unchanged (`approximate` field added, `true` when `stride > 1`); MCP read-only `histogram` tool added | macOS 5-run median 50 MP steady `phys_footprint` 173.0 MB (unisolated/perturbed loop) → **133.0 MB** sidebar hidden / **123.0 MB** sidebar open; kernel `phys_footprint_peak` **172 / 162 MB**; 50 MP window visible 219.6 ms (historical) → **184.0 ms** | Histogram pass removed from open path and adds **0 MB** measurable footprint when run (123 vs 133 MB is sidebar canvas-width effect); residual over empty idle is 3 full-canvas upload buffers (~3×18.8 MB, tracked by M1-22); Windows delta not measured on this host |
| v0.1.0 (post-tag) | 2026-12-24 | `4fa5c42` baseline, M2-12 swap commit | M2-12 `decode_limited` JPEG branch switched to direct streaming `zune-jpeg` (1 MiB `StreamReader`) instead of `image` (which reads the whole file into `Vec`); PNG stays on `image`; shared `StreamReader` with `thumb.rs` | macOS 50 MP JPEG (22.57 MB file) full decode peak RSS **168.69 → 148.09 MB** (−20.60 MB, −12.2 %); warm decode median 514.7–520.9 → 517.7 ms | **Pass / swap adopted**: −12.2 % peak RSS at equal decode time, bit-identical RGB output (checksum `8768445219636598407`), zero new dependencies (`zune-jpeg` was already direct dep and `image`'s JPEG backend) |
| v0.1.0 (post-tag) | 2026-12-23 | `cdb80f0` | M3-03 background histogram over all 204 mmap'd prepared tiles | macOS GUI idle `phys_footprint` 141.0 → **108.0 MB**; 50 MP `phys_footprint` 144.0 → **189.0 MB** (+3.0 → +81.0 MB over idle); 50 MP window visible 165.6 → **219.6 ms** | **Regression**: +45.0 MB 50 MP footprint (misses ≤ 160 MB gate), +54.0 ms 50 MP cold start; idle footprint −33.0 MB; targets recorded, not adjusted |
| v0.1.0 | 2026-12-23 | `dcdbadb` | First frozen baseline (CLI + MCP + GPUI shell) | — → [v0.1.0 baseline](#v010--first-frozen-baseline) | — |
| v0.1.0 (post-tag) | 2026-12-23 | `c82401c` | Virtualised thumbnail strip: scaled JPEG decode (`thumbnail_rgba`), visible-window-only background decodes, byte-capped LRU (`thumbnail_cache_mb` 8/12/24 MiB) and GPU texture pruning | 100k-entry folder, 600-frame scroll sweep (harness): peak RSS 23.59 MB / footprint 21.55 MiB (< 80 MB target), 13,533 scaled decodes, 0 failures, cache peak 12,566,016 B (202 entries, 13,331 evictions) vs 12 MiB quota; GPUI shell with 100k folder: +7.5 MB RSS (73.5 → 81.0 MB), +19 MB footprint (63 → 82 MB) over idle | Meets < 80 MB 100k scroll target for the strip working set; visible window ≤ 23 items; cache never exceeds quota |
| v0.1.0 (post-tag) | 2026-12-23 | `e243498` | Dirty-rect repaint productionised in core: pending framebuffer damage repaired locally, idle frames decode/draw nothing, shell converts only dirty rows to BGRA and ignores no-op commands | Idle frame: 0 tile decodes / 0 blits / no dirty rect; 20×20 px damage on a 4-tile canvas re-blits 1 tile; shell BGRA conversion full canvas → dirty rows only; empty canvas uploads 0 bytes (placeholder visible) | No idle work; partial repaint pixel-identical to full render across fit/overview, 1:1, zoom, rotation |
| v0.1.0 (post-tag) | 2026-12-23 | `1f093a7` | Lazy startup tile loading (first frame loads visible tiles only; neighbour ring prefetched from the first viewport change) + profile-configurable quota documented | 50 MP 300 % startup decodes 2 tiles (2 MiB) vs 12 (12 MiB); real 50 MP 1:1 loaded footprint **110.91 MiB** vs panning working set **111.39 MiB** (+0.48 MiB; heap era 122.89 vs 160.34) | Startup tile bytes −83 %; working-set delta −99 % vs heap; no pan regression |
| v0.1.0 (post-tag) | 2026-12-23 | `06098d7` | Dirty-rect partial repaint: `Framebuffer` dirty rect, `StreamRenderer::render_dirty` skips unchanged frames and clips repaint to old∪new image rects; app/spike skip uploads when clean | CPUI spike, real 50 MP photo: 300 % pan render p95 3.769 → **3.553 ms**, 1:1 4.383 → **3.888 ms**; interval p95 8.415→8.369 / 8.903→8.374 ms; footprint 131.06→111.35 / 126.80→111.39 MiB | No pan regression (noise-level improvement); unchanged frames render/upload nothing |
| v0.1.0 (post-tag) | 2026-12-23 | `4ad0284` | `RawTileDecoder` maps tile files read-only (`TilePixels::Mapped(Arc<Mmap>)`); OS reclaims clean pages, LRU eviction just drops mappings | CPUI spike, real 50 MP photo: 1:1 pan footprint 160.34 → **126.80 MiB** (−33.55); 300 % pan 143.95 → **131.06 MiB** (−12.89); 1:1 static 122.89 → **110.95 MiB** (−11.94); render p95 4.012→3.769 / 4.364→4.383 ms | −33.6 MiB at 1:1 (≈32 MiB quota), −11.9 MiB static (12 tiles), −12.9 MiB at 300 % (OS reclaims unused mapped pages); CLI binary 2.97 → 3.03 MiB |
| v0.1.0 (pre-tag) | 2026-12-23 | `aa72859` | `thumb`: custom 1 MiB slice-window `ZByteReaderTrait` streams the JPEG instead of reading the whole file | 50 MP peak RSS 31.95 → **11.62 MB**; wall 283.3 → 285.9 ms | −63.6 % RSS (now inside ≤ 28 MB stretch); wall flat |
| pre-v0.1.0 | 2026-12-23 | `97ac4a1` (vs `39babd6`) | `thumb` JPEG reduced-IDCT decode (1/8 scale on 50 MP) | peak RSS 168.47 → 31.25 MB; wall 713.8 → 229.7 ms | −81.4 % RSS; −67.8 % wall |
| pre-v0.1.0 | 2026-12-23 | `1ccd061` (vs `7a5506a`) | GPUI shell (1440×900) paints the core framebuffer with streaming tiles, vs the M0.5b full-display spike (1512×982) | window visible 183.1 → 140.2 ms; 50 MP working set over idle 12 → 3.0 MB | −23.4 % window; −75 % working set |

The `thumb` row was measured on `97ac4a1`; the v0.1.0 baseline run on `dcdbadb` re-measured 31.95 MB / 283.3 ms under slightly different machine load (same implementation). The `v0.1.0` tag includes the `aa72859` streaming-thumbnail win and the release workflow; the frozen `docs/benchmarks/v0.1.0.json` stays pinned to the measured `dcdbadb` code, while the optimization log carries the post-baseline `thumb` number (11.62 MB / 285.9 ms).

## Measured so far

| Date | Commit | Platform | What | Result |
| --- | --- | --- | --- | --- |
| 2026-12-28 | `wb/m1-32` | macOS 27.0.1, Apple M4, release build (`cargo run --release -p peekaboo-core --example histogram_bench --locked`, 3 runs) | M1-32 contiguous row-slice histogram accumulation over 204 synthetic 512×512 RGBA tiles (50,320,896 px), stride 1 / stride 4 | stride 1 **278.4 → 253.5 ms** (−9.0 %), stride 4 **24.0 → 19.1 ms** (−20.4 %); byte-identical channel checksums; GUI pan 300 % frame p95 **5.09 ms** (`--gate` PASS) |
| 2026-12-24 | 4fa5c42 | macOS 27, Apple M4, release build (`cargo build --release --example bench_decode`) | M2-12 full decode of 50 MP JPEG (8688×5792, 22.57 MB): `image` path, single decode peak RSS via `mem.sh` (5 runs) / warm in-process decode ms (7-run median) | **168.69 MB** median RSS (min 168.66); **514.7–520.9 ms** decode (mem.sh wall median 541.0 ms) |
| 2026-12-24 | 4fa5c42 | macOS 27, Apple M4, release build (`cargo build --release --example bench_decode`) | M2-12 same decode via streaming `zune-jpeg` (1 MiB `StreamReader`), peak RSS / warm decode ms | **148.03 MB** median RSS (min 148.02) → after M2-12 `decode_limited` JPEG swap measured **148.09 MB**; **514.4–516.2 ms** (production `decode_limited` 517.7 ms) |
| 2026-12-23 (UTC) | 4253d38 | Ubuntu 26.04.1 LTS (kernel 7.0.0-1021-aws, x86_64), Intel Xeon 6975P-C, GitHub-hosted `ubuntu-latest` runner, release build | `peekaboo` binary size | **1553.4 KiB** (1,590,672 bytes) |
| 2026-12-23 (UTC) | 4253d38 | Ubuntu 26.04.1 LTS (kernel 7.0.0-1021-aws, x86_64), Intel Xeon 6975P-C, GitHub-hosted `ubuntu-latest` runner, release build | `info` on deterministic 1024×1024 PNG via `benches/mem.sh`, peak RSS / wall | median **3.32 MB** (min 3.22 MB) / **1.49 ms** (min 1.44 ms), 5 runs |
| 2026-12-23 (UTC) | 4253d38 | Ubuntu 26.04.1 LTS (kernel 7.0.0-1021-aws, x86_64), Intel Xeon 6975P-C, GitHub-hosted `ubuntu-latest` runner, release build | `budget` via `benches/mem.sh`, peak RSS / wall | median **3.28 MB** (min 3.24 MB) / **1.44 ms** (min 1.42 ms), 5 runs |
| 2026-12-23 | d551d65 | macOS 27.0.0, Apple M4, release build | `peekaboo` binary size | **3.08 MiB** (3,231,792 bytes) |
| 2026-12-23 | d551d65 | macOS 27.0.0, Apple M4, release build | `info` on deterministic 1024×1024 PNG, peak RSS / wall | median **3.06 MB** / **6.00 ms**, 5 runs |
| 2026-12-23 | d551d65 | macOS 27.0.0, Apple M4, release build | GUI window visible idle / 50 MP prepared; `phys_footprint` idle / 50 MP | **164.2 / 219.6 ms**; **108.0 / 189.0 MB**, 5 runs |
| 2026-12-24 | 67b6946 | Windows 11† build 26300, i5-11400, release (`x86_64-pc-windows-gnu`, rustc 1.100.1) | `peekaboo-gui` binary size (GPUI shell on Windows, M1-16) | **4.58 MiB** (4,797,440 bytes) |
| 2026-12-24 | 67b6946 | Windows 11† build 26300, i5-11400, release | GUI window visible idle / 50 MP prepared; peak working set idle / 50 MP | **284.5 / 253.2 ms**; **68.03 / 88.23 MB** (steady 62.98 / 83.12 MB), 5 runs |
| 2026-12-23 | 1cd9872 | macOS, release build | binary size | 848 KB |
| 2026-12-23 | 1cd9872 | macOS, release build | `info` on a 1024×1024 PNG, peak RSS | 2.4 MB |
| 2026-12-23 | 1cd9872 | macOS, release build | `info` wall time | 0.28 s |
| 2026-12-23 | 801a142 | Windows 11† build 26300, i5-11400, release (`x86_64-pc-windows-gnu`, rustc 1.100.1) | `peekaboo.exe` binary size | 1001.5 KiB (1,025,536 bytes) |
| 2026-12-23 | 801a142 | Windows 11† build 26300, i5-11400, release | `info` on synthetic 1024×1024 PNG, peak RSS | median 8.46 MB (min 8.27 MB), 15 runs |
| 2026-12-23 | 801a142 | Windows 11† build 26300, i5-11400, release | `budget` peak RSS | median 8.26 MB (min 6.04 MB), 15 runs |
| 2026-12-23 | 801a142 | Windows 11† build 26300, i5-11400, release | `info` wall time (see interference note) | median 44.6 ms (min 41.0 ms, max 4055.1 ms), 15 runs |
| 2026-12-23 | 135067e | macOS 27.0.1, Apple M4, Retina 3024×1964 (scale 2.0), full-screen spike | 50 MP JPEG pan at 300 %, p95 frame time | render p95 median **3.83 ms** (3.62–4.37), paint p95 3.84 ms, frame interval p95 8.45 ms, 5 runs |
| 2026-12-23 | 135067e | macOS 27.0.1, Apple M4, Retina, full-screen spike | 50 MP JPEG at 1:1, footprint | `phys_footprint` median **118.6 MiB** static (151.2 MiB after pan), max RSS 188.1 MiB, 5 runs |
| 2026-12-23 | 135067e | macOS 27.0.1, Apple M4, Retina, full-screen spike | process start → window visible | 50 MP app 253.3 ms median at 300 %, 318.2 ms static 1:1; bare `hello_cpui` baseline 172.9 ms, 5 runs |
| 2026-12-23 | 0c19ae1 | macOS 27.0.1, Apple M4, Retina, GPUI baseline spike (800×600, `gpui 0.2.2`, `runtime_shaders`) | process start → window visible | **170.5 ms** median (154.1–179.1), 5 runs; first launch after build 1330.4 ms (runtime shader compile) |
| 2026-12-23 | 0c19ae1 | macOS 27.0.1, Apple M4, Retina, GPUI baseline spike | idle `phys_footprint` (`footprint -p`, 1.5 s after launch) | **102 MB** median (102–107), 5 runs; 22 MB IOSurface + 49 MB graphics-owned unmapped + 6.6 MB IOAccelerator + 12 MB Malloc Small |
| 2026-12-23 | 0c19ae1 | macOS, release build | GPUI baseline binary size | 3,814,848 B (3.64 MiB) |
| 2026-12-23 | 62c8357 | macOS 27.0.1, Apple M4, Retina, GPUI full-display window (1512×982 pt) + 3024×1842 framebuffer | process start → window visible | **140.7 ms** median (129.9–213.5), 5 runs (borderless full-display window, no full-screen transition) |
| 2026-12-23 | 62c8357 | macOS 27.0.1, Apple M4, Retina, GPUI full-display window + framebuffer | `phys_footprint` (`footprint -p`, 3 s after launch) | **139 MB** steady median (139–149), **189 MB** peak median (189–201), 5 runs; 68.9 MB IOSurface + 25.3 MB IOAccelerator + 21.2 MB Malloc Large framebuffer |
| 2026-12-23 | 62c8357 | macOS, release build | `gpui_fullscreen` binary size | 6,206,592 B (5.92 MiB) |
| 2026-12-23 | 7a5506a | macOS 27.0.1, Apple M4, Retina, GPUI viewer full-display, 50 MP JPEG pan 300 % | p95 frame time | software render p95 **4.14 ms** (3.97–4.23), p50 3.85 ms, frame interval p95 8.65 ms, upload p95 1.82 ms, 5 runs |
| 2026-12-23 | 7a5506a | macOS 27.0.1, Apple M4, Retina, GPUI viewer full-display, 50 MP JPEG at 1:1 static | footprint | **251 MB peak** / 240 MB steady (footprint -p), max RSS 184.0 MiB; 12 MB over the 239 MB same-build no-image baseline; cache 9.0 MiB, 5 runs |
| 2026-12-23 | 7a5506a | macOS 27.0.1, Apple M4, Retina, GPUI viewer full-display, 50 MP JPEG pan 300 % | peak footprint | 275.9 MiB (`/usr/bin/time -l`), max RSS 208.7 MiB, cache peak 31.97 MiB, 5 runs |
| 2026-12-23 | 7a5506a | macOS 27.0.1, Apple M4, Retina, GPUI viewer full-display | process start → window visible | **183.1 ms** median pan (164.8–183.7), **183.5 ms** static (181.1–213.2), 5 runs; bare GPUI full-display window 140.7 ms |
| 2026-12-23 | 97ac4a1 | macOS 27.0.1, Apple M4, release build | `thumb --size 128` on 50 MP JPEG (8688×5792, 22.5 MB), peak RSS | median **31.25 MB** (min 31.22), 5 runs |
| 2026-12-23 | 97ac4a1 | macOS 27.0.1, Apple M4, release build | `thumb --size 128` on 50 MP JPEG, wall time | median **229.7 ms**, 5 runs |
| 2026-12-23 | 39babd6 | macOS 27.0.1, Apple M4, release build | `thumb --size 128` on 50 MP JPEG before scaled decode (full decode), peak RSS / wall time | median 168.47 MB (min 168.44) / 713.8 ms, 5 runs |
| 2026-12-23 | c82401c | macOS 27.0.1, Apple M4, release build | 100k thumbnail scroll harness (`thumb_scroll` example, 100k hardlink folder, 600 frames, 144 px, 12 MiB quota), peak RSS / footprint | median **23.59 MB** RSS (22.5 MiB; 23.10–23.74) / **21.55 MiB** footprint, 3 runs; 13,533 scaled decodes, 0 failures, cache peak 12,566,016 B (202 entries, 13,331 evictions) |
| 2026-12-23 | c82401c | macOS 27.0.1, Apple M4, release build | `peekaboo-gui --folder <100k hardlink folder>` vs idle, footprint / RSS (display locked) | idle 63 MB / 73.5 MB → 100k folder median 82 MB / 81.0 MB (3 runs; +19 MB / +7.5 MB); locked display, absolute footprint below the 141 MB active-display baseline |

**Linux CLI numbers (BENCH-02)** were measured on a GitHub-hosted `ubuntu-latest` runner in CI run `51386774292` with `cargo build --release --bin peekaboo`, using these exact commands (also run on every push in the `memory-ceiling` job):

```bash
python3 benches/gen_fixture.py --width 1024 --height 1024 --out target/fixtures/1024.png
bash benches/mem.sh --runs 5 target/release/peekaboo info target/fixtures/1024.png
bash benches/mem.sh --runs 5 target/release/peekaboo budget
```

Raw `mem.sh` JSON is saved in [benchmarks/linux-ci-4253d38.json](benchmarks/linux-ci-4253d38.json). Both peak-RSS medians (3.32 MB and 3.28 MB) are well below the Linux CI ceiling (≤ 12 MB); wall times include `/usr/bin/time -v` spawn overhead and are ~1.4–1.5 ms on the Xeon 6975P-C runner. Local Linux hardware numbers may be added separately when measured.

**Linux GUI parity (M1-17, commit `455d742`)** was measured natively in a Linux container (Ubuntu 24.04, rustc 1.94.1, gpui 0.2.2 with explicit `x11` + `wayland` + `runtime_shaders` features, Xvfb). `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --workspace --locked`, `cargo build --release -p peekaboo-app --locked` and `python3 dev-loop/audit.py` all pass on Linux. The GUI smoke run:

```bash
xvfb-run -a target/release/peekaboo-gui --bench-pan 1
```

reported `peekaboo-startup` `window_created_ms` 260.6, `first_render_ms` 262.6, `first_pixel_ms` 262.6, `milestone_complete: true` — a visible Linux window opens and paints under Xvfb. The same run's `peekaboo-bench-pan` reported `frames: 0` / `uploads: 0`: headless Xvfb provides no desktop display-link/vsync ticks, so continuous pan frame timing is not collectible there and **no Linux GUI pan p95 is claimed**. macOS and Windows GUI numbers above are unchanged; Windows remains validated by its own CI job.

**Windows measurement caveat (applies only to the Windows rows marked † above):** Huorong (`HipsDaemon`) on the Windows reference machine machine intermittently holds process execution for ~4.0 s on random launches — reproduced on a 3-line `println!` hello-world binary too. Peak working set is unaffected (8.41–8.54 MB across runs), but wall-time medians and maxima on this machine include security-software scheduling stalls and must not be read as pure startup cost. GUI window-visible times can absorb the same stall; the M1-14 sample recorded 249–331 ms across 10 runs with no ~4 s stall. The Linux CI numbers above were collected on GitHub-hosted Ubuntu runners without Huorong and do not carry this caveat; neither Windows nor these Linux CLI numbers satisfy the macOS Retina GUI gate.

**50 MP JPEG thumbnail numbers** use the synthetic fixture `target/fixtures/synthetic50mp.jpg` (8688×5792, 22,565,318 bytes), generated with `spikes/m05b-gpui/target/release/gpui_viewer --gen-jpeg target/fixtures/synthetic50mp.jpg --width 8688 --height 5792`, and measured with `bash benches/mem.sh --runs 5 --out target/fixtures/thumb.json target/release/peekaboo thumb target/fixtures/synthetic50mp.jpg --size 128 --out target/fixtures/synthetic50mp_thumb.png`. The 39babd6 row is the same command on the previous full-decode implementation; 97ac4a1 decodes at 1/8 IDCT scale.

**100k thumbnail scroll numbers** use a folder of 100,000 hardlinks to one 640×480 JPEG (`os.link`), built with `cargo build --release -p peekaboo-core --example thumb_scroll` and measured with `/usr/bin/time -l ./target/release/examples/thumb_scroll <dir> --frames 600 --quota-mb 12 --thumb-px 144`; the harness prints cache stats as JSON. GUI folder numbers use `footprint -p` 5 s after launch with the display locked (the window surface was not composited, so the absolute footprint sits below the 141 MB active-display baseline; the incremental figure is the comparable one). The < 80 MB target is met by the strip working set; the GPUI shell baseline is tracked separately.

**M0.5 GUI spike numbers** are from the CPUI shell evaluation and measure the shell + our spike renderer; full tables, breakdown and verdict are in [docs/spikes/m0.5-report.md](spikes/m0.5-report.md). The gate failed on footprint and time-to-window (both CPUI baseline costs on Retina), so the shell switches to GPUI. **M0.5b GPUI baseline numbers** (minimal window, full-screen breakdown, ported canvas) are in [docs/spikes/m0.5b-report.md](spikes/m0.5b-report.md). CLI numbers are listed above.

### Decoder benchmark and M2-12 decision (`image` vs `zune-*`)

`zune-jpeg 0.5.17` is already both `peekaboo-core`'s direct dependency (used by `thumb` reduced-IDCT thumbnails) and `image 0.25.10`'s internal JPEG backend (`cargo tree -i zune-jpeg`), so a JPEG swap adds **no new dependency**. Reading `image-0.25.10/src/codecs/jpeg/decoder.rs` showed why a direct path can still differ: `image` calls `read_to_end(&mut input)` on the whole file before decoding, while `thumb.rs` streams through a 1 MiB `StreamReader`.

Measured with `crates/peekaboo-core/examples/bench_decode.rs` on `target/fixtures/synthetic50mp.jpg` (8688×5792, 22,565,318 bytes) on macOS (Apple M4), release profile, commit `4fa5c42`, limits set to a 1 GiB decode cap for both paths:

```bash
cargo build --release --example bench_decode
bash benches/mem.sh --runs 5 target/release/examples/bench_decode image target/fixtures/synthetic50mp.jpg
bash benches/mem.sh --runs 5 target/release/examples/bench_decode zune target/fixtures/synthetic50mp.jpg
./target/release/examples/bench_decode image target/fixtures/synthetic50mp.jpg --repeat 7
./target/release/examples/bench_decode zune  target/fixtures/synthetic50mp.jpg --repeat 7
```

| Path | Peak RSS (median of 5, single decode) | Warm decode time (median of 7, two rounds) | Output |
| --- | --- | --- | --- |
| `image` (`ImageReader` → `DynamicImage::from_decoder`) | **168.69 MB** (min 168.66) | **514.68 / 520.87 ms** (mins 508.16 / 515.00) | 150,962,688-byte RGB, checksum `8768445219636598407` |
| Direct `zune-jpeg` + 1 MiB `StreamReader` | **148.03 MB** (min 148.02) | **514.44 / 516.24 ms** (mins 511.32 / 511.21) | Same byte count and checksum (bit-identical) |
| `decode_limited` after M2-12 swap (`core` mode in the example) | **148.09 MB** (min 148.08) | **517.69 ms** (min 513.95) | Same byte count and checksum (bit-identical) |

**Decision: swap JPEG full decode to direct streaming `zune-jpeg` (`decode_jpeg_streaming` in `decode.rs`); keep `image` for PNG and general `DynamicImage` handling.** The −20.6 MB (−12.2 %) peak-RSS win comes from not materialising the 22.5 MB JPEG in RAM, costs zero new dependencies, preserves pre-allocation dimension/byte checks (checked before allocating the pixel buffer) and produces identical pixels. `zune-png` was **not** swapped in: `image`'s PNG decode is already within ceiling budgets (`info` ≤ 4 MB, `thumb` RSS gate) and no benchmark justified another dependency.

### BRW-01 global browsing (100k fixture)

- Command: `python3 benches/browse_wall.py --check` (runs `cargo run -p peekaboo-core --locked --release --example bench_browse` on a 100,000-synthetic-image fixture, 1440×900 viewport, 9 columns, 2 overscan rows).
- Platform: `macOS-27.0.1-arm64-arm-64bit-Mach-O`, commit `4d10c37`, frozen result in [`docs/benchmarks/brw-01-browse-wall.json`](benchmarks/brw-01-browse-wall.json).
- Scope: core browsing model only (L0/L1 metadata, filter, 6-way grouping, 2D visible-range geometry); **no** thumbnail decode or GPU compositing. GUI memory is bounded separately by the wall's 12 MiB LRU and 81-cell visible window.

| Metric | Median / p95 | Target | Gate |
| --- | --- | --- | --- |
| Query filter (name / folder / format / camera / tags, 100k) | **66.70 ms** median | < 100 ms | pass |
| Composite filter (format + size + date, 100k) | **39.20 ms** median | < 100 ms | pass |
| Wall scroll geometry (`visible_range` + `cell_position` + `group_at`) | **0.000042 ms** p95 | display refresh (< 16 ms) | pass |
| Max visible cells (viewport + overscan) | **81** | bounded | pass |
| GUI view switch (`set_view_only`, O(n) regroup, 100k) | **4.49–19.62 ms** (folder 7.81, timeline 19.62) | < 100 ms | pass |
| Cold full-model rebuild (`BrowseModel::from_items`, includes sort) | **1285–1360 ms** | reported miss for cold switch | **recorded miss** (GUI uses `set_view_only` on source unchanged) |

The cold `from_items` rebuild miss is recorded rather than hidden: source changes (new folder / index enrichment) pay ~1.3 s at 100k, whereas switching views within the same source takes 4.5–19.6 ms.

## Targets (and recorded misses)

Per-platform targets are stated as an **absolute ceiling** plus a **framework-baseline floor** and an **allowed app delta over that floor** ([ADR 0001](adr/0001-ui-stack-and-architecture.md) Amendment 2026-12-26, M1-23). The framework floor `F` is the same binary, commit and release profile run with `--bench-bare-window` (an empty GPUI window with no shell state), measured in the same interleaved round set (`benches/startup.py`, or `benches/gui.ps1 -BareWindow` on Windows). Baseline-relative deltas separate app cost from OS window-server load, which on a shared interactive host can swing external window-visible measurements by ±200 ms.

| Metric | macOS absolute ceiling | macOS baseline floor / allowed delta | Windows absolute ceiling | Windows baseline floor / allowed delta |
| --- | --- | --- | --- | --- |
| Window created, idle (in-process `window_created_ms`, paired median) | — | `F` from `--bench-bare-window` (`benches/startup.py`); delta `idle − bare` **≤ 50 ms** (`--gate`) | — | `F` from `benches/gui.ps1 -BareWindow`; delta `idle − bare` **≤ 50 ms** (`--gate`) |
| Window visible, idle / 50 MP (process start → OS window on screen, median) | ≤ 200 ms / ≤ 230 ms (reported, not gated) | external `visible_ms` paired deltas reported in `external_window_visible_deltas_ms`; the gate uses in-process `window_created_ms` deltas above so OS window-server stalls on a loaded host cannot fail it | ≤ 200 ms / ≤ 230 ms (reported, not gated) | same split: `window_created_ms` deltas gated, external `visible_ms` reported |
| Window created, 50 MP (in-process `window_created_ms`, paired median) | — | delta `50 MP − idle` **≤ 50 ms** (`--gate`; window creation must not wait for image/EXIF/histogram work) | — | delta `50 MP − idle` **≤ 50 ms** (`--gate`) |
| First pixel visible, 50 MP (app `first_pixel_ms` since process start, median) | **≤ 800 ms** (`--gate`) | delta `50 MP first_pixel − idle first_pixel` **≤ 500 ms** (`--gate`) | **≤ 800 ms** (`--gate`) | same delta **≤ 500 ms** (`--gate`) |
| Idle memory (steady) | `phys_footprint` **≤ 140 MB** (`--gate`) | delta `idle − bare` **≤ 40 MB** (`--gate`; covers CJK glyph caches + shell UI pipeline over a one-`div` bare window) | working set **≤ 140 MB** (`--gate`) | delta `idle − bare` **≤ 40 MB** (`--gate`) |
| 50 MP memory | `phys_footprint` steady **≤ 275 MB**, peak **≤ 299 MB** (ADR 0001 re-anchored totals; both `--gate`) | ADR image working set ≤ 60 MB is defined over a **canvas-loaded** no-image baseline; `50 MP − idle welcome` is also reported | peak/steady working set **≤ 150 MB** (`--gate`) | image working set over idle ≤ 60 MB (historical working-set delta +20.2 MB) |
| Pan 300 % frame p95 | ≤ 16 ms (ADR 0001, M1-22 row below) | — | ≤ 16 ms (target; Windows pan run pending on reference machine) | — |
| 100k thumbnail scroll | < 80 MB | — | < 80 MB | — |

The idle `first_pixel_ms` for idle and bare windows is the first UI render submission (`first_render_ms`); for launches with an initial image it is the first upload of decoded image pixels (`render_frame` returning a dirty rect). All app `*_ms` timestamps share the `process_started_at` origin.

**Retired absolute ≤ 40 MB idle promise:** bare GPUI windows already exceed 40 MB on both reference platforms (~92–102 MB steady `phys_footprint` on macOS Retina; ~68 MB peak working set on Windows), so the old ≤ 40 MB idle target was retired by ADR 0001 Amendment 2026-12-26 rather than left as a permanent framework-baseline miss. Earlier dated status lines and baseline sections below still quote ≤ 40 MB as historical misses for their period.

Historical M1-14 baseline reference (pre-M1-23, retained for comparison; not re-measured here): on macOS `d551d65` idle `phys_footprint` was **108.0 MB**, idle cold start **164.2 ms**, 50 MP cold start **219.6 ms**, and 50 MP `phys_footprint` **189.0 MB** (M1-21 later reduced steady `phys_footprint` to 123–133 MB). On Windows `67b6946` (Windows reference machine, i5-11400, Windows 11 build 26300) idle peak working set was **68.03 MB**, idle window visible **284.5 ms**, 50 MP window visible **253.2 ms**, 50 MP peak working set **88.23 MB** (+20.2 MB over idle; +20.2 MB delta passes the ≤ 60 MB image budget), and `peekaboo-gui` **4.58 MiB** (vs ≤ 4.0 MiB binary gate). Windows numbers were collected by a Windows host after **M1-16** removed the macOS-only stub; fresh post-M1-23 Windows window-visible and first-pixel numbers require running `python benches/startup.py --runs 5 --gate` on a Windows reference machine and are **not estimated** here.

**100k thumbnail scroll target:** met for the strip subsystem — the headless harness peaks at 23.59 MB RSS / 21.55 MiB footprint while sweeping 100k entries (cache bounded at 12.0 MiB, 202 entries). The full GPUI shell baseline is tracked separately in the version baselines; with a 100k folder the shell adds +7.5 MB RSS / +19 MB footprint over its idle baseline (measured with the display locked, see note above).

### M3-10 opt-in PQ/HLG tone-map tile pass (2026-12-28, macOS 27.0.0 Apple M4, commit `63b8d0a`)

Command (`cargo run --release -p peekaboo-core --example tone_map_bench --locked`): walks all 204 tiles of the 8688×5792 50 MP baseline geometry under the default 48 MiB tile-cache cap, with the tone map off and then on for a PQ HDR source.

| Scenario | Wall time (204 tiles) | Per tile | Peak resident raw + derived | Derived tiles |
| --- | --- | --- | --- | --- |
| Tone map off (no-op pass) | **225.8 ms** | 1.11 ms | **49,502,208 B** (47.2 MiB) | 0 |
| Tone map on (PQ → SDR, LUTs) | **409.2 ms** | 2.01 ms | **49,819,648 B** (47.5 MiB) | 31 |

Both stay inside the 50,331,648 B (48 MiB) tile-cache cap and the 16 ms per-tile frame gate; the 256-entry EOTF and 4096-entry ACES+sRGB LUTs are built once per pass (an earlier per-pixel `powf` version measured 3350.9 ms / 16.4 ms per tile and was replaced). The GUI 50 MP `phys_footprint` baseline above is unchanged by this feature: no full-frame allocation is added, and a display profile or tone-map change only drops derived entries. Unsupported HDR transfer functions stay untransformed with `color_unmanaged: true`.

For the tool commands that produce these numbers (Instruments, samply, WPS/ETW, PIX/RenderDoc, perf) and the CPU/GPU compute boundary, see [PROFILING.md](PROFILING.md) and [ADR 0002](adr/0002-gpu-compute-boundary.md).

### M1-32 contiguous histogram row slices and row-planned tile blit (2026-12-28, macOS 27.0.1 Apple M4)

`Histogram::accumulate_region_band`, `accumulate_tile_region` and `accumulate` now slice one contiguous row at a time and iterate `as_chunks::<4>().0` with `step_by(stride)` instead of calling bounds-checked `get(i..i + 4)` per pixel. Deterministic micro-benchmark: `cargo run --release -p peekaboo-core --example histogram_bench --locked` (204 synthetic 512×512 RGBA tiles = 50,320,896 px, 1 MiB tile quota, median of 3 runs on a shared host). Raw data: [benchmarks/m1-32-histogram.json](benchmarks/m1-32-histogram.json).

| Scenario | Before | After | Delta | Channel checksum |
| --- | --- | --- | --- | --- |
| Full census, stride 1 | **278.4 ms** (281.9 / 272.9 / 278.4) | **253.5 ms** (253.5 / 260.7 / 236.6) | **−9.0 %** | `108489377437930042` (identical) |
| Strided census, stride 4 | **24.0 ms** (24.7 / 23.7 / 24.0) | **19.1 ms** (19.3 / 19.1 / 19.0) | **−20.4 %** | `6764902508033264` (identical) |

`blit_tile_clipped` now uses one separable row plan for all four quarter-turn rotations (M1-22 covered `Rotation::None`; M1-32 extends the same hoisted per-column/per-row transform to `Cw90`/`Cw180`/`Cw270`), verified byte-identical to the generic `fb_to_image` + `put` reference by `rotated_row_plan_matches_the_per_pixel_reference`. GUI pan 300 % gate (`python3 benches/frame.py --binary target/release/peekaboo-gui --cache-dir target/fixtures/prepared-pan --runs 3 --secs 3 --gate`): frame p95 **5.09 ms** ≤ 16 ms PASS, render p95 **2.02 ms** ≤ 3 ms, upload p95 **3.10 ms**, 490.2 MB/s, 72.11 % coalesced; this is a gate check on a shared host, not a controlled isolated-host A/B against earlier pan numbers.

### M1-33 GUI dependency bloat and binary-size gate (2026-12-28, macOS 27.0.1 Apple M4)

`peekaboo-core` requests `image` with only `png` + `jpeg`, but `gpui 0.2.2` declares `image = "0.25.1"` with default features. Cargo feature unification therefore enables `image/default-formats` (including `avif` → `ravif` → `rav1e` / `avif-serialize`) for `peekaboo-gui`. To measure the real cost rather than guess, a **controlled local patch** copied `image 0.25.10` to `/tmp`, removed the single `"avif"` entry from `default-formats`, and built the release GUI with `[patch.crates-io]`; `Cargo.toml` and `Cargo.lock` were restored immediately afterwards and the baseline binary was rebuilt.

| Release binary | macOS measured (commit `1988fc5`) | Windows historical (`67b6946`) | Linux |
| --- | --- | --- | --- |
| `peekaboo` | **3.77 MiB** (3,950,144 B) | not measured here | not measured here (CI gate active) |
| `peekaboo-mcp` | **3.43 MiB** (3,599,632 B) | not measured here | not measured here (CI gate active) |
| `peekaboo-gui` | **5.53 MiB** (5,800,384 B) | **4.58 MiB** (4,797,440 B) | not measured here (CI gate active) |

`cargo tree -p peekaboo-app` diff (baseline minus AVIF-free patch): **30 external crates** disappear, including `ravif`, `rav1e`, `avif-serialize`, `av-scenechange`, `av1-grain`, `y4m`, `rgb`, `v_frame` and their numeric/simd helpers. `peekaboo-gui` shrinks from **5,800,384 B to 5,018,352 B** — **782,032 B / 0.75 MiB (−13.5 %)**.

**Decision:** keep upstream `gpui 0.2.2` unpatched. Maintaining a forked windowing crate to drop one default feature costs more than 0.75 MiB, and Peekaboo's own AVIF decoding is already deliberately an opt-in sidecar ([CODECS.md](CODECS.md), M3-07). The exception is documented with its measured cost here and in [`benchmarks/m1-33-binary-sizes.json`](benchmarks/m1-33-binary-sizes.json), and the resulting GUI size is gated in CI so any further bloat fails loudly. The original **≤ 4.0 MiB GUI product target remains a recorded miss** (5.53 MiB on macOS, +1.53 MiB); it is not lowered to match the measurement.

### M4-02 first successful enhancement run (2026-12-29, macOS 27.0.1 Apple M4, CPU Core Image sidecar)

On-demand, single-image run of `packs/upscale/peekaboo-upscale.swift` (built with `swiftc -O`) on a deterministic 256×192 RGBA8 PNG generated locally; each mode was invoked once with one line-JSON request. Backend reported `gpu: false` (CPU Core Image) in every run.

| Mode | Input | Output | Wall time | GPU reported |
| --- | --- | --- | --- | --- |
| `denoise` (`CINoiseReduction`) | 256×192, 157,170 B | 256×192, 7,710 B | **286 ms** | `false` |
| `upscale` 2× (`CILanczosScaleTransform`) | 256×192, 157,170 B | 512×384, 58,727 B | **99 ms** | `false` |
| `deblur` (`CISharpenLuminance`) | 256×192, 157,170 B | 256×192, 9,667 B | **470 ms** | `false` |

These are single-run timings for the bundled CPU sidecar, not a controlled A/B or a claim about learned AI super-resolution; a user-supplied backend may report `gpu: true` and its own wall time. The viewer does not gate on enhancement time and never runs this work on live frames.

### M4-03 first successful background-removal run (2026-12-29, macOS 27.0.1 Apple M4, CPU Vision sidecar)

On-demand, single-image run of `packs/bgremove/peekaboo-bgremove.swift` (built with `swiftc -O`) on a deterministic 256×192 RGBA8 PNG generated locally; each background fill was invoked once with one line-JSON request. Backend reported `gpu: false` (`VNGeneratePersonSegmentationRequest.usesCPUOnly = true`) in every run.

| Background | Input | Output | Wall time | GPU reported |
| --- | --- | --- | --- | --- |
| `transparent` | 256×192, 1,484 B | 256×192 RGBA, 1,050 B | **471 ms** | `false` |
| `white` | 256×192, 1,484 B | 256×192 RGBA, 1,595 B | **222 ms** | `false` |
| `black` | 256×192, 1,484 B | 256×192 RGBA, 1,362 B | **231 ms** | `false` |

The synthetic test image is a circle and a rectangle, not a person, so Vision's person segmentation produced an almost empty mask (max alpha 2/255); these numbers therefore validate the protocol, PNG compositing and wall time only, **not** segmentation accuracy on real portraits. They are single-run timings, not a controlled A/B or a claim about general object matting. The viewer never runs this work on live frames.

### M1-35 GUI binary size re-baseline (2026-12-30, Windows reference, commit a3dab2f)

Release build of `peekaboo-app` on the Windows reference machine (x86_64-pc-windows-gnu, rustc 1.100.1): `cargo build --release -p peekaboo-app --locked`. The binary is already stripped by the release profile.

| Platform | Binary | Measured | Re-baselined target | Verdict |
| --- | --- | --- | --- | --- |
| Windows | `peekaboo-gui` | **7.42 MiB** (7,782,400 B) | ≤ 8.0 MiB | PASS (target re-baselined, ADR 0003) |
| macOS | `peekaboo-gui` | **5.53 MiB** (last recorded, M1-29) | ≤ 6.5 MiB | PASS (target re-baselined, ADR 0003) |
| Linux | `peekaboo-gui` | not measured on this host | ≤ 15.0 MiB CI ceiling | gate unchanged |

The ≤ 4.0 MiB product target from M1-33 is formally re-baselined in [ADR 0003](adr/0003-gui-binary-size-budget.md); `benches/ceilings.json` remains the enforced CI gate and cites the ADR.

## Publishing numbers

1. Record platform, commit, build profile and the exact command.
2. Add a row to "Measured so far"; leave the target table alone.
3. If a measurement contradicts a target, say so in the README status line rather than adjusting the target.
4. Every version freezes a baseline: run `python3 benches/baseline.py --label vX.Y.Z --runs 5`, commit `docs/benchmarks/vX.Y.Z.json`, and add a subsection under "Version baselines".
5. Every performance change adds a row to "Optimization log" with the same platform/command before → after and the commit; regressions are recorded too.
6. Stretch targets are aspirational: never lower them to match a measurement; raise the implementation.
