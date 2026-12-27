#!/usr/bin/env python3
"""Benchmark BRW-01 global browsing at a 100k-image fixture.

Runs `crates/peekaboo-core/examples/bench_browse.rs` in release mode and records
the measured core filtering / grouping / virtualised wall geometry numbers in
docs/benchmarks/brw-01-browse-wall.json. This measures the core model, not GPU
compositing or thumbnail decode; see docs/BENCHMARKS.md for the scope note.

Usage:
    python3 benches/browse_wall.py [--check] [--output PATH]
"""
import argparse
import datetime as dt
import json
import platform
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_OUTPUT = ROOT / "docs" / "benchmarks" / "brw-01-browse-wall.json"


def git(field: str) -> str:
    try:
        return subprocess.check_output(
            ["git", "rev-parse", "--short", field], cwd=ROOT, text=True
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--check", action="store_true", help="fail when gates miss")
    ap.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    args = ap.parse_args()

    env = dict(__import__("os").environ)
    # Worktrees share the main repository's target dir; avoid a duplicate full release build.
    main_root = ROOT.parent.parent if ROOT.parent.name == ".worktrees" else ROOT
    env.setdefault("CARGO_TARGET_DIR", str(main_root / "target"))
    raw = subprocess.check_output(
        [
            "cargo",
            "run",
            "-p",
            "peekaboo-core",
            "--locked",
            "--release",
            "--example",
            "bench_browse",
        ],
        cwd=ROOT,
        env=env,
        text=True,
    )
    data = json.loads(raw[raw.index("{"):])
    data["measured_at"] = dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds")
    data["platform"] = platform.platform()
    data["commit"] = git("HEAD")
    data["scope"] = (
        "Core browsing model only (index metadata, filtering, 6-way grouping and 2D "
        "visible-range geometry); no thumbnail decode, no GPU compositing."
    )
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {args.output}")
    print(
        f"filter query {data['filter_query_ms_median']:.2f} ms / "
        f"composite {data['filter_composite_ms_median']:.2f} ms / "
        f"wall scroll p95 {data['wall_scroll_ms_p95']:.4f} ms / "
        f"max visible cells {data['max_visible_cells']}"
    )
    gates = data.get("gate", {})
    if args.check and not all(gates.values()):
        print(f"FAIL: gates missed: {gates}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
