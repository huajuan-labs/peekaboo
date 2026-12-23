# M0.5 — CPUI shell spike

Standalone crate (own `[workspace]`) pinned to `cpui = "=0.4.3"`. It lives outside the main
workspace on purpose so CPUI API churn cannot break `core` / `cli` / `mcp` / `app`.

See [`docs/spikes/m0.5-report.md`](../../docs/spikes/m0.5-report.md) for measured numbers and the gate verdict.

## Architecture

- **Offline preparation (`--prepare`)** runs in its own short-lived process: decodes the 50 MP JPEG once,
  writes `512×512` raw RGBA tiles, an `1/8` overview PNG and `manifest.json`, then exits. The GUI process
  never holds a full decoded 50 MP image in memory.
- **GUI process** loads only the overview RGBA (~3 MiB) into RAM and a **32 MiB hard-quota LRU tile cache**.
  - Below `0.6` logical zoom it samples the overview (with letterbox margins outside the image).
  - At `0.6` and above it samples full-resolution tiles per visible tile, drawing **one tile at a time**
    inside `TileCache::with_tile` so tiles evicted later in the frame can never leave blank holes.
- Rendering target is our own physical-pixel RGBA framebuffer, painted into CPUI via `custom_area` +
  `Frame::pixels` (`.revision(revision)`), keeping `App::paint` free of state mutation.

## Controls (non-bench window mode)

- Mouse drag: pan (pointer delta moves image)
- Wheel: zoom anchored at pointer
- Arrow keys: pan; `F1` fit; `F2` 300%; `Esc` quit

## Reproduce

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release --bins

# 1) Generate deterministic synthetic 8688x5792 JPEG (quality 85)
./target/release/m05-cpui --gen-jpeg target/bench-assets/synthetic50mp.jpg --cache-dir target/bench-assets

# 2) Offline decode -> tiles + overview (measure peak RSS of this step separately)
./target/release/m05-cpui --prepare target/bench-assets/synthetic50mp.jpg --cache-dir target/bench-assets

# 3) Automated full-screen pan benchmark (300 measured frames after 30 warmup frames)
./target/release/m05-cpui --bench --fullscreen --zoom 3 --cache-dir target/bench-assets \
  --frames 300 --warmup 30 --out target/bench-assets/report-3x.json

# 4) Baseline empty window
./target/release/hello_cpui
```

On Windows, `run-bench.ps1` launches the binary, polls `IsWindowVisible` (10 ms interval) for external
time-to-window-visible, samples peak Working Set / Private Bytes, and merges the app's internal JSON:

```powershell
.\run-bench.ps1 -ExePath .\target\release\m05-cpui.exe `
  -AppArgs @('--bench','--fullscreen','--zoom','3','--cache-dir','target/bench-assets','--frames','300','--warmup','30','--out','target/bench-assets/report.json') `
  -ReportPath .\target\bench-assets\report.json
```

Note: `run-bench.ps1` uses `Start-Process -ArgumentList`, so keep argument paths free of spaces. Pass large
generated files and `target/` are git-ignored and should be deleted after the spike review.

## Clean up / regenerate

The generated assets (`spikes/m05-cpui/target/`, `target/bench-assets/`, the real 50 MP fixture) are
git-ignored and were deleted after the numbers were reviewed (M05-09). The commands above regenerate
the synthetic scene; the real-photo download URL and the 1:1/300 % benchmark commands are listed in
[`docs/SPIKE-M0.5.md`](../../docs/SPIKE-M0.5.md#regenerating-the-spike-assets). After a run:

```bash
rm -rf spikes/m05-cpui/target target/bench-assets target/fixtures/real50mp-chamois.jpg
```

## CI

`.github/workflows/spike-m05.yml` runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
headless unit tests and `cargo build --release --bins` on `ubuntu-latest`, `windows-latest` and `macos-latest`
(also triggerable manually via `workflow_dispatch`). No display or window server is needed for CI.
