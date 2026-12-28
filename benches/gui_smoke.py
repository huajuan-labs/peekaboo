#!/usr/bin/env python3
"""Cross-platform GUI smoke gate: open a generated prepared directory and assert footprint (INF-07).

The GUI must show image pixels (`milestone_complete: true` in the
`peekaboo-startup` stderr line) for a deterministic prepared tile directory, and
its peak footprint / working set must stay below the per-platform CI ceiling in
`benches/ceilings.json` (`gui_footprint_mb`). On Windows the measurement comes
from `benches/gui.ps1` (Win32 `GetProcessMemoryInfo`); on macOS from `footprint
-p`; on Linux from `/proc/<pid>/status` `VmHWM`.

Usage:
    python3 benches/gui_smoke.py --binary target/release/peekaboo-gui
    python3 benches/gui_smoke.py --binary target/release/peekaboo-gui.exe \
        --cache-dir target/fixtures/gui-smoke-prepared --out target/gui-smoke.json
    python3 benches/gui_smoke.py --self-test
"""
import argparse
import json
import os
import platform
import re
import selectors
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCHES = ROOT / "benches"
DEFAULT_CONFIG = BENCHES / "ceilings.json"
STARTUP_PREFIX = "peekaboo-startup "


def load_footprint_ceilings(path: Path) -> dict:
    cfg = json.loads(path.read_text(encoding="utf-8"))
    ceilings = cfg.get("gui_footprint_mb")
    if not isinstance(ceilings, dict) or not ceilings:
        raise ValueError(f"gui_footprint_mb missing or empty in {path}")
    for key, value in ceilings.items():
        if key not in ("Darwin", "Linux", "Windows") or not isinstance(value, (int, float)) or value <= 0:
            raise ValueError(f"gui_footprint_mb[{key!r}] invalid in {path}")
    return ceilings


def check_footprint(label: str, measured: float, ceiling: float) -> dict:
    """Return a structured pass/fail result (never exits) so --self-test can exercise it."""
    ok = measured > 0 and measured <= ceiling
    return {
        "label": label,
        "measured_mb": round(measured, 2),
        "ceiling_mb": round(ceiling, 2),
        "pass": ok,
    }


def generate_prepared(out: Path, width: int = 2048, height: int = 1536) -> Path:
    subprocess.run(
        [sys.executable, str(BENCHES / "gen_prepared.py"),
         "--width", str(width), "--height", str(height), "--out", str(out)],
        cwd=ROOT, check=True, capture_output=True, text=True,
    )
    return out


def mac_footprint_mb(pid: int) -> tuple[float | None, float | None]:
    """Return (steady, kernel_peak) phys_footprint in MB from `footprint -p`."""
    try:
        out = subprocess.run(["footprint", "-p", str(pid)], capture_output=True, text=True).stdout
    except OSError:
        return None, None

    def parse(label: str) -> float | None:
        match = re.search(rf"{label}:\s+([0-9.]+)\s+(KB|MB|GB)", out)
        if not match:
            return None
        value = float(match.group(1))
        return value / 1024.0 if match.group(2) == "KB" else (value * 1024.0 if match.group(2) == "GB" else value)

    return parse("phys_footprint"), parse("phys_footprint_peak")


def linux_peak_rss_mb(pid: int) -> float | None:
    try:
        text = Path(f"/proc/{pid}/status").read_text(encoding="utf-8")
    except OSError:
        return None
    match = re.search(r"^VmHWM:\s+([0-9]+)\s+kB", text, re.MULTILINE)
    return float(match.group(1)) / 1024.0 if match else None


def run_windows(binary: Path, cache_dir: Path, runs: int, settle_ms: int,
                timeout_ms: int, out: Path | None) -> dict:
    cmd = [
        "pwsh", str(BENCHES / "gui.ps1"),
        "-Binary", str(binary), "-CacheDir", str(cache_dir),
        "-Runs", str(runs), "-SettleMs", str(settle_ms), "-TimeoutMs", str(timeout_ms),
    ]
    if out is not None:
        cmd += ["-Out", str(out)]
    proc = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True)
    if proc.returncode != 0:
        raise RuntimeError(f"gui.ps1 failed: {proc.stderr.strip() or proc.stdout.strip()}")
    report = json.loads(proc.stdout.lstrip("\ufeff").strip())
    return {
        "milestone_complete": bool(report.get("milestone_complete", False)),
        "first_pixel_ms_median": report.get("first_pixel_ms_median"),
        "visible_ms_median": report.get("visible_ms_median"),
        "steady_mb": report.get("steady_working_set_mb_median"),
        "peak_mb": report.get("peak_working_set_mb_median"),
        "metric": "peak_working_set_mb",
        "raw": report,
    }


def run_unix(binary: Path, cache_dir: Path, system: str, settle_ms: int,
             timeout_ms: int, out: Path | None) -> dict:
    """Launch one guarded GUI process, wait for the startup milestone and sample footprint."""
    with tempfile.TemporaryDirectory(prefix="peekaboo-gui-smoke-cfg-") as cfg:
        env = dict(os.environ, PEEKABOO_CONFIG_DIR=cfg)
        proc = subprocess.Popen(
            [str(binary), "--cache-dir", str(cache_dir), "--no-cache"],
            cwd=ROOT, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
        )
        milestone = None
        first_pixel_ms = None
        started = time.monotonic()
        steady_mb = None
        peak_mb = None
        stderr_buf = b""
        stderr_all: list[str] = []
        selector = selectors.DefaultSelector()
        selector.register(proc.stderr, selectors.EVENT_READ)
        try:
            deadline = started + timeout_ms / 1000.0
            while time.monotonic() < deadline and proc.poll() is None:
                remaining = max(0.05, min(0.1, deadline - time.monotonic()))
                for _key, _events in selector.select(timeout=remaining):
                    chunk = os.read(proc.stderr.fileno(), 65536)
                    if not chunk:
                        selector.unregister(proc.stderr)
                        break
                    stderr_buf += chunk
                    while b"\n" in stderr_buf:
                        raw, stderr_buf = stderr_buf.split(b"\n", 1)
                        line = raw.decode("utf-8", errors="replace").strip()
                        stderr_all.append(line)
                        if line.startswith(STARTUP_PREFIX):
                            try:
                                report = json.loads(line[len(STARTUP_PREFIX):])
                            except json.JSONDecodeError:
                                continue
                            milestone = bool(report.get("milestone_complete", False))
                            first_pixel_ms = report.get("first_pixel_ms")
                elapsed_ms = (time.monotonic() - started) * 1000.0
                if system == "Darwin":
                    steady, peak = mac_footprint_mb(proc.pid)
                    if steady is not None:
                        steady_mb = steady
                    if peak is not None:
                        peak_mb = peak
                elif elapsed_ms >= settle_ms:
                    rss = linux_peak_rss_mb(proc.pid)
                    if rss is not None:
                        peak_mb = rss
                        steady_mb = rss
                if milestone and elapsed_ms >= settle_ms:
                    break
                if milestone is False and elapsed_ms >= 3_000:
                    # Fallback startup line means first pixels never arrived.
                    break
                time.sleep(0.1)
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=3)
        finally:
            selector.close()
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=3)
            if proc.stderr:
                proc.stderr.close()
    result = {
        "milestone_complete": bool(milestone),
        "first_pixel_ms": first_pixel_ms,
        "steady_mb": steady_mb,
        "peak_mb": peak_mb,
        "metric": "phys_footprint_peak" if system == "Darwin" else "VmHWM",
        "stderr_tail": ("\n".join(stderr_all) + "\n" + stderr_buf.decode("utf-8", errors="replace"))[-2000:],
        "raw": None,
    }
    if out is not None:
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, help="release peekaboo-gui binary")
    parser.add_argument("--cache-dir", type=Path,
                        help="prepared tile directory (generated if omitted)")
    parser.add_argument("--platform", default=platform.system(),
                        help="Darwin/Linux/Windows, for testing")
    parser.add_argument("--config", type=Path, default=DEFAULT_CONFIG)
    parser.add_argument("--runs", type=int, default=1,
                        help="runs for the Windows gui.ps1 measurement")
    parser.add_argument("--settle-ms", type=int, default=1500)
    parser.add_argument("--timeout-ms", type=int, default=12000)
    parser.add_argument("--out", type=Path, help="write the JSON report here")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()

    ceilings = load_footprint_ceilings(args.config)
    if args.self_test:
        for system in ("Darwin", "Linux", "Windows"):
            assert ceilings[system] > 0
        assert check_footprint("self-test pass", 100.0, ceilings["Darwin"])["pass"]
        assert not check_footprint("self-test violation", ceilings["Darwin"] + 1, ceilings["Darwin"])["pass"]
        assert not check_footprint("self-test zero", 0.0, ceilings["Darwin"])["pass"]
        print("ok  self-test: GUI footprint ceilings reject violations and missing samples")
        return 0

    system = args.platform
    if system not in ceilings:
        print(f"FAIL: no GUI footprint ceiling for {system}", file=sys.stderr)
        return 1
    if args.binary is None or not args.binary.is_file():
        print(f"FAIL: GUI binary not found: {args.binary}", file=sys.stderr)
        return 1

    with tempfile.TemporaryDirectory(prefix="peekaboo-gui-smoke-fixture-") as tmp:
        cache_dir = args.cache_dir or generate_prepared(Path(tmp) / "prepared")
        if not (cache_dir / "manifest.json").is_file():
            print(f"FAIL: missing prepared manifest in {cache_dir}", file=sys.stderr)
            return 1
        if system == "Windows":
            measurement = run_windows(args.binary, cache_dir, args.runs,
                                      args.settle_ms, args.timeout_ms, args.out)
        elif system in ("Darwin", "Linux"):
            measurement = run_unix(args.binary, cache_dir, system,
                                   args.settle_ms, args.timeout_ms, args.out)
        else:
            print(f"FAIL: unsupported platform {system}", file=sys.stderr)
            return 1

    gate = check_footprint(f"{system} GUI {measurement['metric']}",
                           measurement["peak_mb"] or 0.0, ceilings[system])
    report = {
        "platform": system,
        "binary": str(args.binary),
        "cache_dir": str(cache_dir),
        "milestone_complete": measurement["milestone_complete"],
        "first_pixel_ms": measurement.get("first_pixel_ms_median", measurement.get("first_pixel_ms")),
        "visible_ms_median": measurement.get("visible_ms_median"),
        "steady_mb": measurement["steady_mb"],
        "peak_mb": measurement["peak_mb"],
        "metric": measurement["metric"],
        "ceiling_mb": ceilings[system],
        "gate": gate,
        "pass": measurement["milestone_complete"] and gate["pass"],
        "stderr_tail": measurement.get("stderr_tail"),
        "raw": measurement["raw"],
    }
    if not report["pass"] and report["stderr_tail"]:
        print("GUI stderr tail:\n" + report["stderr_tail"].strip(), file=sys.stderr)
    if args.out is not None and system != "Windows":
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({k: v for k, v in report.items() if k != "raw"}, indent=2))
    if not report["pass"]:
        print("FAIL: GUI smoke gate", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
