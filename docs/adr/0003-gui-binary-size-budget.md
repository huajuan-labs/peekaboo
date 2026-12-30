# ADR 0003 — GUI release binary size budget re-baselined to measured platform floors

- Date: 2026-12-30
- Status: accepted
- Related: [ADR 0001](0001-ui-stack-and-architecture.md), [BENCHMARKS.md](../BENCHMARKS.md), `benches/ceilings.json`, M1-33, M1-35

## Context

The M1-33 product target for the GUI binary was ≤ 4.0 MiB, set when the v0.1.0 shell measured 3.61 MiB. The shell then grew through v0.2.0 (print panel, export encoder paths, inspection toolkit, A/B comparison, settings and shared view state) with the same release profile (`opt-level = "z"`, `lto = "fat"`, `panic = "abort"`, `codegen-units = 1`, `strip = true`).

Measured on the Windows reference machine at commit `a3dab2f` (x86_64-pc-windows-gnu, rustc 1.100.1, `cargo build --release -p peekaboo-app --locked`): **7.42 MiB (7,782,400 bytes)**. The binary is already stripped; `.text` is about 5.6 MiB. The latest recorded macOS measurement is **5.53 MiB** (M1-29). Both exceed the ≤ 4.0 MiB target while remaining inside the existing CI ceilings (Windows 8.0, Darwin 6.5, Linux 15.0).

## Decision

1. The product target for `peekaboo-gui` is re-baselined from ≤ 4.0 MiB to the measured platform floors plus a small regression margin: **Windows ≤ 8.0 MiB, macOS ≤ 6.5 MiB, Linux ≤ 15.0 MiB**, matching `benches/ceilings.json`.
2. CLI and MCP binary targets are unchanged.
3. The CI binary-size gate stays enforced on every platform; growth past a ceiling must be fixed or this ADR amended with new measurements first. Further size work may continue opportunistically but is not a release blocker below these ceilings.

## Consequences

- M1-35 is closed by the formal re-baseline rather than by an undocumented target move; docs/BENCHMARKS.md records the Windows 7.42 MiB and macOS 5.53 MiB measurements.
- `benches/ceilings.json` remains the single CI gate and now cites this ADR as its product-target source.
- Revisit if the GPUI dependency or renderer stack changes enough to move the floor by more than the margin.
