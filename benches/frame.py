#!/usr/bin/env python3
"""Reproducible GUI pan / zoom benchmark for the coalesced upload path (M1-22 / ZOOM-01).

Launches `peekaboo-gui --bench-pan` or `--bench-zoom` over a deterministic prepared
tile fixture, repeats `--runs` times with isolated preferences (`PEEKABOO_CONFIG_DIR`),
and emits median allocation bytes / uploaded bytes per second plus render, upload
and interval p95/p99 frame times and a hitch count (BENCH-04). The ADR 0001 gate stays
on p95; p99 and hitches are reported for regression visibility only. Python stdlib only.

Usage:
    python3 benches/frame.py --binary target/release/peekaboo-gui --runs 3
    python3 benches/frame.py --binary target/release/peekaboo-gui --mode zoom --gate
    python3 benches/frame.py --binary target/release/peekaboo-gui \
        --cache-dir target/fixtures/prepared50mp --secs 3 --runs 5 --gate
    # Equivalent headless core path for Linux hosts without a display-link/WM:
    python3 benches/frame.py --headless-core --mode pan \
        --cache-dir target/fixtures/prepared50mp --secs 3 --runs 3 --gate
"""

import argparse
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def generate_fixture(out: Path, width: int, height: int) -> None:
    subprocess.run(
        [
            sys.executable,
            str(ROOT / "benches" / "gen_prepared.py"),
            "--width",
            str(width),
            "--height",
            str(height),
            "--out",
            str(out),
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )


def median(values):
    return round(statistics.median(values), 2) if values else None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", help="path to peekaboo-gui (optional with --headless-core)")
    parser.add_argument(
        "--mode", choices=["pan", "zoom"], default="pan", help="synthetic interaction (default pan)"
    )
    parser.add_argument("--cache-dir", help="existing prepared tile directory (generated if omitted)")
    parser.add_argument("--width", type=int, default=4096, help="generated fixture width (default 4096)")
    parser.add_argument("--height", type=int, default=3072, help="generated fixture height (default 3072)")
    parser.add_argument("--runs", type=int, default=3, help="number of measured runs (default 3)")
    parser.add_argument("--secs", type=int, default=3, help="duration per run in seconds (default 3)")
    parser.add_argument(
        "--window-bounds",
        help="isolated preferences window size in logical px, e.g. 800x600 (default: app default)",
    )
    parser.add_argument("--out", help="write the aggregated JSON report to this file")
    parser.add_argument(
        "--max-frame-p95-ms", type=float, default=16.0, help="ADR 0001 gate (default 16 ms)"
    )
    parser.add_argument("--gate", action="store_true", help="exit 1 when median frame p95 exceeds the gate")
    parser.add_argument(
        "--no-coalesce",
        action="store_true",
        help="A/B baseline: disable frame coalescing via PEEKABOO_NO_FRAME_COALESCE",
    )
    parser.add_argument(
        "--headless-core",
        action="store_true",
        help="equivalent headless path (BENCH-07): measure core render_dirty without GPUI",
    )
    parser.add_argument(
        "--core-example",
        help="path to bench_headless_frame (default: target/release/examples/bench_headless_frame)",
    )
    args = parser.parse_args()
    if not args.headless_core and not args.binary:
        parser.error("--binary is required unless --headless-core is set")
    bench_flag = "--bench-pan" if args.mode == "pan" else "--bench-zoom"
    bench_prefix = f"peekaboo-bench-{args.mode} "
    bench_mode = (
        "synthetic-pan-300pct" if args.mode == "pan" else "synthetic-zoom-anchored"
    )

    binary = Path(args.binary).resolve() if args.binary else None
    if binary is not None and not binary.is_file():
        parser.error(f"binary not found: {binary}")
    if args.runs < 1 or args.secs < 1:
        parser.error("--runs and --secs must be positive")
    window_bounds = None
    if args.window_bounds:
        try:
            w, h = (int(part) for part in args.window_bounds.lower().split("x"))
        except ValueError:
            parser.error("--window-bounds expects WIDTHxHEIGHT, e.g. 800x600")
        if w < 100 or h < 100:
            parser.error("--window-bounds must be at least 100x100")
        window_bounds = (w, h)

    with tempfile.TemporaryDirectory(prefix="peekaboo-frame-") as tmp:
        tmp_path = Path(tmp)
        cache_dir = Path(args.cache_dir).resolve() if args.cache_dir else tmp_path / "prepared"
        if not args.cache_dir:
            generate_fixture(cache_dir, args.width, args.height)

        if args.headless_core:
            core = Path(args.core_example).resolve() if args.core_example else (
                ROOT / "target" / "release" / "examples" / "bench_headless_frame"
            )
            if not core.is_file():
                parser.error(f"headless core example not found: {core}")
            out_path = tmp_path / "headless-core.json"
            proc = subprocess.run(
                [
                    str(core),
                    "--cache-dir",
                    str(cache_dir),
                    "--mode",
                    args.mode,
                    "--secs",
                    str(args.secs),
                    "--runs",
                    str(args.runs),
                    "--out",
                    str(out_path),
                ],
                capture_output=True,
                text=True,
                timeout=max(60, args.secs * args.runs * 4 + 60),
            )
            if proc.returncode != 0:
                print(
                    f"bench_headless_frame exited {proc.returncode}: {proc.stderr.strip()}",
                    file=sys.stderr,
                )
                return 1
            core_report = json.loads(out_path.read_text(encoding="utf-8"))
            report = {
                "schema_version": 1,
                "mode": core_report["mode"],
                "path": "headless-core-render",
                "coalescing": "not-applicable",
                "platform": platform.platform(),
                "binary": str(core),
                "fixture": str(cache_dir),
                "runs": args.runs,
                "secs": args.secs,
                "window_bounds": None,
                "framebuffer": core_report["framebuffer"],
                "zoom_percent": None,
                "median_frame_p95_ms": core_report["median_frame_p95_ms"],
                "median_frame_p99_ms": core_report["median_frame_p99_ms"],
                "hitch_count": core_report["hitch_count"],
                "hitch_threshold_ms": core_report["hitch_threshold_ms"],
                "total_frames": core_report["total_steps"],
                "total_deferred_frames": 0,
                "coalesced_fraction": 0.0,
                "gate_max_frame_p95_ms": args.max_frame_p95_ms,
                "gate_pass": core_report["median_frame_p95_ms"] <= args.max_frame_p95_ms,
                "runs_detail": core_report["runs_detail"],
            }
            text = json.dumps(report, indent=2, ensure_ascii=False)
            print(text)
            if args.out:
                out = Path(args.out)
                out.parent.mkdir(parents=True, exist_ok=True)
                out.write_text(text + "\n", encoding="utf-8")
            return 1 if args.gate and not report["gate_pass"] else 0

        samples = []
        for run in range(args.runs):
            config_dir = tmp_path / f"config-{run}"
            report_path = tmp_path / f"{args.mode}-{run}.json"
            if window_bounds is not None:
                config_dir.mkdir(parents=True, exist_ok=True)
                (config_dir / "preferences.json").write_text(
                    json.dumps(
                        {
                            "window_bounds": {
                                "x": 100,
                                "y": 100,
                                "width": window_bounds[0],
                                "height": window_bounds[1],
                            }
                        }
                    )
                    + "\n",
                    encoding="utf-8",
                )
            env = os.environ.copy()
            env["PEEKABOO_CONFIG_DIR"] = str(config_dir)
            if args.no_coalesce:
                env["PEEKABOO_NO_FRAME_COALESCE"] = "1"
            proc = subprocess.run(
                [
                    str(binary),
                    "--cache-dir",
                    str(cache_dir),
                    bench_flag,
                    str(args.secs),
                    "--bench-out",
                    str(report_path),
                ],
                env=env,
                capture_output=True,
                text=True,
                timeout=max(30, args.secs * 4),
            )
            if proc.returncode != 0:
                print(
                    f"peekaboo-gui exited {proc.returncode}: {proc.stderr.strip()}",
                    file=sys.stderr,
                )
                return 1
            payload = None
            if report_path.is_file():
                payload = json.loads(report_path.read_text(encoding="utf-8"))
            else:
                for line in proc.stdout.splitlines():
                    if line.startswith(bench_prefix):
                        payload = json.loads(line[len(bench_prefix) :])
            if payload is None:
                print(f"no {args.mode}-bench JSON emitted by peekaboo-gui", file=sys.stderr)
                return 1
            samples.append(payload)

        def field(name):
            return [float(sample[name]) for sample in samples if name in sample]

        frames = sum(int(sample.get("frames", 0)) for sample in samples)
        deferred = sum(int(sample.get("deferred_frames", 0)) for sample in samples)
        if frames == 0:
            print(
                "no rendered frames captured; ensure the macOS display is unlocked "
                "and the GUI window is visible before benchmarking",
                file=sys.stderr,
            )
            return 1
        report = {
            "schema_version": 1,
            "mode": bench_mode,
            "coalescing": "disabled" if args.no_coalesce else "enabled",
            "platform": platform.platform(),
            "binary": str(binary),
            "fixture": str(cache_dir),
            "runs": args.runs,
            "secs": args.secs,
            "window_bounds": list(window_bounds) if window_bounds else None,
            "framebuffer": samples[-1].get("framebuffer"),
            "zoom_percent": samples[-1].get("zoom_percent"),
            "median_alloc_bytes_per_sec": median(field("alloc_bytes_per_sec")),
            "median_uploaded_bytes_per_sec": median(field("uploaded_bytes_per_sec")),
            "median_dirty_bytes_per_sec": median(field("dirty_bytes_per_sec")),
            "median_frame_p95_ms": median(field("frame_p95_ms")),
            "median_render_p95_ms": median(field("render_p95_ms")),
            "median_upload_p95_ms": median(field("upload_p95_ms")),
            "median_interval_p95_ms": median(field("interval_p95_ms")),
            "median_frame_p99_ms": median(field("frame_p99_ms")),
            "median_render_p99_ms": median(field("render_p99_ms")),
            "median_upload_p99_ms": median(field("upload_p99_ms")),
            "median_interval_p99_ms": median(field("interval_p99_ms")),
            "hitch_count": sum(int(sample.get("hitch_count", 0)) for sample in samples),
            "hitch_threshold_ms": 33.0,
            "total_frames": frames,
            "total_deferred_frames": deferred,
            "coalesced_fraction": round(deferred / frames, 4) if frames else 0.0,
            "gate_max_frame_p95_ms": args.max_frame_p95_ms,
            "gate_pass": (
                frames > 0
                and median(field("frame_p95_ms")) is not None
                and median(field("frame_p95_ms")) <= args.max_frame_p95_ms
            ),
            "runs_detail": samples,
        }
        text = json.dumps(report, indent=2, ensure_ascii=False)
        print(text)
        if args.out:
            out = Path(args.out)
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_text(text + "\n", encoding="utf-8")
        return 1 if args.gate and not report["gate_pass"] else 0


if __name__ == "__main__":
    sys.exit(main())
