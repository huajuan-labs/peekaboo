# M0.5b — GPUI baseline spike

Standalone crate (own `[workspace]`) pinned to `gpui = "=0.2.2"`. It lives outside the main
workspace so GPUI API churn cannot break `core` / `cli` / `mcp` / `app`.

See [`docs/spikes/m0.5b-report.md`](../../docs/spikes/m0.5b-report.md) for measured numbers.

## Why 0.2.2 and `runtime_shaders`

- `gpui 0.3.0` uses unstable std features (`cold_path`, `drop_guard`) and does not build on the
  installed stable toolchain; 0.2.2 is the newest release that builds on stable Rust 1.94.1.
- GPUI's default build runs `xcrun metal` to compile `shaders.metal`, which needs Xcode's Metal
  Toolchain component. With `runtime_shaders` the shader is compiled through the Metal API at
  startup instead, so Command Line Tools are enough. First launch after a build is slower (~1.3 s).

## Binaries

- `m05b-gpui` — minimal 800×600 window with a centred label (no image, no assets): baseline for
  time-to-window and idle footprint (M05B-01).
- `gpui_fullscreen` — titlebar-less full-display window (1512×982 pt = 3024×1964 px) drawing a
  deterministic 3024×1842 RGBA framebuffer through `img()` (`RenderImage`): footprint breakdown of
  shell surfaces vs framebuffer (M05B-02). GPUI 0.2.2 has no borderless full-screen window and
  `toggle_fullscreen()` does not enter macOS full screen here, so this is the closest equivalent to
  CPUI's `Fullscreen::Borderless`.
- `gpui_viewer` — the M0.5 canvas / tile cache / viewport ported to the GPUI shell (M05B-04).
  The library (`src/lib.rs`) holds the ported, UI-free modules `canvas.rs`, `prep.rs` and
  `viewport.rs`; the shell only displays our software framebuffer (`RenderImage` + `img()`) and
  forwards input.

## gpui_viewer

CLI mirrors the CPUI spike so the same assets and benchmark commands work:

```bash
# generate + prepare the synthetic 50 MP fixture (offline, separate process)
./target/release/gpui_viewer --gen-jpeg target/bench-assets/synthetic50mp.jpg
./target/release/gpui_viewer --prepare target/bench-assets/synthetic50mp.jpg --cache-dir target/bench-assets

# interactive viewer (drag = pan, wheel = zoom at pointer, arrows = pan, F1 fit, F2 300 %, Esc quit)
./target/release/gpui_viewer --cache-dir target/bench-assets

# automated pan benchmark (full-display window, 300 measured frames after 30 warmup)
./target/release/gpui_viewer --bench --zoom 3 --cache-dir target/bench-assets \
  --frames 300 --warmup 30 --out target/bench-assets/results/gpui-z3.json
```

The frame loop uses `window.request_animation_frame()` (one software render + one RGBA→BGRA swap +
new `RenderImage` per frame). The benchmark report separates `render_ms_*` (our software renderer
into the framebuffer), `upload_ms_*` (BGRA swap + `RenderImage` construction) and
`frame_interval_ms_*` (wall clock between consecutive measured frames, which includes GPUI's GPU
texture upload and present).

Rendering-bug regressions kept from the CPUI spike (`cargo test --lib`):

- `viewport::fit_zoom_tests::fit_zoom_uses_laid_out_rect_and_never_sticks_at_the_clamp` — fit zoom
  comes from the laid-out rect, not the frame-1 zero-size rect that clamped it to 0.02.
- `canvas::tests::no_seams_between_tiles_at_fractional_offsets` — no background pixel between tiles
  at fractional pan offsets (1 px seam bug).
- `canvas::tests::visible_tiles_larger_than_quota_are_all_drawn` — 4 visible tiles in a 2-tile quota
  all get drawn (`with_tile` load→draw, no eviction-before-draw holes).

## Reproduce (baselines and full-display window)

```bash
cargo build --locked --release
swiftc -O ../m05-cpui/tools/measure_window_visible.swift -o target/measure_window_visible

# M05B-01: process start -> window visible (5 runs)
./target/measure_window_visible ./target/release/m05b-gpui

# M05B-01: idle footprint
./target/release/m05b-gpui & pid=$!
sleep 1.5
footprint -p $pid
kill $pid

# M05B-02: full-display window with framebuffer
./target/measure_window_visible ./target/release/gpui_fullscreen
./target/release/gpui_fullscreen & pid=$!
sleep 3
footprint -p $pid
vmmap --summary $pid
kill $pid
```
