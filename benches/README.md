# Benchmarks

The measured numbers, targets and publication rules live in [../docs/BENCHMARKS.md](../docs/BENCHMARKS.md).

## Scripts

- `gen_fixture.py` — deterministic RGB PNG generator (Python standard library only). Small images (≤ 4 MP) use the per-pixel checker + gradient formula; larger images stream a deterministic tiled checker + gradient pattern so a > 100 MP fixture generates in under a second (`python3 benches/gen_fixture.py --width 12000 --height 9000 --out target/fixtures/12000x9000.png`). Fixtures above 100 MP are refused unless the output path is inside `target/` (never committed).
- `gen_prepared.py` — deterministic prepared tile directory (`manifest.json` + raw RGBA tiles + overview PNG) for GUI benchmarks, Python standard library only.
- `gui.ps1` — Windows GUI benchmark: launch → first visible window (Win32 `IsWindowVisible`), `first_pixel_ms` / `window_created_ms` parsed from the child's stderr `peekaboo-startup` line, and peak/steady working set (`GetProcessMemoryInfo`), emits JSON (including `milestone_complete` / `milestone_complete_runs` for the CI smoke gate); `-BareWindow` measures the bare GPUI floor, `-CacheDir` measures prepared tiles. Run locally or through `gui_smoke.py` on `windows-latest` CI (INF-07).
- `mem.ps1` — Windows peak working set (via `GetProcessMemoryInfo`) and wall time, emits JSON.
- `mem.sh` — macOS (`/usr/bin/time -l`) and Linux (`/usr/bin/time -v`) peak RSS and wall time, emits JSON (requires `python3`).
- `startup.py` — cross-platform window-visible and first-pixel-visible benchmark with interleaved `--bench-bare-window` floor and baseline-relative `--gate` checks (M1-23); see [../docs/BENCHMARKS.md](../docs/BENCHMARKS.md#targets-and-recorded-misses).
- `baseline.py` — freezes a version baseline (binary sizes, CLI/MCP scenarios, macOS GUI window-visible and `footprint`) into `docs/benchmarks/<label>.json`; see [../docs/BENCHMARKS.md](../docs/BENCHMARKS.md#version-baseline).
- `ceilings.json` — per-command, per-platform CLI peak-RSS ceilings, `binary_sizes_mib` release binary-size ceilings, and `gui_footprint_mb` GUI peak footprint / working-set ceilings enforced in CI.
- `check_ceilings.py` — runs `mem.sh` / `mem.ps1` on each command in `ceilings.json` and fails when a median peak RSS exceeds its ceiling; `--binary-sizes-only` checks all three release binaries against `binary_sizes_mib` instead (`--self-test` checks all three rejection paths without a binary). Used by the `memory-ceiling` and `check` jobs in `.github/workflows/ci.yml`.
- `gui_smoke.py` — cross-platform GUI smoke gate (INF-07): generates (or accepts) a deterministic prepared tile directory, launches `peekaboo-gui --cache-dir ... --no-cache`, requires `milestone_complete: true` in the `peekaboo-startup` stderr line and checks peak footprint against `gui_footprint_mb` (`footprint -p` on macOS, `VmHWM` on Linux, `gui.ps1` peak working set on Windows). Run by the `check` job on all three platforms; `--self-test` checks the ceiling rejection paths without a GUI binary.
- `frame.py` — cross-platform GUI pan / zoom benchmark for the coalesced upload path (M1-22 / ZOOM-01 / INF-08): runs `peekaboo-gui --bench-pan` or `--bench-zoom` over a deterministic prepared fixture with isolated preferences, and emits median allocation/uploaded bytes per second plus frame/render/upload/interval p95 and p99 and a `hitch_count` of frame intervals > 33 ms (BENCH-04: `--no-coalesce` gives the A/B baseline; p99/hitches are reported for regression visibility only; `--gate` still checks the ADR ≤ 16 ms p95 frame-time gate; zero-frame runs fail loudly instead of reporting a false pass). It parses the JSON emitted by the GUI binary itself, so no platform-specific `frame.rs` is needed: the same script covers macOS (`python3 benches/frame.py --binary target/release/peekaboo-gui --runs 3 --secs 3 --gate`), Windows (`python benches/frame.py --binary target\release\peekaboo-gui.exe --runs 3 --secs 3 --gate`) and Linux under Xvfb (`xvfb-run -a python3 benches/frame.py --binary target/release/peekaboo-gui --runs 3 --secs 3 --gate`) — `gui.ps1` measures startup and working set only, not pan frame timing. On a locked macOS screen or headless Xvfb without display-link/vsync ticks the GUI cannot collect continuous pan frames, so the script fails loudly; use the headless core sweep `cargo run --release -p peekaboo-core --example bench_zoom -- target/fixtures/prepared-pan 3` to measure the same `Viewport::zoom_at` + `PreparedImage::render_dirty` path without a window.
- `large_image.py` — very large image (> 100 MP) benchmark runner (BENCH-05): generates the deterministic 12000×9000 (108 MP) PNG fixture and prepared directory under `target/fixtures/`, runs the headless core harness `crates/peekaboo-core/examples/bench_large.rs` (cold first frame via `ingest_first_frame`, tile preparation, core pan / zoom render p50/p95/p99) with process peak RSS captured through `mem.sh` / `mem.ps1`, and optionally the release GUI (`--gui-binary`): first-pixel and peak footprint / working set on the prepared fixture plus GUI pan and zoom frame p95/p99 via `frame.py`. Emits one JSON report including the commands used: `cargo build --release -p peekaboo-core --example bench_large && python3 benches/large_image.py --gui-binary target/release/peekaboo-gui --runs 3 --secs 3 --out docs/benchmarks/bench-05-large.json`.

## Version baseline workflow

```bash
cargo build --release --workspace
python3 benches/baseline.py --label v0.1.0 --runs 5
```

Commit the generated `docs/benchmarks/v0.1.0.json`, add the subsection under "Version baselines" in [../docs/BENCHMARKS.md](../docs/BENCHMARKS.md), and append any performance change of the version to the optimization log there.

## Example (PowerShell / Bash)

```powershell
python benches/gen_fixture.py --width 1024 --height 1024 --out target/fixtures/1024.png
cargo build --release --bin peekaboo
pwsh benches/mem.ps1 -Binary target/release/peekaboo.exe -Runs 9 -ProgramArgs info,target/fixtures/1024.png
```

```bash
python3 benches/gen_fixture.py --width 1024 --height 1024 --out target/fixtures/1024.png
cargo build --release --bin peekaboo
benches/mem.sh --runs 9 target/release/peekaboo info target/fixtures/1024.png
```

Honest numbers beat marketing copy: report external interference (security software, background load, display adapter) rather than dropping outliers silently.
