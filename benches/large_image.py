#!/usr/bin/env python3
"""Very large image (>100 MP) benchmark runner (BENCH-05).

Runs the deterministic 12000x9000 (108 MP) fixture through:
  * the headless core harness (`crates/peekaboo-core/examples/bench_large.rs`): cold
    first frame (`ingest_first_frame`), tile preparation and core pan / zoom render p95/p99,
    with process peak RSS captured through `mem.sh` / `mem.ps1`;
  * optionally the release GUI: startup first-pixel and peak footprint / working set on a
    deterministic 12000x9000 prepared directory (`gen_prepared.py`), plus GUI pan and zoom
    frame p95/p99 from `frame.py` (the ADR 0001 <= 16 ms gate stays on p95).

Python standard library only. Writes an aggregated JSON report with the commands used.

Usage:
    cargo build --release -p peekaboo-core --example bench_large
    python3 benches/large_image.py --gui-binary target/release/peekaboo-gui \
        --runs 3 --secs 3 --out docs/benchmarks/bench-05-large.json
"""
import argparse
import json
import platform
import statistics
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCHES = ROOT / "benches"
DEFAULT_FIXTURE = ROOT / "target" / "fixtures" / "12000x9000.png"
DEFAULT_PREPARED = ROOT / "target" / "fixtures" / "prepared12000x9000"
DEFAULT_CORE = ROOT / "target" / "release" / "examples" / "bench_large"
LARGE_WIDTH = 12000
LARGE_HEIGHT = 9000
LARGE_PIXELS = LARGE_WIDTH * LARGE_HEIGHT


def png_dimensions(path: Path) -> tuple[int, int]:
    with open(path, "rb") as fh:
        header = fh.read(24)
    if (
        len(header) < 24
        or header[:8] != b"\x89PNG\r\n\x1a\n"
        or header[12:16] != b"IHDR"
    ):
        raise SystemExit(f"not a PNG fixture: {path}")
    return struct.unpack(">II", header[16:24])


def ensure_fixture(path: Path) -> tuple[int, int]:
    if not path.is_file():
        subprocess.run(
            [
                sys.executable,
                str(BENCHES / "gen_fixture.py"),
                "--width",
                str(LARGE_WIDTH),
                "--height",
                str(LARGE_HEIGHT),
                "--out",
                str(path),
            ],
            cwd=ROOT,
            check=True,
        )
    dims = png_dimensions(path)
    if dims != (LARGE_WIDTH, LARGE_HEIGHT):
        raise SystemExit(f"fixture is {dims[0]}x{dims[1]}, expected {LARGE_WIDTH}x{LARGE_HEIGHT}")
    return dims


def ensure_prepared(path: Path) -> Path:
    if not (path / "manifest.json").is_file():
        subprocess.run(
            [
                sys.executable,
                str(BENCHES / "gen_prepared.py"),
                "--width",
                str(LARGE_WIDTH),
                "--height",
                str(LARGE_HEIGHT),
                "--out",
                str(path),
            ],
            cwd=ROOT,
            check=True,
        )
    return path


def _ps_quote(value: str) -> str:
    return "'" + value.replace("'", "''") + "'"


def run_core(example: Path, fixture: Path, runs: int, secs: int, tmp: Path, system: str) -> dict:
    core_out = tmp / "core.json"
    program_args = [
        str(fixture),
        "--runs",
        str(runs),
        "--secs",
        str(secs),
        "--out",
        str(core_out),
    ]
    if system in ("Darwin", "Linux"):
        cmd = ["bash", str(BENCHES / "mem.sh"), "--runs", "1", str(example), *program_args]
        metric = "maximum resident set size"
    elif system == "Windows":
        # PowerShell parameter names are case-insensitive and accept a `--` prefix, so a
        # bare `--runs` would be bound to mem.ps1's own `-Runs` parameter. Pass the
        # harness flags as an explicit string array through `-ProgramArgs` instead.
        program_array = ",".join(_ps_quote(arg) for arg in program_args)
        script = (
            f"& {_ps_quote(str(BENCHES / 'mem.ps1'))} -Binary {_ps_quote(str(example))} "
            f"-Runs 1 -ProgramArgs @({program_array})"
        )
        cmd = ["pwsh", "-NoProfile", "-Command", script]
        metric = "peak working set"
    else:
        raise SystemExit(f"unsupported platform for core benchmark: {system}")
    proc = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True)
    if proc.returncode != 0:
        raise SystemExit(f"core benchmark failed:\n{proc.stderr.strip() or proc.stdout.strip()}")
    summary = json.loads(proc.stdout.lstrip("\ufeff").strip())
    report = json.loads(core_out.read_text(encoding="utf-8"))
    report["peak_rss_mb"] = summary.get("peak_rss_mb_median")
    report["peak_rss_metric"] = metric
    report["command"] = " ".join(cmd) if system != "Windows" else script
    return report


def _median(values: list[float]) -> float | None:
    return round(statistics.median(values), 2) if values else None


def run_gui_startup(gui: Path, prepared: Path, runs: int, system: str) -> dict:
    sys.path.insert(0, str(BENCHES))
    import gui_smoke  # noqa: E402

    if system == "Windows":
        result = gui_smoke.run_windows(gui, prepared, runs, 1500, 12000, None)
        result.pop("raw", None)
        if result.get("milestone_complete"):
            result.pop("stderr_tail", None)
        return result
    if system not in ("Darwin", "Linux"):
        raise SystemExit(f"unsupported platform for GUI startup: {system}")
    samples = [gui_smoke.run_unix(gui, prepared, system, 1500, 12000, None) for _ in range(runs)]
    pixels = [float(s["first_pixel_ms"]) for s in samples if s.get("first_pixel_ms") is not None]
    steady = [float(s["steady_mb"]) for s in samples if s.get("steady_mb") is not None]
    peaks = [float(s["peak_mb"]) for s in samples if s.get("peak_mb") is not None]
    result = {
        "milestone_complete": all(s["milestone_complete"] for s in samples),
        "runs": runs,
        "first_pixel_ms": _median(pixels),
        "first_pixel_ms_runs": pixels,
        "steady_mb": _median(steady),
        "steady_mb_runs": steady,
        "peak_mb": _median(peaks),
        "peak_mb_runs": peaks,
        "metric": samples[0]["metric"],
    }
    if not result["milestone_complete"]:
        result["stderr_tail"] = samples[-1].get("stderr_tail")
    return result


def run_frame(gui: Path, prepared: Path, mode: str, runs: int, secs: int, tmp: Path) -> dict:
    out = tmp / f"frame-{mode}.json"
    cmd = [
        sys.executable,
        str(BENCHES / "frame.py"),
        "--binary",
        str(gui),
        "--cache-dir",
        str(prepared),
        "--mode",
        mode,
        "--runs",
        str(runs),
        "--secs",
        str(secs),
        "--gate",
        "--out",
        str(out),
    ]
    proc = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True)
    if not out.is_file():
        return {
            "status": "unavailable",
            "error": (proc.stderr or proc.stdout).strip()[-1200:],
            "command": " ".join(cmd),
        }
    report = json.loads(out.read_text(encoding="utf-8"))
    report.pop("runs_detail", None)
    report["command"] = " ".join(cmd)
    return report


def git_commit() -> str:
    try:
        return subprocess.check_output(
            ["git", "-C", str(ROOT), "rev-parse", "--short", "HEAD"], text=True
        ).strip()
    except Exception:
        return "unknown"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixture", type=Path, default=DEFAULT_FIXTURE)
    parser.add_argument("--prepared-dir", type=Path, default=DEFAULT_PREPARED)
    parser.add_argument("--core-example", type=Path, default=DEFAULT_CORE)
    parser.add_argument("--gui-binary", type=Path, help="release peekaboo-gui binary (optional)")
    parser.add_argument("--runs", type=int, default=3, help="cold runs / GUI runs (default 3)")
    parser.add_argument("--secs", type=int, default=3, help="pan and zoom seconds per run (default 3)")
    parser.add_argument("--skip-core", action="store_true")
    parser.add_argument("--skip-gui", action="store_true")
    parser.add_argument("--out", type=Path, help="write the aggregated JSON report here")
    args = parser.parse_args()
    if args.runs < 1 or args.secs < 1:
        parser.error("--runs and --secs must be positive")
    system = platform.system()
    example = args.core_example
    if system == "Windows" and example.suffix != ".exe":
        example = example.with_suffix(".exe")

    fixture = args.fixture.resolve()
    dims = ensure_fixture(fixture)
    if dims[0] * dims[1] <= 100_000_000:
        raise SystemExit(f"fixture must exceed 100 MP, got {dims[0]}x{dims[1]}")

    with tempfile.TemporaryDirectory(prefix="peekaboo-large-") as tmp_dir:
        tmp = Path(tmp_dir)
        core_report = None
        if not args.skip_core:
            if not example.is_file():
                raise SystemExit(
                    f"core example binary not found: {example}\n"
                    "build it with: cargo build --release -p peekaboo-core --example bench_large"
                )
            core_report = run_core(example, fixture, args.runs, args.secs, tmp, system)

        gui_report = None
        if args.gui_binary and not args.skip_gui:
            gui = args.gui_binary.resolve()
            if not gui.is_file():
                raise SystemExit(f"GUI binary not found: {gui}")
            prepared = ensure_prepared(args.prepared_dir.resolve())
            gui_report = {
                "prepared_dir": str(prepared),
                "startup": run_gui_startup(gui, prepared, args.runs, system),
                "pan": run_frame(gui, prepared, "pan", args.runs, args.secs, tmp),
                "zoom": run_frame(gui, prepared, "zoom", args.runs, args.secs, tmp),
            }

    report = {
        "schema_version": 1,
        "requirement": "BENCH-05",
        "date_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "commit": git_commit(),
        "platform": f"{system} {platform.release()} ({platform.machine()})",
        "fixture": {
            "path": str(fixture),
            "width": dims[0],
            "height": dims[1],
            "megapixels": round(dims[0] * dims[1] / 1_000_000, 2),
            "bytes": fixture.stat().st_size,
        },
        "core": core_report,
        "gui": gui_report,
    }
    text = json.dumps(report, indent=2, ensure_ascii=False)
    print(text)
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(text + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
