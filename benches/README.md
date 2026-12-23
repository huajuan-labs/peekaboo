# Benchmarks

The measured numbers, targets and publication rules live in [../docs/BENCHMARKS.md](../docs/BENCHMARKS.md).

## Scripts

- `gen_fixture.py` — deterministic RGB PNG generator (Python standard library only).
- `gen_prepared.py` — deterministic prepared tile directory (`manifest.json` + raw RGBA tiles + overview PNG) for GUI benchmarks, Python standard library only.
- `gui.ps1` — Windows GUI benchmark: launch → first visible window (Win32 `IsWindowVisible`) and peak/steady working set (`GetProcessMemoryInfo`), emits JSON. Run locally on a Windows machine; no CI runner is used for GUI numbers.
- `mem.ps1` — Windows peak working set (via `GetProcessMemoryInfo`) and wall time, emits JSON.
- `mem.sh` — macOS (`/usr/bin/time -l`) and Linux (`/usr/bin/time -v`) peak RSS and wall time, emits JSON (requires `python3`).
- `baseline.py` — freezes a version baseline (binary sizes, CLI/MCP scenarios, macOS GUI window-visible and `footprint`) into `docs/benchmarks/<label>.json`; see [../docs/BENCHMARKS.md](../docs/BENCHMARKS.md#version-baseline).
- `ceilings.json` — per-command, per-platform CLI peak-RSS ceilings enforced in CI.
- `check_ceilings.py` — runs `mem.sh` / `mem.ps1` on each command in `ceilings.json` and fails when a median peak RSS exceeds its ceiling (`--self-test` checks the rejection logic without a binary); used by the `memory-ceiling` job in `.github/workflows/ci.yml`.
- `frame.rs` — planned frame-time instrumentation for the GUI (M1+); the M0.5 spike instruments frames directly inside the spike crate.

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
