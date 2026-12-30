# ADR 0001 — UI stack and crate architecture

- Date: 2026-12-23
- Status: accepted; **shell confirmed: GPUI (2026-12-23, after the CPUI M0.5 gate failed on macOS Retina and the M0.5b GPUI spike)**; footprint criterion amended 2026-12-23 and re-baselined 2026-12-23b (baseline-relative, see Amendments)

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
8. **Licensing:** Apache-2.0 for our code (originally MIT at M0; relicensed before first public release on 2026-12-24); dependencies must be MIT or Apache-2.0.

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

## Amendment 2026-12-23 — footprint criterion is baseline-relative on Retina (M05B-03)

- Status: accepted. Amends the **footprint criterion** of the Gate section only; the gate result above stands as recorded. Evidence: [m0.5-report.md](../spikes/m0.5-report.md) and [m0.5b-report.md](../spikes/m0.5b-report.md), same Mac (Apple M4, 3024×1964, `scale_factor = 2.0`).

### Why

The 60 MB absolute footprint criterion was set before either shell's Retina baseline had been measured. Both were then measured on the same machine, before any image data is loaded:

| Component | CPUI 0.4.3 (M0.5) | GPUI 0.2.2 (M0.5b) |
| --- | --- | --- |
| Shell swapchain IOSurfaces, full Retina window | 66.0 MB (3 × 22.0 MB) | **68.9 MB** (≈ 3 × 23 MB) |
| Bare window idle `phys_footprint` | 27 MB (800×600 `hello_cpui`) | **102 MB** (800×600 `m05b-gpui`) |
| Full-display window + our 3024×1842 framebuffer, no image | 118.6 MiB static at 1:1 with 50 MP loaded (overview + 9 tiles) | **139 MB steady / 189 MB peak** (21.2 MB CPU framebuffer + 25.3 MB GPU texture + 68.9 MB IOSurface) |

Both shells exceed 60 MB on shell surfaces alone (66.0 / 68.9 MB) before any image, tile or cache exists, and GPUI's non-swapchain baseline is far above CPUI's. An absolute 60 MB total is not reachable by changing our renderer — it is a property of the platform window stack.

### Amended criterion (effective for the M05B-05 gate re-run and M1 shell confirmation)

1. **Image working set — what we control: ≤ 60 MB.** `phys_footprint` with the 50 MP JPEG loaded at 1:1 minus the same build's no-image full-display baseline (measured 139 MB steady / 189 MB peak) must be **≤ 60 MB**. The original 60 MB stays as the budget for image data: overview, tiles, LRU cache, decode scratch.
2. **Total on the reference Mac (M4 Retina): steady ≤ 199 MB, peak ≤ 249 MB** (= measured GPUI baseline 139 MB steady / 189 MB peak + the 60 MB image working set).
3. **Idle window without an image is reported, not gated.** GPUI's bare 800×600 idle is 102 MB; the earlier ≤ 40 MB idle-window target is recorded as **missed** for the GPUI shell and remains visible as a miss in `docs/BENCHMARKS.md`, not silently changed.
4. **Frame time and window-visible gates are unchanged:** p95 ≤ 16 ms panning at 300 % zoom; window visible ≤ 150 ms. Measured GPUI baselines: minimal 800×600 window 170.5 ms median, borderless full-display window 140.7 ms median (skips the full-screen transition).
5. **Re-baseline when the baseline moves.** Baselines are measured with the same commit, build profile and method (`footprint -p` at 3 s, `vmmap --summary`, `measure_window_visible.swift`, 5 runs). If the GPUI version, the window path or the platform changes, re-measure and record the new baseline in a new dated amendment.

Note: GPUI's `img()` / `RenderImage` path currently costs two copies of our framebuffer (21.2 MB CPU `Vec` + 25.3 MB GPU texture). Moving the port to direct texture upload or a shared surface lowers the baseline, and the relative budget tightens with it.

## Amendment 2026-12-23b — re-baseline with the full GPUI viewer (M05B-05)

- Status: accepted. Re-anchors the baseline numbers of the 2026-12-23 amendment only; the criterion itself is unchanged.
- The first amendment used the minimal `gpui_fullscreen` shell baseline (139 MB steady / 189 MB peak). With the full viewer (`gpui_viewer`, same build, full-display, no image) the baseline is **239 MB peak / 215 MB steady** (steady range 215–238 MB): the viewer links the image codecs and keeps two framebuffers alive across the take→upload hand-off (Malloc Large 45 MB, IOAccelerator 29 MB).
- Re-anchored numbers on the reference Mac (M4 Retina): same-build no-image baseline 239 MB peak / 215 MB steady; image working set ≤ 60 MB ⇒ total **≤ 299 MB peak / ≤ 275 MB steady** for the 50 MP 1:1 case.
- Measured in M05B-05 (commit `7a5506a`, [m0.5-report.md](../spikes/m0.5-report.md) §M0.5b GPUI gate re-run): 50 MP at 1:1 **251 MB peak / 240 MB steady** ⇒ image working set **12 MB — PASS**; frame time p95 **4.14 ms — PASS**; window visible **183 ms vs ≤ 150 ms — FAIL**, still open (bare GPUI window 140.7 ms; ~40 ms is manifest + overview load before the window is shown).
- When the per-frame upload path changes (e.g. a persistent texture instead of a new `RenderImage` each frame), re-baseline again in a new dated section.

## Confirmation — 2026-12-23 (M05B-06)

- **Shell confirmed: GPUI** (`gpui = "=0.2.2"` in the spike, `runtime_shaders`). CPUI stays gated out (66.0 MB swapchain IOSurfaces, 160–222 ms bare window, 253–318 ms full-screen app).
- Basis: M05B-01/02 GPUI baseline and full-display footprint ([m0.5b-report.md](../spikes/m0.5b-report.md)), M05B-04 canvas / tile cache / viewport ported to the GPUI shell (`spikes/m05b-gpui`, `gpui_viewer`), M05B-05 gate re-run ([m0.5-report.md](../spikes/m0.5-report.md) §M0.5b GPUI gate re-run).
- Result at confirmation: frame time p95 **4.14 ms PASS** (≤ 16 ms); image working set **12 MB PASS** (≤ 60 MB over the same-build baseline); 50 MP 1:1 total **251 MB peak / 240 MB steady** within the re-anchored budget; **window visible 183 ms FAIL** (≤ 150 ms) — the one open criterion, carried into M1 (bare GPUI full-display window 140.7 ms; ~40 ms is manifest + overview load before the window is shown).
- Spike code stays under `spikes/` (own `[workspace]`, excluded from the main Cargo workspace); nothing from `spikes/` is linked into `core` / `cli` / `mcp` / `app`.

## Amendment 2026-12-26 — window-first async startup and per-platform target floors (M1-23)

- Status: accepted. Extends the baseline-relative pattern from Retina footprint to **window-visible and startup targets on every GUI platform** (macOS and Windows; Linux GUI is pending M1-17). Measured numbers, recorded floors and misses live only in [BENCHMARKS.md](../BENCHMARKS.md).
- **Startup order:** `cx.open_window` runs before prepared-image, EXIF or histogram work. `--cache-dir` loads manifest/mmap and header `inspect` on `background_executor()` and installs tiles on the UI thread, then reads EXIF via a background task; image-file opens (`PATH` / `peekaboo view`) already queue `pending_open` after window creation and decode on background workers; histograms remain lazy (only when the sidebar section is visible). The shell renders a loading state first and emits a single `peekaboo-startup <json>` stderr line with process-start-based `window_created_ms`, `first_render_ms`, `first_pixel_ms` and `prepared_ready_ms` (plus a fallback report after 2.5 s if a load fails so benchmark scripts never hang).
- **Per-platform target form:** every idle and 50 MP memory and startup target is recorded as an **absolute ceiling** plus a **framework-baseline floor** and **allowed app delta over that floor**. The floor is measured on the same binary, commit and profile via `--bench-bare-window` (an empty GPUI window with no shell state). `--gate` checks the baseline-relative deltas (which separate our code from OS window-server load) alongside absolute memory and 50 MP first-pixel ceilings; absolute window-visible ceilings are reported alongside.
- **Retired absolute ≤ 40 MB idle promise:** bare GPUI windows already cost ~92–102 MB steady `phys_footprint` on macOS Retina and ~68 MB working set on Windows before any app image data exists. The `≤ 40 MB` absolute idle target is formally retired as a gate (historical status entries remain as records of that time) and replaced by: idle absolute ceilings (macOS `phys_footprint` ≤ 140 MB, Windows working set ≤ 140 MB) plus idle-over-bare memory delta and window-visible-over-bare delta budgets, and 50 MP absolute total ceilings plus 50 MP-vs-idle window/first-pixel deltas. See [BENCHMARKS.md §Targets](../BENCHMARKS.md#targets-and-recorded-misses) for exact numbers.
- **Windows subsystem:** release `peekaboo-gui` sets `#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]` so launching from Explorer/file association does not flash a console. Debug builds stay console-attached. `peekaboo view` captures stderr via `Command::output()` pipes; Windows GUI-subsystem processes inherit redirected pipe handles from their parent, so stderr diagnostics still reach the CLI's structured error JSON (`gui_failure` test in `crates/peekaboo-cli/src/view.rs`).

## Amendment 2026-12-31 — shared-runner zoom tail budget and headless coverage (BENCH-07)

- Status: accepted. Amends only the **reporting treatment of anchored zoom p95/p99 on shared CI runners**; the ≤ 16 ms p95 product gate for 300 % pan on reference machines and all footprint / window-visible gates are unchanged. Evidence: [BENCHMARKS.md §BENCH-07](../BENCHMARKS.md#bench-07-headless-panzoom-coverage-and-windows-zoom-tail-budget-2026-12-31), raw reports [bench-05-windows.json](../benchmarks/bench-05-windows.json) and `docs/benchmarks/bench-07-headless-*.json`.
- **Why:** on `windows-latest` (Windows Server 2025, shared CI runner) the 108 MP prepared anchored-zoom sweep records `frame_p95_ms` / `frame_p99_ms` **25.0 / 25.0 ms** (`gate_pass: false`, commit `c8883c9`) and **20.91 / 27.50 ms** (`gate_pass: false`, commit `4646d6f`, CI run `52790791791`), both via `python3 benches/large_image.py --gui-binary target\release\peekaboo-gui.exe --runs 3 --secs 3`. The first run had `render_p95_ms` 23.01 ms, `upload_p95_ms` 14.98 ms, core zoom render p95 16.57 ms and interval p95 40.65 ms (9 hitches / 267 frames); the second had render p95 17.79 ms, upload p95 8.52 ms, core zoom render p95 21.131 ms, interval p95 48.25 ms and 65 hitches / 250 frames, and its pan sweep also missed at 16.90 / 23.68 ms (interval p95 42.82 ms). That runner's frame pacing is 40–48 ms even for pan (3.50 ms p95 at `c8883c9`), so its zoom tail is a shared-runner CPU signal rather than an isolated core-renderer regression; the macOS 108 MP GUI zoom passes at 11.94 ms p95 / 12.69 ms p99 with 0 hitches. On a loaded macOS host (load average 56.21, BENCH-06) the same 108 MP GUI zoom measured 20.17 ms p95 with render p95 15.22 ms, confirming host load as the dominant tail factor.
- **Amended treatment:** the ≤ 16 ms p95 gate stays the product criterion on physical reference machines and for 300 % pan everywhere. On shared `windows-latest` CI runners, anchored 108 MP zoom is reported with a separate **CI-runner regression budget of ≤ 30 ms p95** for alerting; `benches/frame.py --gate` continues to compare against 16 ms and `gate_pass: false` is preserved in the published JSON and docs rather than hidden or relabelled as a pass. A shared-runner zoom miss alone does not block merging, but a miss above 30 ms, or a ≤ 16 ms miss on a physical Windows reference machine, triggers the core zoom resampling review (INF-11 / ADR 0002).
- **Headless coverage:** Linux Xvfb has no display-link ticks (`frames: 0`, INF-08), so `benches/frame.py --headless-core` drives `PreparedImage::render_dirty` through `crates/peekaboo-core/examples/bench_headless_frame.rs` with the same synthetic pan/zoom drivers and reports `path: "headless-core-render"` and `coalescing: "not-applicable"`. This is an equivalent core render path, not a GPUI window measurement, and its 300 % pan p95 is gated at ≤ 16 ms (anchor zoom is reported, not gated, because it has no frame coalescing and repaints the full framebuffer on every step).

## Consequences

- We accept a young dependency (0.4.x). Mitigations: pin the exact version, keep the shell thin, and keep `core` framework-free.
- CPU rendering means our own framebuffer pipeline must be efficient: tiled decode, cached downscaled levels, and dirty-rect repaint instead of full redraws.
- No plugin or AI-generated UI runtime in the core binary. AI features remain opt-in sidecar processes.
- Until the spike runs, every memory and timing number in the docs is a design target, not a measurement. (The M0.5 spike has now run; see the gate result above and the spike report.)
