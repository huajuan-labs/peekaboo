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

## What it does

Opens a minimal 800×600 window with a centred label — no image, no assets — and stays open until
killed. It is the baseline for time-to-window and idle footprint (M05B-01). Full-screen Retina
framebuffer work is M05B-02.

## Reproduce

```bash
cargo build --locked --release
swiftc -O ../m05-cpui/tools/measure_window_visible.swift -o target/measure_window_visible

# process start -> window visible (5 runs)
./target/measure_window_visible ./target/release/m05b-gpui

# idle footprint
./target/release/m05b-gpui & pid=$!
sleep 1.5
footprint -p $pid
kill $pid
```
