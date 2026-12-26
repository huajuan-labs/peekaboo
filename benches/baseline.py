#!/usr/bin/env python3
"""Record a reproducible version baseline for Peekaboo.

Usage:
    python3 benches/baseline.py --label v0.1.0 [--runs 5] [--out docs/benchmarks/v0.1.0.json]

Builds nothing: expects `cargo build --release --workspace` (or at least
`-p peekaboo-cli -p peekaboo-mcp -p peekaboo-app`) to have run first.

Measures:
- release binary sizes (peekaboo, peekaboo-mcp, peekaboo-gui)
- CLI scenarios with /usr/bin/time: `info` (1024x1024 PNG), `budget`,
  `thumb --size 128` on a 50 MP JPEG
- MCP stdio round-trip: initialize + tools/list (peak RSS + wall time)
- macOS GUI (when target/release/peekaboo-gui exists): time to first visible
  frame (spikes/m05-cpui/tools/measure_window_visible.swift) and steady plus
  sampled-peak phys_footprint (isolated prefs), idle, 50 MP tiles with sidebar
  closed (lazy: no histogram), and 50 MP with sidebar open (sampled histogram).
"""
import argparse
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
TARGET = REPO / "target"
RELEASE = TARGET / "release"
FIXTURES = TARGET / "fixtures"


def median(values):
    ordered = sorted(values)
    mid = len(ordered) // 2
    if len(ordered) % 2:
        return round(ordered[mid], 3)
    return round((ordered[mid - 1] + ordered[mid]) / 2, 3)


def measure(binary: Path, args, runs: int, stdin_bytes=None):
    time_bin = "/usr/bin/time"
    if not os.path.exists(time_bin):
        sys.exit("/usr/bin/time not found")
    walls, rss_mbs = [], []
    for i in range(runs):
        t0 = time.perf_counter()
        if platform.system() == "Darwin":
            proc = subprocess.run(
                [time_bin, "-l", str(binary), *args],
                input=stdin_bytes,
                capture_output=True,
            )
            match = re.search(rb"(\d+)\s+maximum resident set size", proc.stderr)
        else:
            proc = subprocess.run(
                [time_bin, "-v", str(binary), *args],
                input=stdin_bytes,
                capture_output=True,
            )
            match = re.search(rb"Maximum resident set size \(kbytes\):\s*(\d+)", proc.stderr)
        wall_ms = (time.perf_counter() - t0) * 1000.0
        if proc.returncode != 0 or not match:
            sys.exit(
                f"{binary.name} run {i + 1} failed (rc={proc.returncode}): "
                + proc.stderr.decode(errors="replace")[-800:]
            )
        rss = int(match.group(1))
        if platform.system() != "Darwin":
            rss *= 1024
        walls.append(round(wall_ms, 3))
        rss_mbs.append(round(rss / (1024 * 1024), 2))
    return {
        "runs_count": runs,
        "wall_ms_median": median(walls),
        "wall_ms_min": min(walls),
        "peak_rss_mb_median": median(rss_mbs),
        "peak_rss_mb_min": min(rss_mbs),
        "wall_ms_runs": walls,
        "peak_rss_mb_runs": rss_mbs,
    }


def ensure_png_fixture() -> Path:
    path = FIXTURES / "baseline-1024.png"
    if not path.exists():
        FIXTURES.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            [
                sys.executable,
                str(REPO / "benches" / "gen_fixture.py"),
                "--width",
                "1024",
                "--height",
                "1024",
                "--out",
                str(path),
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
    return path


def find_50mp_jpeg() -> Path:
    candidates = [
        FIXTURES / "synthetic50mp.jpg",
        REPO / "spikes" / "m05-cpui" / "target" / "bench-assets" / "synthetic50mp.jpg",
    ]
    for candidate in candidates:
        if candidate.exists():
            return candidate
    sys.exit(
        "50 MP JPEG fixture not found; generate it with:\n"
        "  cargo run --release --manifest-path spikes/m05b-gpui/Cargo.toml --bin gpui_viewer -- "
        "--gen-jpeg target/fixtures/synthetic50mp.jpg --width 8688 --height 5792"
    )


def find_prepared_dir():
    candidate = REPO / "spikes" / "m05-cpui" / "target" / "bench-assets"
    return candidate if (candidate / "manifest.json").exists() else None


def compile_window_tool() -> Path:
    source = REPO / "spikes" / "m05-cpui" / "tools" / "measure_window_visible.swift"
    binary = FIXTURES / "measure_window_visible"
    if not binary.exists() or binary.stat().st_mtime < source.stat().st_mtime:
        FIXTURES.mkdir(parents=True, exist_ok=True)
        subprocess.run(["swiftc", "-O", str(source), "-o", str(binary)], check=True)
    return binary


def measure_window_visible(tool: Path, gui: Path, args, runs: int):
    """Measures external OS window-visible and in-app first-pixel times.

    Uses isolated `PEEKABOO_CONFIG_DIR` per run and waits for the child's
    `peekaboo-startup` milestone report (M1-23). `visible_ms_*` is the external
    CGWindowList window-on-screen time; `first_pixel_ms_*` is the app's first-pixel
    timestamp since process start (first image-pixel upload for image launches,
    first UI render for idle/bare windows). Deltas are paired per run.
    """
    values, areas, pixels, created, deltas, renders = [], [], [], [], [], []
    for _ in range(runs):
        with tempfile.TemporaryDirectory(prefix="peekaboo-gui-vis-cfg-") as cfg:
            env = dict(
                os.environ,
                PEEKABOO_CONFIG_DIR=cfg,
                PEEKABOO_BENCH_WAIT_PIXELS="1",
            )
            proc = subprocess.run(
                [str(tool), str(gui), *args],
                capture_output=True,
                text=True,
                env=env,
            )
        try:
            parsed = json.loads(proc.stdout.strip().splitlines()[-1])
        except Exception:
            sys.exit(f"window measurement failed: {proc.stdout!r} {proc.stderr!r}")
        if parsed.get("ms") is None:
            sys.exit(f"window never became visible: {proc.stdout!r}")
        visible = round(parsed["ms"], 1)
        values.append(visible)
        areas.append(parsed["area"])
        first_pixel = parsed.get("first_pixel_ms")
        created_ms = parsed.get("window_created_ms")
        if first_pixel is not None:
            pixels.append(round(float(first_pixel), 2))
            deltas.append(round(float(first_pixel) - visible, 2))
        if created_ms is not None:
            created.append(round(float(created_ms), 2))
        render_ms = parsed.get("first_render_ms")
        if render_ms is not None:
            renders.append(round(float(render_ms), 2))
    return {
        "runs_count": runs,
        "visible_ms_median": median(values),
        "visible_ms_min": min(values),
        "visible_ms_runs": values,
        "window_area_pt2": areas[0],
        "first_pixel_ms_median": median(pixels) if pixels else None,
        "first_pixel_ms_runs": pixels,
        "window_created_ms_median": median(created) if created else None,
        "window_created_ms_runs": created,
        "first_render_ms_median": median(renders) if renders else None,
        "first_render_ms_runs": renders,
        "first_pixel_minus_window_visible_ms_median": (
            median(deltas) if deltas else None
        ),
    }


def footprint_mb(gui: Path, args, settle_s: float = 3.0, sidebar_visible: bool = False):
    """Return (steady, kernel_peak) phys_footprint in MB from one footprint snapshot.

    Uses a fresh PEEKABOO_CONFIG_DIR per run so local user settings (such as an open
    info sidebar) never leak into baseline numbers. sidebar_visible=True writes a
    preferences.json that opens the sidebar on launch, exercising the GUI's lazy
    histogram path (M1-21). phys_footprint_peak is the kernel lifetime peak counter.
    """
    with tempfile.TemporaryDirectory(prefix="peekaboo-gui-cfg-") as cfg:
        if sidebar_visible:
            Path(cfg, "preferences.json").write_text(
                json.dumps({"sidebar_visible": True}), encoding="utf-8"
            )
        env = dict(os.environ, PEEKABOO_CONFIG_DIR=cfg)
        proc = subprocess.Popen(
            [str(gui), *args],
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:
            time.sleep(settle_s)
            out = subprocess.run(
                ["footprint", "-p", str(proc.pid)], capture_output=True, text=True
            ).stdout

            def parse(label):
                match = re.search(
                    label + r":\s+([0-9.]+)\s+(KB|MB|GB)", out
                )
                if not match:
                    sys.exit(
                        f"could not parse {label} for pid {proc.pid}:\n" + out[-800:]
                    )
                value = float(match.group(1))
                unit = match.group(2)
                if unit == "KB":
                    value /= 1024.0
                elif unit == "GB":
                    value *= 1024.0
                return round(value, 2)

            return parse("phys_footprint"), parse("phys_footprint_peak")
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--label", required=True, help="version label, e.g. v0.1.0")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--out", default=None)
    parser.add_argument(
        "--skip-gui",
        action="store_true",
        help="skip macOS GUI window/footprint measurements",
    )
    args = parser.parse_args()

    cli = RELEASE / "peekaboo"
    mcp = RELEASE / "peekaboo-mcp"
    gui = RELEASE / "peekaboo-gui"
    for binary in (cli, mcp):
        if not binary.exists():
            sys.exit(f"missing {binary}; run `cargo build --release --workspace` first")

    commit = subprocess.run(
        ["git", "-C", str(REPO), "rev-parse", "--short", "HEAD"],
        capture_output=True,
        text=True,
    ).stdout.strip()

    png = ensure_png_fixture()
    jpeg = find_50mp_jpeg()
    tmp = Path(tempfile.mkdtemp(prefix="peekaboo-baseline-"))
    thumb_out = tmp / "thumb.png"

    scenarios = {
        "cli_info_1024_png": measure(cli, ["info", str(png)], args.runs),
        "cli_budget": measure(cli, ["budget"], args.runs),
        "cli_thumb_50mp_jpeg": measure(
            cli,
            [
                "thumb",
                str(jpeg),
                "--size",
                "128",
                "--out",
                str(thumb_out),
                "--allow-writes",
            ],
            args.runs,
        ),
        "mcp_initialize_tools_list": measure(
            mcp,
            [],
            args.runs,
            stdin_bytes=(
                b'{"jsonrpc":"2.0","id":1,"method":"initialize","params":'
                b'{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":'
                b'{"name":"baseline","version":"1"}}}\n'
                b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n'
                b'{"jsonrpc":"2.0","id":2,"method":"tools/list"}\n'
            ),
        ),
    }

    binaries = {}
    for name, binary in (("peekaboo", cli), ("peekaboo-mcp", mcp), ("peekaboo-gui", gui)):
        if binary.exists():
            size = binary.stat().st_size
            binaries[name] = {"bytes": size, "mib": round(size / (1024 * 1024), 2)}

    gui_metrics = {}
    if not args.skip_gui and platform.system() == "Darwin" and gui.exists():
        tool = compile_window_tool()
        bare_vis = measure_window_visible(
            tool, gui, ["--bench-bare-window"], args.runs
        )
        gui_metrics["bare_window_floor"] = bare_vis
        bare_steady, bare_peak = footprint_mb(gui, ["--bench-bare-window"])
        gui_metrics["bare_window_footprint_mb"] = bare_steady
        gui_metrics["bare_window_footprint_peak_mb"] = bare_peak
        gui_metrics["window_visible_idle"] = measure_window_visible(
            tool, gui, [], args.runs
        )
        gui_metrics["idle_window_visible_delta_over_bare_ms"] = round(
            gui_metrics["window_visible_idle"]["visible_ms_median"]
            - bare_vis["visible_ms_median"],
            2,
        )
        idle_steady, idle_peak = footprint_mb(gui, [])
        gui_metrics["footprint_idle_mb"] = idle_steady
        gui_metrics["footprint_idle_peak_mb"] = idle_peak
        prepared = find_prepared_dir()
        if prepared is not None:
            cache_args = ["--cache-dir", str(prepared)]
            gui_metrics["window_visible_50mp"] = measure_window_visible(
                tool, gui, cache_args, args.runs
            )
            mp_steady, mp_peak = footprint_mb(gui, cache_args)
            gui_metrics["footprint_50mp_mb"] = mp_steady
            gui_metrics["footprint_50mp_peak_mb"] = mp_peak
            side_steady, side_peak = footprint_mb(
                gui, cache_args, sidebar_visible=True
            )
            gui_metrics["footprint_50mp_sidebar_mb"] = side_steady
            gui_metrics["footprint_50mp_sidebar_peak_mb"] = side_peak

    report = {
        "label": args.label,
        "date_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "commit": commit,
        "platform": f"{platform.system()} {platform.release()} ({platform.machine()})",
        "cargo_profile": "release",
        "runs_count": args.runs,
        "binaries": binaries,
        "scenarios": scenarios,
        "gui": gui_metrics,
    }
    text = json.dumps(report, indent=2)
    out = Path(args.out) if args.out else REPO / "docs" / "benchmarks" / f"{args.label}.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(text + "\n", encoding="utf-8")
    print(text)
    print(f"\nwrote {out}", file=sys.stderr)
    shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
