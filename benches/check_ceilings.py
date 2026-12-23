#!/usr/bin/env python3
"""Assert CLI peak-RSS ceilings in CI (BENCH-01).

Runs the CLI commands defined in benches/ceilings.json through mem.sh
(macOS/Linux) or mem.ps1 (Windows) and fails when the median peak RSS of any
command exceeds its per-platform ceiling. The ceilings and their rationale are
documented in docs/BENCHMARKS.md §Regression gates (ceilings).

Usage:
    python3 benches/check_ceilings.py [--binary PATH] [--runs N] [--config PATH]
    python3 benches/check_ceilings.py --self-test
"""
import argparse
import json
import platform
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCHES = ROOT / "benches"
DEFAULT_CONFIG = BENCHES / "ceilings.json"
DEFAULT_BINARY = ROOT / "target" / "release" / "peekaboo"


def load_config(path: Path) -> dict:
    cfg = json.loads(path.read_text(encoding="utf-8"))
    if cfg.get("version") != 1 or not isinstance(cfg.get("commands"), list):
        raise ValueError(f"invalid ceilings config: {path}")
    for cmd in cfg["commands"]:
        for key in ("id", "label", "args", "peak_rss_mb"):
            if key not in cmd:
                raise ValueError(f"command missing {key!r} in {path}")
        if not isinstance(cmd["args"], list) or not isinstance(cmd["peak_rss_mb"], dict):
            raise ValueError(f"command has malformed args/peak_rss_mb in {path}")
    return cfg


def fail(message: str) -> None:
    print(f"FAIL: {message}", file=sys.stderr)
    sys.exit(1)


def run_bench(binary: Path, args: list[str], runs: int, system: str) -> dict:
    """Invoke the platform bench script and return its parsed JSON summary."""
    if system in ("Darwin", "Linux"):
        cmd = ["bash", str(BENCHES / "mem.sh"), "--runs", str(runs), str(binary), *args]
    elif system == "Windows":
        cmd = [
            "pwsh", str(BENCHES / "mem.ps1"),
            "-Binary", str(binary), "-Runs", str(runs), "-ProgramArgs", *args,
        ]
    else:
        fail(f"unsupported platform for benchmark: {system}")
    proc = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True)
    if proc.returncode != 0:
        fail(f"benchmark failed ({' '.join(cmd)}): {proc.stderr.strip() or proc.stdout.strip()}")
    try:
        return json.loads(proc.stdout.lstrip("\ufeff").strip())
    except json.JSONDecodeError as exc:
        fail(f"benchmark emitted invalid JSON: {exc}\n{proc.stdout[:500]}")


def check_ceiling(label: str, measured: float, ceiling: float) -> bool:
    if measured > ceiling:
        fail(f"{label}: peak RSS {measured:.2f} MB exceeds ceiling {ceiling:.2f} MB")
    print(f"  ok  {label}: {measured:.2f} MB <= {ceiling:.2f} MB")
    return True


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--config", type=Path, default=DEFAULT_CONFIG)
    parser.add_argument("--platform", default=platform.system(),
                        help="override platform key (Darwin/Linux/Windows), for testing")
    parser.add_argument("--self-test", action="store_true",
                        help="verify the ceiling checks reject violations without running a binary")
    args = parser.parse_args()

    if args.self_test:
        cfg = load_config(DEFAULT_CONFIG)
        assert cfg["version"] == 1 and len(cfg["commands"]) >= 2
        # A measurement at or below the ceiling passes; above it fails.
        assert check_ceiling("self-test pass", 3.0, 6.0)
        before = sys.stderr
        import io
        sys.stderr = io.StringIO()
        try:
            try:
                check_ceiling("self-test violation", 6.01, 6.0)
            except SystemExit as exc:
                assert exc.code == 1
            else:
                raise AssertionError("check_ceiling accepted a violation")
        finally:
            sys.stderr = before
        for cmd in cfg["commands"]:
            assert cmd["peak_rss_mb"].get("Darwin", 0) > 0
            assert cmd["peak_rss_mb"].get("Linux", 0) > 0
            assert cmd["peak_rss_mb"].get("Windows", 0) > 0
        print("ok  self-test: ceilings reject RSS violations")
        return 0

    cfg = load_config(args.config)
    binary = args.binary.resolve()
    if not binary.is_file():
        fail(f"binary not found: {binary}")
    if args.runs < 1:
        fail("runs must be >= 1")

    system = args.platform
    print(f"Checking CLI peak RSS ceilings ({system}, {args.runs} runs, median):")
    with tempfile.TemporaryDirectory(prefix="peekaboo-ceilings-") as tmp:
        for cmd in cfg["commands"]:
            ceilings = cmd["peak_rss_mb"]
            if system not in ceilings:
                fail(f"{cmd['id']}: no ceiling defined for {system}")
            ceiling = float(ceilings[system])
            cmd_args = list(cmd["args"])
            if cmd.get("fixture"):
                fixture = Path(tmp) / cmd["fixture"]
                subprocess.run(
                    [sys.executable, str(BENCHES / "gen_fixture.py"),
                     "--width", "1024", "--height", "1024", "--out", str(fixture)],
                    cwd=ROOT, check=True, capture_output=True, text=True,
                )
                cmd_args = [str(fixture) if a == "{fixture}" else a for a in cmd_args]
            summary = run_bench(binary, cmd_args, args.runs, system)
            measured = summary.get("peak_rss_mb_median")
            if measured is None:
                fail(f"{cmd['id']}: benchmark summary missing peak_rss_mb_median")
            check_ceiling(f"{cmd['id']} ({cmd['label']})", float(measured), ceiling)
    print("ceilings OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
