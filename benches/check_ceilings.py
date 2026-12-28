#!/usr/bin/env python3
"""Assert CLI peak-RSS and release binary-size ceilings in CI (BENCH-01, M1-33).

Runs the CLI commands defined in benches/ceilings.json through mem.sh
(macOS/Linux) or mem.ps1 (Windows) and fails when the median peak RSS of any
command exceeds its per-platform ceiling. `--binary-sizes-only` checks the
release binary sizes in `binary_sizes_mib` instead, for all three platforms.
The ceilings and their rationale are documented in docs/BENCHMARKS.md
§Regression gates (ceilings).

Usage:
    python3 benches/check_ceilings.py [--binary PATH] [--runs N] [--config PATH]
    python3 benches/check_ceilings.py --binary-sizes-only [--release-dir PATH]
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
    sizes = cfg.get("binary_sizes_mib")
    if not isinstance(sizes, dict) or not sizes:
        raise ValueError(f"binary_sizes_mib missing or empty in {path}")
    for name, ceilings in sizes.items():
        if not isinstance(ceilings, dict) or not isinstance(name, str):
            raise ValueError(f"binary_sizes_mib[{name!r}] malformed in {path}")
        for platform_key, ceiling in ceilings.items():
            if not isinstance(ceiling, (int, float)) or ceiling <= 0:
                raise ValueError(f"binary_sizes_mib[{name!r}][{platform_key!r}] invalid in {path}")
    gui = cfg.get("gui_footprint_mb")
    if not isinstance(gui, dict) or not gui:
        raise ValueError(f"gui_footprint_mb missing or empty in {path}")
    for platform_key, ceiling in gui.items():
        if platform_key not in ("Darwin", "Linux", "Windows") or not isinstance(ceiling, (int, float)) or ceiling <= 0:
            raise ValueError(f"gui_footprint_mb[{platform_key!r}] invalid in {path}")
    return cfg


def fail(message: str) -> None:
    print(f"FAIL: {message}", file=sys.stderr)
    sys.exit(1)


def windows_program_args(args: list[str]) -> str:
    """Format argv for `mem.ps1 -ProgramArgs` as a PowerShell array literal."""
    if any("," in arg or '"' in arg for arg in args):
        fail(f"arguments containing commas or quotes are not supported on Windows: {args}")
    return ",".join(args)


def run_bench(binary: Path, args: list[str], runs: int, system: str) -> dict:
    """Invoke the platform bench script and return its parsed JSON summary."""
    if system in ("Darwin", "Linux"):
        cmd = ["bash", str(BENCHES / "mem.sh"), "--runs", str(runs), str(binary), *args]
    elif system == "Windows":
        # pwsh parses `-ProgramArgs info,C:\path` as a PowerShell array literal;
        # passing separate argv tokens binds only the first to the [string[]] parameter.
        cmd = [
            "pwsh", str(BENCHES / "mem.ps1"),
            "-Binary", str(binary), "-Runs", str(runs),
            "-ProgramArgs", windows_program_args(args),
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


def check_size_ceiling(name: str, measured: float, ceiling: float) -> bool:
    if measured > ceiling:
        fail(f"{name}: release binary {measured:.2f} MiB exceeds ceiling {ceiling:.2f} MiB")
    print(f"  ok  {name}: {measured:.2f} MiB <= {ceiling:.2f} MiB")
    return True


def check_binary_sizes(cfg: dict, release_dir: Path, system: str) -> None:
    print(f"Checking release binary sizes ({system}, {release_dir}):")
    suffix = ".exe" if system == "Windows" else ""
    for name, ceilings in cfg["binary_sizes_mib"].items():
        if system not in ceilings:
            fail(f"{name}: no size ceiling defined for {system}")
        binary = release_dir / f"{name}{suffix}"
        if not binary.is_file():
            fail(f"{name}: release binary not found: {binary}")
        measured = binary.stat().st_size / (1024 * 1024)
        check_size_ceiling(name, measured, float(ceilings[system]))
    print("binary sizes OK")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--config", type=Path, default=DEFAULT_CONFIG)
    parser.add_argument("--platform", default=platform.system(),
                        help="override platform key (Darwin/Linux/Windows), for testing")
    parser.add_argument("--binary-sizes-only", action="store_true",
                        help="check release binary sizes only (no RSS benchmark)")
    parser.add_argument("--release-dir", type=Path, default=DEFAULT_BINARY.parent,
                        help="directory containing release binaries for --binary-sizes-only")
    parser.add_argument("--self-test", action="store_true",
                        help="verify the ceiling checks reject violations without running a binary")
    args = parser.parse_args()

    cfg = load_config(args.config)

    if args.self_test:
        assert cfg["version"] == 1 and len(cfg["commands"]) >= 2
        # A measurement at or below the ceiling passes; above it fails.
        assert check_ceiling("self-test pass", 3.0, 6.0)
        assert check_size_ceiling("self-test size pass", 5.5, 6.5)
        before = sys.stderr
        import io
        sys.stderr = io.StringIO()
        try:
            for fn, label in ((check_ceiling, "self-test violation"),
                              (check_size_ceiling, "self-test size violation")):
                try:
                    fn(label, 6.01, 6.0)
                except SystemExit as exc:
                    assert exc.code == 1
                else:
                    raise AssertionError(f"{fn.__name__} accepted a violation")
        finally:
            sys.stderr = before
        for cmd in cfg["commands"]:
            assert cmd["peak_rss_mb"].get("Darwin", 0) > 0
            assert cmd["peak_rss_mb"].get("Linux", 0) > 0
            assert cmd["peak_rss_mb"].get("Windows", 0) > 0
        for name in ("peekaboo", "peekaboo-mcp", "peekaboo-gui"):
            for platform_key in ("Darwin", "Linux", "Windows"):
                assert cfg["binary_sizes_mib"][name][platform_key] > 0
        for platform_key in ("Darwin", "Linux", "Windows"):
            assert cfg["gui_footprint_mb"][platform_key] > 0
        assert windows_program_args(["info", "C:\\temp\\1024.png"]) == "info,C:\\temp\\1024.png"
        assert windows_program_args(["budget"]) == "budget"
        print("ok  self-test: ceilings reject RSS, binary-size and GUI-footprint violations")
        return 0

    if args.binary_sizes_only:
        check_binary_sizes(cfg, args.release_dir.resolve(), args.platform)
        return 0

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
