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

Any failure means the shell switches to GPUI, per ADR 0001. `core`, `cli` and `mcp` are unaffected either way.

## Deliverable

`docs/spikes/m0.5-report.md` containing: environment (OS, CPU, display), CPUI version, the measured numbers, the verdict, and follow-ups. Then update the ADR status from "gated" to "confirmed" or "switched to GPUI".

## Risks during the spike

- **Disk.** A CPUI debug build can consume 1.5–3 GB. Stop and remove `target/` if free space drops below 500 MB.
- **API churn.** CPUI is 0.4.x; record the exact version and keep the spike code out of the main crate so a later upgrade cannot break `main`.
- **Scope creep.** The spike measures one thing — canvas performance and memory. Menus, dialogs and theming are M1 work.
