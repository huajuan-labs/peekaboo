#!/usr/bin/env python3
"""Cross-platform window-visible and first-pixel-visible startup benchmark (M1-23).

Reports, for a release `peekaboo-gui` binary and with isolated preferences:
  * same-build bare GPUI window floor (`--bench-bare-window`), both external
    window-visible time and steady footprint / working set;
  * idle viewer window-visible and first-pixel-visible times;
  * 50 MP prepared-tile window-visible and first-pixel-visible times plus memory.

macOS uses `spikes/m05-cpui/tools/measure_window_visible.swift` (CGWindowList
external window-visible) and `footprint -p` for phys_footprint. Windows drives
`benches/gui.ps1` (Win32 IsWindowVisible external window-visible and working set,
plus the child's stderr `peekaboo-startup` lines).

`--gate` checks the baseline-relative gates in TARGETS: paired medians of the
in-process `window_created_ms` deltas (idle − bare, 50 MP − idle), the 50 MP
`first_pixel_ms` ceiling and delta over idle, and memory ceilings/deltas.
External OS `visible_ms` ceilings are reported alongside (not gated) because
window-server stalls on a loaded host cannot be attributed to app code. Python
standard library only.
"""

import argparse
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# Targets recorded in docs/BENCHMARKS.md and ADR 0001 Amendment 2026-12-26.
# Baseline-relative gates are enforced by --gate; absolute ceilings are reported.
TARGETS = {
    "macOS": {
        "window_absolute_ceiling_ms": {"idle": 200.0, "mp50": 230.0},
        "idle_window_created_delta_over_bare_ms_max": 50.0,
        "mp50_window_created_delta_over_idle_ms_max": 50.0,
        "mp50_first_pixel_ms_ceiling": 800.0,
        "mp50_first_pixel_delta_over_idle_ms_max": 500.0,
        "idle_footprint_absolute_ceiling_mb": 140.0,
        "idle_delta_over_bare_mb_max": 40.0,
        "mp50_steady_ceiling_mb": 275.0,
        "mp50_peak_ceiling_mb": 299.0,
    },
    "Windows": {
        "window_absolute_ceiling_ms": {"idle": 200.0, "mp50": 230.0},
        "idle_window_created_delta_over_bare_ms_max": 50.0,
        "mp50_window_created_delta_over_idle_ms_max": 50.0,
        "mp50_first_pixel_ms_ceiling": 800.0,
        "mp50_first_pixel_delta_over_idle_ms_max": 500.0,
        "idle_footprint_absolute_ceiling_mb": 140.0,
        "idle_delta_over_bare_mb_max": 40.0,
        "mp50_steady_ceiling_mb": 150.0,
        "mp50_peak_ceiling_mb": 150.0,
    },
}


def median(values):
    vals = sorted(float(v) for v in values if v is not None)
    if not vals:
        return None
    mid = len(vals) // 2
    return round(vals[mid] if len(vals) % 2 else (vals[mid - 1] + vals[mid]) / 2, 2)


def run_macos(binary: Path, cache_dir: Path, runs: int):
    sys.path.insert(0, str(ROOT / "benches"))
    import baseline  # noqa: E402

    tool = baseline.compile_window_tool()
    args_map = {
        "bare_window": ["--bench-bare-window"],
        "idle": [],
        "mp50": ["--cache-dir", str(cache_dir)],
    }
    rounds = {k: [] for k in args_map}
    mem_rounds = {k: [] for k in args_map}
    # Interleave the three modes per round so slow system drift affects paired runs alike.
    for _ in range(runs):
        for mode, extra in args_map.items():
            rounds[mode].append(baseline.measure_window_visible(tool, binary, extra, 1))
        for mode, extra in args_map.items():
            steady, peak = baseline.footprint_mb(binary, extra)
            mem_rounds[mode].append((steady, peak))
    scenarios = {}
    for mode in args_map:
        rows = rounds[mode]
        scenarios[mode] = {
            "visible_ms_median": median(r["visible_ms_median"] for r in rows),
            "first_pixel_ms_median": median(r["first_pixel_ms_median"] for r in rows),
            "window_created_ms_median": median(r["window_created_ms_median"] for r in rows),
            "visible_ms_runs": [r["visible_ms_median"] for r in rows],
            "first_pixel_ms_runs": [r["first_pixel_ms_median"] for r in rows],
            "window_created_ms_runs": [r["window_created_ms_median"] for r in rows],
            "footprint_steady_mb": median(pair[0] for pair in mem_rounds[mode]),
            "_mem_steady_runs": [pair[0] for pair in mem_rounds[mode]],
            "footprint_peak_mb": median(pair[1] for pair in mem_rounds[mode]),
        }
    return scenarios, "phys_footprint"


def run_windows(binary: Path, cache_dir: Path, runs: int):
    shell = shutil.which("pwsh") or shutil.which("powershell")
    if not shell:
        sys.exit("PowerShell (pwsh or powershell) not found on PATH")
    script = ROOT / "benches" / "gui.ps1"

    def invoke(extra):
        with tempfile.NamedTemporaryFile(suffix=".json", delete=False) as tmp:
            out_path = tmp.name
        cmd = [
            shell, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(script),
            "-Binary", str(binary), "-Runs", "1", "-Out", out_path, *extra,
        ]
        subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)
        try:
            report = json.loads(Path(out_path).read_text(encoding="utf-8-sig"))
        finally:
            Path(out_path).unlink(missing_ok=True)
        return report

    modes = {
        "bare_window": ["-BareWindow"],
        "idle": [],
        "mp50": ["-CacheDir", str(cache_dir)],
    }
    per_mode = {k: [] for k in modes}
    # gui.ps1 -Runs 1 interleaved per round keeps paired comparisons on equal footing.
    for _ in range(runs):
        for mode, extra in modes.items():
            per_mode[mode].append(invoke(extra))
    scenarios = {}
    for mode, reports in per_mode.items():
        scenarios[mode] = {
            "visible_ms_median": median(r["visible_ms_median"] for r in reports),
            "first_pixel_ms_median": median(r["first_pixel_ms_median"] for r in reports),
            "window_created_ms_median": median(r["window_created_ms_median"] for r in reports),
            "visible_ms_runs": [r["visible_ms_median"] for r in reports],
            "first_pixel_ms_runs": [r["first_pixel_ms_median"] for r in reports],
            "window_created_ms_runs": [r["window_created_ms_median"] for r in reports],
            "steady_working_set_mb": median(r["steady_working_set_mb_median"] for r in reports),
            "_mem_steady_runs": [r["steady_working_set_mb_median"] for r in reports],
            "peak_working_set_mb": median(r["peak_working_set_mb_median"] for r in reports),
        }
    return scenarios, "working_set"


def median_diff(xs, ys):
    pairs = [(a, b) for a, b in zip(xs or [], ys or []) if a is not None and b is not None]
    return round(median(a - b for a, b in pairs), 2) if pairs else None


def evaluate_gates(system, scenarios, mem_metric):
    """Gates in-process `window_created_ms` deltas and memory/first-pixel ceilings.

    `window_created_ms` marks when `cx.open_window` returns inside the process, so
    it directly measures whether image/EXIF work delays window creation without
    absorbing external WindowServer compositor stalls (external `visible_ms` is
    reported alongside in `external_window_visible_deltas_ms`).
    """
    t = TARGETS[system]
    bare = scenarios["bare_window"]
    idle = scenarios["idle"]
    mp50 = scenarios["mp50"]
    checks = {}

    def add(name, value, maximum):
        checks[name] = {
            "value": value,
            "max": maximum,
            "pass": value is not None and value <= maximum,
        }

    add("idle_window_created_delta_over_bare_ms",
        median_diff(idle.get("window_created_ms_runs"), bare.get("window_created_ms_runs")),
        t["idle_window_created_delta_over_bare_ms_max"])
    add("mp50_window_created_delta_over_idle_ms",
        median_diff(mp50.get("window_created_ms_runs"), idle.get("window_created_ms_runs")),
        t["mp50_window_created_delta_over_idle_ms_max"])
    add("mp50_first_pixel_absolute_ceiling_ms",
        mp50.get("first_pixel_ms_median"), t["mp50_first_pixel_ms_ceiling"])
    add("mp50_first_pixel_delta_over_idle_ms",
        median_diff(mp50.get("first_pixel_ms_runs"), idle.get("first_pixel_ms_runs")),
        t["mp50_first_pixel_delta_over_idle_ms_max"])
    add("idle_memory_delta_over_bare_mb",
        median_diff(idle.get("_mem_steady_runs"), bare.get("_mem_steady_runs")),
        t["idle_delta_over_bare_mb_max"])
    add("idle_memory_absolute_ceiling_mb", steady_mem(idle, mem_metric),
        t["idle_footprint_absolute_ceiling_mb"])
    add("mp50_memory_steady_ceiling_mb", steady_mem(mp50, mem_metric),
        t["mp50_steady_ceiling_mb"])
    add("mp50_memory_peak_ceiling_mb", mp50.get(peak_key(mem_metric)),
        t["mp50_peak_ceiling_mb"])
    return checks


def steady_mem(scenario, mem_metric):
    series = scenario.get("_mem_steady_runs")
    if series:
        return median(series)
    key = "footprint_steady_mb" if mem_metric == "phys_footprint" else "steady_working_set_mb"
    return scenario.get(key)


def peak_key(mem_metric):
    return "footprint_peak_mb" if mem_metric == "phys_footprint" else "peak_working_set_mb"


def self_test() -> bool:
    base = {
        "bare_window": {
            "visible_ms_median": 170.0, "visible_ms_runs": [170.0, 170.0],
            "window_created_ms_median": 120.0, "window_created_ms_runs": [120.0, 120.0],
            "first_pixel_ms_median": 130.0, "first_pixel_ms_runs": [130.0, 130.0],
            "_mem_steady_runs": [95.0, 95.0], "footprint_steady_mb": 95.0, "footprint_peak_mb": 120.0,
        },
        "idle": {
            "visible_ms_median": 180.0, "visible_ms_runs": [180.0, 180.0],
            "window_created_ms_median": 130.0, "window_created_ms_runs": [130.0, 130.0],
            "first_pixel_ms_median": 140.0, "first_pixel_ms_runs": [140.0, 140.0],
            "_mem_steady_runs": [110.0, 110.0], "footprint_steady_mb": 110.0, "footprint_peak_mb": 135.0,
        },
        "mp50": {
            "visible_ms_median": 185.0, "visible_ms_runs": [185.0, 185.0],
            "window_created_ms_median": 135.0, "window_created_ms_runs": [135.0, 135.0],
            "first_pixel_ms_median": 420.0, "first_pixel_ms_runs": [420.0, 420.0],
            "_mem_steady_runs": [180.0, 180.0], "footprint_steady_mb": 180.0, "footprint_peak_mb": 230.0,
        },
    }
    import copy
    good = evaluate_gates("macOS", base, "phys_footprint")
    assert all(c["pass"] for c in good.values()), good
    bad = copy.deepcopy(base)
    # Simulate blocking image load before window creation (window_created jumps 400 ms).
    bad["mp50"]["window_created_ms_runs"] = [530.0, 530.0]
    bad["mp50"]["first_pixel_ms_median"] = 1200.0
    bad["mp50"]["_mem_steady_runs"] = [400.0, 400.0]
    checks = evaluate_gates("macOS", bad, "phys_footprint")
    assert not checks["mp50_window_created_delta_over_idle_ms"]["pass"], checks
    assert not checks["mp50_first_pixel_absolute_ceiling_ms"]["pass"], checks
    bad_mem = copy.deepcopy(base)
    bad_mem["idle"]["_mem_steady_runs"] = [250.0, 250.0]
    assert not evaluate_gates("macOS", bad_mem, "phys_footprint")["idle_memory_absolute_ceiling_mb"]["pass"]
    assert median_diff([10.0, 20.0, None], [4.0, 8.0, 1.0]) == 9.0
    assert median_diff(None, [1.0]) is None
    print("ok self-test: startup.py gate evaluation rejects blocking-load regressions")
    return True


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=str(ROOT / "target" / "release" / ("peekaboo-gui.exe" if os.name == "nt" else "peekaboo-gui")))
    parser.add_argument("--cache-dir", help="prepared 50 MP tile directory (default: spikes/m05-cpui/target/bench-assets)")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--out", help="write JSON report to this path")
    parser.add_argument("--gate", action="store_true", help="exit 1 when a baseline-relative gate fails")
    parser.add_argument("--self-test", action="store_true", help="run synthetic gate-logic self-test and exit")
    args = parser.parse_args()

    if args.self_test:
        return 0 if self_test() else 1

    system = platform.system()
    if system not in ("Darwin", "Windows"):
        sys.exit(f"GUI startup benchmark is supported on macOS and Windows (got {system})")
    binary = Path(args.binary).resolve()
    if not binary.is_file():
        sys.exit(f"binary not found: {binary} (run cargo build --release -p peekaboo-app)")
    cache_dir = Path(args.cache_dir).resolve() if args.cache_dir else (ROOT / "spikes" / "m05-cpui" / "target" / "bench-assets")
    if not (cache_dir / "manifest.json").is_file():
        sys.exit(f"prepared fixture missing manifest.json: {cache_dir}")

    if system == "Darwin":
        scenarios, mem_metric = run_macos(binary, cache_dir, args.runs)
        os_name = "macOS"
    else:
        scenarios, mem_metric = run_windows(binary, cache_dir, args.runs)
        os_name = "Windows"

    t = TARGETS[os_name]
    checks = evaluate_gates(os_name, scenarios, mem_metric)
    gate_pass = all(item["pass"] for item in checks.values())
    commit = "unknown"
    try:
        commit = subprocess.check_output(["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, text=True).strip()
    except Exception:
        pass

    report = {
        "schema_version": 1,
        "kind": "startup-bench",
        "platform": os_name,
        "os_release": platform.release(),
        "arch": platform.machine(),
        "memory_metric": mem_metric,
        "commit": commit,
        "runs": args.runs,
        "cache_dir": str(cache_dir),
        "targets": t,
        "scenarios": {
            k: {key: val for key, val in v.items() if not key.startswith("_")}
            for k, v in scenarios.items()
        },
        "baseline_relative_gates": checks,
        "load_average_1m": round(os.getloadavg()[0], 2) if hasattr(os, "getloadavg") else None,
        "external_window_visible_deltas_ms": {
            "idle_over_bare_paired_median": median_diff(scenarios["idle"]["visible_ms_runs"], scenarios["bare_window"]["visible_ms_runs"]),
            "mp50_over_idle_paired_median": median_diff(scenarios["mp50"]["visible_ms_runs"], scenarios["idle"]["visible_ms_runs"]),
        },
        "gate_pass": gate_pass,
    }
    text = json.dumps(report, indent=2, ensure_ascii=False)
    if args.out:
        out_path = Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(text + "\n", encoding="utf-8")
        print(f"report written to {out_path}", file=sys.stderr)
    print(text)
    if args.gate and not gate_pass:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
