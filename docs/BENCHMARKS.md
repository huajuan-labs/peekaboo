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

For peak values use `GetProcessMemoryInfo` or ETW tracing.

## Measured so far

| Date | Commit | Platform | What | Result |
| --- | --- | --- | --- | --- |
| 2026-12-23 | 1cd9872 | macOS, release build | binary size | 848 KB |
| 2026-12-23 | 1cd9872 | macOS, release build | `info` on a 1024×1024 PNG, peak RSS | 2.4 MB |
| 2026-12-23 | 1cd9872 | macOS, release build | `info` wall time | 0.28 s |

These cover the CLI only. **No GUI number exists yet** — the shell decision in [ADR 0001](adr/0001-ui-stack-and-architecture.md) is still gated on the M0.5 spike.

## Targets (not measured)

| Metric | Target |
| --- | --- |
| Idle window, no image loaded | ≤ 40 MB |
| Default memory profile, total | ≤ 140 MB |
| Peak with a 50 MP JPEG | ≤ 150 MB |
| Cold start to first frame | < 200 ms |
| p95 frame time, panning at 300 % zoom | ≤ 16 ms |
| 100k thumbnail scroll | < 80 MB |

## Publishing numbers

1. Record platform, commit, build profile and the exact command.
2. Add a row to "Measured so far"; leave the target table alone.
3. If a measurement contradicts a target, say so in the README status line rather than adjusting the target.
