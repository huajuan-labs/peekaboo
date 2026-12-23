# Benchmarks

The measured numbers, targets and publication rules live in [../docs/BENCHMARKS.md](../docs/BENCHMARKS.md).

## Scripts

- `gen_fixture.py` — deterministic RGB PNG generator (Python standard library only).
- `mem.ps1` — Windows peak working set (via `GetProcessMemoryInfo`) and wall time, emits JSON.
- `mem.sh` — macOS (`/usr/bin/time -l`) and Linux (`/usr/bin/time -v`) peak RSS and wall time, emits JSON (requires `python3`).
- `frame.rs` — planned frame-time instrumentation for the GUI (M1+); the M0.5 spike instruments frames directly inside the spike crate.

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
