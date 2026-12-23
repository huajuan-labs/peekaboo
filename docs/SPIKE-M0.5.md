# M0.5 — CPUI shell spike

Purpose: decide whether CPUI can host the image canvas, before M1 commits to it. The gate criteria come from [ADR 0001](adr/0001-ui-stack-and-architecture.md).

## The question

Can a CPUI window, with our own software framebuffer painted through CPUI's canvas / custom-drawing component, pan a 50 MP JPEG at 300 % zoom within 16 ms p95 on a Retina display, while staying under 60 MB?

## Setup

- Throwaway crate at `spikes/m05-cpui/`, outside the main crate. Delete its `target/` afterwards; keep only the report.
- Dependencies: `cpui = "0.4.3"` (pin the exact version) and `image` for decoding.
- Rust ≥ 1.89 (CPUI's stated minimum); we develop on 1.94.1.

## Steps

1. Build CPUI's hello example; record the time from process start to a visible window.
2. Draw a synthetic pattern into our own RGB framebuffer and paint it through CPUI's canvas / custom-drawing component; confirm drag, scroll and key events arrive as expected.
3. Load a 50 MP JPEG, produce a scaled overview plus a 1:1 region, then pan at 300 % zoom.
4. Instrument every frame with `std::time::Instant`, log frame times, compute p95.
5. Measure peak footprint with `/usr/bin/time -l` and the Activity Monitor Memory column.
6. Confirm the crate builds on `ubuntu-latest`, `windows-latest` and `macos-latest` (CI or local).

## Test scene

A 50 MP JPEG (roughly 8688 × 5792). If no photo that large is available, upscale one with `sips -z` on macOS or generate a synthetic JPEG; state which was used in the report.

## Pass criteria

| Criterion | Threshold |
| --- | --- |
| p95 frame time, panning at 300 % zoom | ≤ 16 ms |
| footprint with the image loaded at 1:1 | ≤ 60 MB |
| process start → window visible | ≤ 150 ms |
| builds on ubuntu-latest / windows-latest / macos-latest | green |

Any failure means the shell switches to GPUI, per ADR 0001. `core`, `cli` and `mcp` are unaffected either way. The footprint criterion was later amended to baseline-relative (ADR 0001, 2026-12-23 / 2026-12-23b) because both shells exceed 60 MB on Retina swapchain surfaces alone.

## Outcome (2026-12-23)

The gate **failed on macOS Retina** (1:1 footprint 118.6 MiB, window visible 253–318 ms; pan p95 3.83 ms passed). Per ADR 0001 the shell switched to **GPUI**, which the M0.5b spike confirmed: baseline ([m0.5b-report](spikes/m0.5b-report.md)), canvas/tile-cache port, and the gate re-run ([m0.5-report §M0.5b GPUI gate re-run](spikes/m0.5-report.md#m05b-gpui-gate-re-run-m05b-05): frame p95 4.14 ms PASS, image working set 12 MB PASS, 1:1 251 MB peak / 240 MB steady, window visible 183 ms FAIL — open).

## Deliverable

`docs/spikes/m0.5-report.md` containing: environment (OS, CPU, display), CPUI version, the measured numbers, the verdict, and follow-ups. Then update the ADR status from "gated" to "confirmed" or "switched to GPUI".

## Regenerating the spike assets

All generated assets (`spikes/m05-cpui/target/`, including `bench-assets/` and `bench-assets-real50mp/`, and the downloaded real photo) are git-ignored and were deleted after the numbers were reviewed (M05-09). To reproduce the measurements:

```bash
cd spikes/m05-cpui
cargo build --release --bins

# Synthetic 50 MP scene (8688x5792, quality 85) -> tiles + overview
./target/release/m05-cpui --gen-jpeg target/bench-assets/synthetic50mp.jpg --cache-dir target/bench-assets
./target/release/m05-cpui --prepare target/bench-assets/synthetic50mp.jpg --cache-dir target/bench-assets

# 300 % pan benchmark (5 runs for medians; use --zoom 1 for 1:1)
/usr/bin/time -l ./target/release/m05-cpui --bench --fullscreen --zoom 3 \
  --cache-dir target/bench-assets --frames 300 --warmup 30 --out target/bench-assets/report-3x.json

# Static 1:1 loaded footprint (no measured frames, warm-up only)
/usr/bin/time -l ./target/release/m05-cpui --bench --fullscreen --zoom 1 \
  --cache-dir target/bench-assets --frames 0 --warmup 300 --out target/bench-assets/report-1x-static.json

# Real 50 MP camera JPEG (M05-05/M05-06): Wikimedia Commons, Gilles Laurent, CC BY-SA 4.0
mkdir -p target/fixtures
curl -sSL "https://upload.wikimedia.org/wikipedia/commons/d/dc/006_Wild_Baby_Alpine_Chamois_Creux_du_Van_and_Swiss_Alps_Sunset_colors_Photo_by_Giles_Laurent.jpg" \
  -A "PeekabooBench/0.1 (local benchmark)" -o target/fixtures/real50mp-chamois.jpg
./target/release/m05-cpui --prepare ../../target/fixtures/real50mp-chamois.jpg --cache-dir target/bench-assets-real50mp
/usr/bin/time -l ./target/release/m05-cpui --bench --fullscreen --zoom 1 \
  --cache-dir target/bench-assets-real50mp --frames 300 --warmup 30 --out target/bench-assets-real50mp/report-1x.json

# Clean up again when done
rm -rf target ../../target/bench-assets ../../target/fixtures/real50mp-chamois.jpg
```

The same commands (with the synthetic scene) are in `spikes/m05-cpui/README.md`. The Windows
`run-bench.ps1` flow is documented there as well.

## Risks during the spike

- **Disk.** A CPUI debug build can consume 1.5–3 GB. Stop and remove `target/` if free space drops below 500 MB.
- **API churn.** CPUI is 0.4.x; record the exact version and keep the spike code out of the main crate so a later upgrade cannot break `main`.
- **Scope creep.** The spike measures one thing — canvas performance and memory. Menus, dialogs and theming are M1 work.
