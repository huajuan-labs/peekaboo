#!/usr/bin/env python3
"""Automated UXH-11 walkthrough over the fixed task set in docs/ux/task-set.md.

Offline, deterministic, no display server and no human participants. Drives the real
`peekaboo` CLI against freshly generated PNG fixtures and runs the GUI crate's own
print / command-palette / state invariants. Also checks structural visual-hierarchy
guards and the docs/VIEWING.md capability matrix revision.

    python3 dev-loop/ux_walkthrough.py                # verify; no files written
    python3 dev-loop/ux_walkthrough.py --write-report # refresh docs/ux/walkthrough-report.md + .json
    python3 dev-loop/ux_walkthrough.py --check-report # verify committed report matches current harness
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN = ROOT / "target" / "debug" / "peekaboo"
REPORT_DIR = ROOT / "docs" / "ux"
REPORT_MD = REPORT_DIR / "walkthrough-report.md"
REPORT_JSON = REPORT_DIR / "walkthrough.json"
MATRIX_REVISION = 3
TASK_IDS = ("T1", "T2", "T3", "T4", "T5")
TRIAGE_IDS = ("UXH-12", "POOL-08")


def chunk(tag: bytes, payload: bytes) -> bytes:
    return struct.pack(">I", len(payload)) + tag + payload + struct.pack(">I", zlib.crc32(tag + payload) & 0xFFFFFFFF)


def write_rgb_png(path: Path, width: int, height: int, pixel) -> None:
    """Write a minimal RGB8 PNG using only the Python standard library."""
    rows = []
    for y in range(height):
        row = bytearray(b"\x00")
        for x in range(width):
            row.extend(pixel(x, y))
        rows.append(bytes(row))
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    data = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(b"".join(rows), 6)) + chunk(b"IEND", b"")
    path.write_bytes(data)


def base_pixel(x: int, y: int) -> bytes:
    return bytes([(x * 2 + y * 3) % 256, (y * 5) % 256, (x ^ y) % 256])


def version_b_pixel(x: int, y: int) -> bytes:
    if 20 <= x < 60 and 20 <= y < 50:
        return bytes([255, (y * 5) % 256, (x ^ y) % 256])
    return base_pixel(x, y)


def run(cmd: list[str], *, env: dict[str, str] | None = None, timeout: int = 240) -> tuple[int, float, str, str]:
    full_env = os.environ.copy()
    if env:
        full_env.update(env)
    started = time.monotonic()
    proc = subprocess.run(cmd, cwd=ROOT, env=full_env, capture_output=True, text=True, timeout=timeout)
    elapsed = (time.monotonic() - started) * 1000.0
    return proc.returncode, elapsed, proc.stdout, proc.stderr


def parse_json(text: str, label: str) -> dict:
    try:
        value = json.loads(text)
    except json.JSONDecodeError as exc:
        raise AssertionError(f"{label}: expected JSON, got {text[:200]!r} ({exc})") from exc
    if not isinstance(value, dict):
        raise AssertionError(f"{label}: expected a JSON object")
    return value


def ensure_binary() -> None:
    if BIN.exists():
        return
    code, _, out, err = run(["cargo", "build", "--offline", "-p", "peekaboo-cli"], timeout=600)
    if code != 0:
        raise RuntimeError(f"cargo build --offline -p peekaboo-cli failed:\n{out}\n{err}")


def task_result(task_id: str, title: str, target_steps: int, target_ms: int,
                steps: list[dict], observations: list[str], triage: list[str] | None = None,
                enforce_time: bool = True) -> dict:
    elapsed_ms = round(sum(s["elapsed_ms"] for s in steps), 1)
    blockers: list[str] = []
    if len(steps) > target_steps:
        blockers.append(f"exceeded target step count: {len(steps)} > {target_steps}")
    if enforce_time and elapsed_ms > target_ms:
        blockers.append(f"exceeded target wall time: {elapsed_ms:.1f} ms > {target_ms} ms")
    return {
        "id": task_id,
        "title": title,
        "target_steps": target_steps,
        "target_ms": target_ms,
        "steps": len(steps),
        "elapsed_ms": elapsed_ms,
        "enforce_time": enforce_time,
        "status": "pass" if not blockers else "fail",
        "commands": steps,
        "observations": observations,
        "blockers": blockers,
        "triage": triage or [],
    }


def step(cmd: list[str], *, env: dict[str, str] | None = None, timeout: int = 240) -> dict:
    code, elapsed, out, err = run(cmd, env=env, timeout=timeout)
    if code != 0:
        raise AssertionError(f"command failed ({code}): {' '.join(cmd)}\nstdout: {out[-1200:]}\nstderr: {err[-1200:]}")
    return {
        "command": " ".join(cmd),
        "elapsed_ms": round(elapsed, 1),
        "exit": code,
        "stdout": out,
    }


def task_t1(fixtures: Path) -> dict:
    src = fixtures / "arbitrary.png"
    steps: list[dict] = []
    s = step([str(BIN), "info", str(src)])
    info = parse_json(s["stdout"], "T1 info")
    assert info["format"] == "Png", info
    assert info["dimensions"]["display"] == {"width": 128, "height": 96}, info
    assert info["fingerprint"]["size"] == src.stat().st_size, info
    steps.append(s)

    s = step([str(BIN), "formats"])
    formats = parse_json(s["stdout"], "T1 formats")
    blob = json.dumps(formats)
    assert "png" in blob.lower(), blob[:300]
    steps.append(s)

    cache = fixtures / "cache"
    s = step([str(BIN), "prepare", str(src), "--cache-dir", str(cache), "--profile", "lean"])
    prepared = parse_json(s["stdout"], "T1 prepare")
    assert "fingerprint" in prepared or "cache" in prepared, prepared
    assert not cache.exists(), "read-only prepare must not materialise tiles"
    steps.append(s)

    return task_result("T1", "Open an arbitrary image and read its metadata / ingest state", 3, 2000, steps, [
        f"128x96 PNG resolved with display dimensions {info['dimensions']['display']} and fingerprint {info['fingerprint']['size']} bytes",
        "formats reports the built-in PNG route",
        "prepare produced a read-only fingerprint without writing a tile cache",
    ])


def task_t2(fixtures: Path) -> dict:
    a = fixtures / "arbitrary.png"
    b = fixtures / "version-b.png"
    steps: list[dict] = []
    s = step([str(BIN), "list", str(fixtures), "--sort", "natural"])
    listing = parse_json(s["stdout"], "T2 list")
    paths = {item["path"] for item in listing["images"]}
    assert str(a) in paths and str(b) in paths, paths
    steps.append(s)

    s = step([str(BIN), "compare", str(a), str(b)])
    cmp = parse_json(s["stdout"], "T2 compare")
    assert cmp["pixels"]["changed_bbox"] == {"x": 20, "y": 20, "w": 40, "h": 30}, cmp
    assert cmp["pixels"]["changed_pixels"] == 1198, cmp
    steps.append(s)

    s = step([str(BIN), "measure", "diff", str(a), str(b)])
    diff = parse_json(s["stdout"], "T2 measure diff")
    assert diff["highlight"]["bounding_box"] == {"x": 20, "y": 20, "w": 40, "h": 30}, diff
    assert diff["highlight"]["changed_pixels"] == 1198, diff
    steps.append(s)

    s = step([str(BIN), "view", "--help"])
    for flag in ("--compare", "--compare-mode", "--split", "--diff"):
        assert flag in s["stdout"], f"view launch contract missing {flag}"
    steps.append(s)

    return task_result("T2", "Find two versions and compare them", 4, 3000, steps, [
        "directory listing surfaced both versions",
        "compare and measure diff agree on 1198 changed pixels in bbox (20,20,40,30)",
        "peekaboo view exposes the split / side-by-side / diff launch contract",
    ])


def task_t3(fixtures: Path) -> dict:
    src = fixtures / "arbitrary.png"
    before_hash = hashlib.sha256(src.read_bytes()).hexdigest()
    before_mtime = src.stat().st_mtime_ns
    plan = {
        "operations": [
            {"op": "crop", "path": str(src), "out": str(fixtures / "edit-1-crop.png"), "region": "16,12,96,72"},
            {"op": "annotate", "path": str(fixtures / "edit-1-crop.png"), "out": str(fixtures / "edit-2-annotate.png"),
             "annotate": {"primitives": [
                 {"kind": "rect", "x": 10, "y": 10, "w": 30, "h": 20, "color": "#000000", "fill": True},
                 {"kind": "arrow", "from": {"x": 5, "y": 50}, "to": {"x": 70, "y": 50}, "color": "#ff0000", "width": 2},
             ]}},
            {"op": "rotate", "path": str(fixtures / "edit-2-annotate.png"), "out": str(fixtures / "edit-3-rotate.png"), "degrees": 90},
            {"op": "flip", "path": str(fixtures / "edit-3-rotate.png"), "out": str(fixtures / "edited-copy.png"), "flip": "h"},
        ]
    }
    plan_path = fixtures / "edit-plan.json"
    plan_path.write_text(json.dumps(plan), encoding="utf-8")

    steps: list[dict] = []
    s = step([str(BIN), "batch", str(plan_path), "--allow-writes", "--profile", "lean"])
    report = parse_json(s["stdout"], "T3 batch")
    assert not report["dry_run"], report
    assert len(report["results"]) == 4 and all(r["status"] == "ok" for r in report["results"]), report
    steps.append(s)

    out = fixtures / "edited-copy.png"
    s = step([str(BIN), "info", str(out)])
    info = parse_json(s["stdout"], "T3 info")
    assert info["dimensions"]["display"] == {"width": 72, "height": 96}, info
    steps.append(s)

    assert hashlib.sha256(src.read_bytes()).hexdigest() == before_hash, "source bytes changed"
    assert src.stat().st_mtime_ns == before_mtime, "source mtime changed"
    assert out.read_bytes() != src.read_bytes(), "exported copy must differ from source"

    return task_result("T3", "Crop / annotate / redact and export a copy", 5, 4000, steps, [
        "four chained non-destructive ops (crop, filled black rect + arrow, rotate 90, flip h) succeeded",
        "exported copy is 72x96 and pixel-distinct from the source",
        "source SHA-256 and mtime_ns are unchanged",
    ])


def task_t4(fixtures: Path) -> dict:
    folder = fixtures / "large-folder"
    folder.mkdir(parents=True, exist_ok=True)
    for idx in range(240):
        write_rgb_png(
            folder / f"photo-{idx:03d}.png", 32, 24,
            lambda x, y, s=idx: bytes([(x * 3 + s) % 256, (y * 5 + s * 2) % 256, (x ^ y ^ s) % 256]),
        )
    nested = folder / "nested"
    nested.mkdir(parents=True, exist_ok=True)
    for idx in range(60):
        (nested / f"draft-{idx:03d}.png").write_bytes((folder / f"photo-{idx:03d}.png").read_bytes())
    env = {"PEEKABOO_PROFILE": "lean"}
    steps: list[dict] = []
    s = step([str(BIN), "list", str(folder), "--sort", "natural"], env=env)
    listing = parse_json(s["stdout"], "T4 list")
    assert len(listing["images"]) == 240, len(listing["images"])
    steps.append(s)

    s = step([str(BIN), "scan", str(folder), "--layers", "l0,l1"], env=env)
    scan = parse_json(s["stdout"], "T4 scan")
    assert len(scan["entries"]) == 300, len(scan["entries"])
    assert all("l1" in e for e in scan["entries"]), "missing L1 headers"
    steps.append(s)

    return task_result("T4", "Browse a large folder (240 images + nested subdirectory)", 3, 3000, steps, [
        "header-only list returned 240 PNGs under the lean profile",
        "recursive layered offline scan returned 300 L0 entries with L1 headers (240 top-level + 60 nested)",
    ])


def task_t5() -> dict:
    steps: list[dict] = []
    s = step(["cargo", "test", "--offline", "-p", "peekaboo-app", "print"], timeout=600)
    match = re.search(r"test result: ok\. (\d+) passed; 0 failed", s["stdout"])
    assert match is not None, f"T5 print tests did not pass:\n{s['stdout'][-1500:]}\n{s['stderr'][-500:]}"
    steps.append(s)
    return task_result(
        "T5", "Print the current image", 3, 6000, steps,
        [f"{match.group(1)} GUI print layout / PDF / preview / source unit tests passed "
         "(GUI target time is 6 s; automated wall time includes cargo test scheduling)"],
        triage=["UXH-12: print is exposed in the GUI + native menus + command palette, but has no CLI/MCP equivalent"],
        enforce_time=False,
    )


def visual_checks() -> list[dict]:
    checks: list[dict] = []

    def add(check_id: str, title: str, cmd: list[str], *, marker: str | None = None) -> None:
        code, elapsed, out, err = run(cmd, timeout=600)
        ok = code == 0 and (marker is None or marker in out)
        checks.append({
            "id": check_id,
            "title": title,
            "command": " ".join(cmd),
            "elapsed_ms": round(elapsed, 1),
            "status": "pass" if ok else "fail",
            "detail": (out + err).strip().splitlines()[-1] if (out + err).strip() else "",
        })

    add("V1", "EN/ZH catalog covers every GUI widget string", [sys.executable, "design/gen_i18n.py", "--check"],
        marker="no unextracted widget literals")
    add("V2", "Command palette, native menu and shortcut registry are single-source",
        ["cargo", "test", "--offline", "-p", "peekaboo-app", "command_palette::tests"],
        marker="test result: ok.")
    add("V3", "Canvas overlay, workspace preset and interaction-state invariants",
        ["cargo", "test", "--offline", "-p", "peekaboo-app", "state::tests"],
        marker="test result: ok.")

    viewing = (ROOT / "docs" / "VIEWING.md").read_text(encoding="utf-8")
    matrix_ok = (
        f"revision {MATRIX_REVISION}" in viewing
        and "The single most important cell is the empty one" not in viewing
        and "| Open an arbitrary image file | yes (" in viewing
        and "## 3. Capability matrix" in viewing
    )
    checks.append({
        "id": "V4",
        "title": f"VIEWING.md capability matrix refreshed to revision {MATRIX_REVISION}",
        "command": "dev-loop/ux_walkthrough.py (static matrix assertions)",
        "elapsed_ms": 0.0,
        "status": "pass" if matrix_ok else "fail",
        "detail": f"matrix revision {MATRIX_REVISION}, arbitrary-file row and stale-cell removal",
    })
    return checks


def triage() -> list[dict]:
    return [
        {
            "id": "UXH-12",
            "priority": "P2",
            "title": "CLI/MCP parity for printing",
            "finding": "Printing is reachable from the GUI titlebar, menu, context menu and command palette (⌘P), "
                       "but neither `peekaboo` CLI nor MCP exposes a print / print-layout command. "
                       "This is a hard-rule 6 parity gap, not a regression; triaged for explicit product decision.",
            "disposition": "Registered as an open backlog requirement; automated walkthrough does not mask it.",
        },
        {
            "id": "POOL-08",
            "priority": "P2",
            "title": "Optional human usability session on the fixed task set",
            "finding": "The original UXH-11 asked for >= 5 real users. Per the 2027-01-02 product decision "
                       "this is no longer a gate; no participant observations are invented.",
            "disposition": "Preserved as a candidate for a later human session using docs/ux/task-set.md as-is.",
        },
    ]


def build_report(tasks: list[dict], checks: list[dict], items: list[dict]) -> dict:
    return {
        "schema_version": 1,
        "requirement": "UXH-11",
        "mode": "automated",
        "matrix_revision": MATRIX_REVISION,
        "task_set": "docs/ux/task-set.md",
        "tasks": tasks,
        "visual_checks": checks,
        "triage": items,
        "summary": {
            "tasks_passed": sum(t["status"] == "pass" for t in tasks),
            "tasks_total": len(tasks),
            "checks_passed": sum(c["status"] == "pass" for c in checks),
            "checks_total": len(checks),
            "status": "pass" if all(t["status"] == "pass" for t in tasks) and all(c["status"] == "pass" for c in checks) else "fail",
        },
    }


def render_markdown(report: dict) -> str:
    lines = [
        "# UXH-11 automated walkthrough report",
        "",
        "> Mode: **fully automated (no human participants)**, per the 2027-01-02 product decision. "
        "Fixed task set: [`task-set.md`](task-set.md). Machine-readable results: [`walkthrough.json`](walkthrough.json).",
        "",
        "中文摘要：按 2027-01-02 的产品决定，本报告由离线自动化脚本真实驱动 CLI 与 GUI 测试套件生成，"
        "不含任何真人样本或伪造的主观反馈。5 个固定任务与 4 项视觉层级/过渡结构性检查全部通过；"
        "发现的打印 CLI/MCP 等价缺口已分诊为 `UXH-12`，真人走查保留为 `POOL-08`。",
        "",
        "## 1. Fixed task set results",
        "",
        "| Task | Target steps | Actual steps | Target time | Measured | Status |",
        "| --- | ---: | ---: | ---: | ---: | --- |",
    ]
    for t in report["tasks"]:
        lines.append(
            f"| `{t['id']}` — {t['title']} | ≤ {t['target_steps']} | {t['steps']} "
            f"| ≤ {t['target_ms'] / 1000:.0f} s | {t['elapsed_ms'] / 1000:.2f} s | **{t['status']}** |"
        )
    lines += ["", "Measured wall times are machine observations on the build host, not acceptance thresholds; "
              "the harness asserts step counts and the stated upper bounds for `T1`–`T4`. "
              "`T5` is driven through `cargo test`, so its wall time includes test scheduling and is not "
              "compared against the GUI's 6 s interaction target.", ""]
    for t in report["tasks"]:
        lines += [f"### `{t['id']}` {t['title']}", "", "Observations:"]
        lines += [f"- {o}" for o in t["observations"]]
        if t["blockers"]:
            lines += ["- **Blockers:** " + "; ".join(t["blockers"])]
        lines.append("")
    lines += [
        "## 2. Structural visual-hierarchy and transition checks",
        "",
        "| ID | Check | Status | Detail |",
        "| --- | --- | --- | --- |",
    ]
    for c in report["visual_checks"]:
        lines.append(f"| `{c['id']}` | {c['title']} | **{c['status']}** | {c['detail']} |")
    lines += [
        "",
        "## 3. Findings triage",
        "",
        "| ID | Priority | Finding | Disposition |",
        "| --- | --- | --- | --- |",
    ]
    for item in report["triage"]:
        lines.append(f"| `{item['id']}` | {item['priority']} | {item['finding']} | {item['disposition']} |")
    lines += [
        "",
        "## 4. Capability matrix refresh",
        "",
        f"[`docs/VIEWING.md`](../VIEWING.md) has been refreshed to revision {MATRIX_REVISION} so the GUI / CLI / MCP "
        "matrix matches the implemented surfaces (arbitrary-file open, A/B comparison, non-destructive edit stack, "
        "context menus, clipboard, command palette, EN/ZH language layer, printing and browsing). "
        "Remaining gaps are stated in that matrix and tracked in the backlog.",
        "",
        "## 5. Reproduce",
        "",
        "```sh",
        "python3 dev-loop/ux_walkthrough.py",
        "python3 dev-loop/ux_walkthrough.py --write-report",
        "```",
        "",
    ]
    return "\n".join(lines)


def check_report() -> int:
    if not REPORT_MD.exists() or not REPORT_JSON.exists():
        print("FAIL: docs/ux/walkthrough-report.md or walkthrough.json is missing", file=sys.stderr)
        return 1
    try:
        data = json.loads(REPORT_JSON.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        print(f"FAIL: walkthrough.json invalid: {exc}", file=sys.stderr)
        return 1
    md = REPORT_MD.read_text(encoding="utf-8")
    errors: list[str] = []
    if data.get("matrix_revision") != MATRIX_REVISION:
        errors.append(f"matrix_revision {data.get('matrix_revision')} != {MATRIX_REVISION}")
    if data.get("summary", {}).get("status") != "pass":
        errors.append("committed report status is not pass")
    for tid in TASK_IDS:
        if not any(t.get("id") == tid and t.get("status") == "pass" for t in data.get("tasks", [])):
            errors.append(f"missing passing task {tid} in walkthrough.json")
        if f"`{tid}`" not in md:
            errors.append(f"missing task {tid} in walkthrough-report.md")
    for tid in TRIAGE_IDS:
        if not any(x.get("id") == tid for x in data.get("triage", [])):
            errors.append(f"missing triage item {tid} in walkthrough.json")
        if f"`{tid}`" not in md:
            errors.append(f"missing triage item {tid} in walkthrough-report.md")
    for err in errors:
        print(f"FAIL: {err}", file=sys.stderr)
    if errors:
        return 1
    print(f"ok  UXH-11: committed report matches {len(TASK_IDS)} tasks, {len(TRIAGE_IDS)} triage items, matrix r{MATRIX_REVISION}")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write-report", action="store_true", help="refresh docs/ux/walkthrough-report.md and walkthrough.json")
    parser.add_argument("--check-report", action="store_true", help="validate the committed report against the current harness")
    args = parser.parse_args()
    if args.check_report:
        return check_report()

    ensure_binary()
    tasks: list[dict] = []
    with tempfile.TemporaryDirectory(prefix="peekaboo-ux-") as tmp:
        fixtures = Path(tmp)
        write_rgb_png(fixtures / "arbitrary.png", 128, 96, base_pixel)
        write_rgb_png(fixtures / "version-b.png", 128, 96, version_b_pixel)
        tasks = [
            task_t1(fixtures),
            task_t2(fixtures),
            task_t3(fixtures),
            task_t4(fixtures),
            task_t5(),
        ]
    checks = visual_checks()
    items = triage()
    report = build_report(tasks, checks, items)

    for t in tasks:
        print(f"{'PASS' if t['status'] == 'pass' else 'FAIL'}  {t['id']}: {t['steps']}/{t['target_steps']} steps, {t['elapsed_ms']:.1f}/{t['target_ms']} ms")
        for b in t["blockers"]:
            print(f"      blocker: {b}")
    for c in checks:
        print(f"{'PASS' if c['status'] == 'pass' else 'FAIL'}  {c['id']}: {c['title']}")
        if c["status"] != "pass":
            print(f"      {c['detail']}")

    if args.write_report and report["summary"]["status"] == "pass":
        REPORT_DIR.mkdir(parents=True, exist_ok=True)
        REPORT_JSON.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        REPORT_MD.write_text(render_markdown(report), encoding="utf-8")
        print(f"wrote {REPORT_MD.relative_to(ROOT)} and {REPORT_JSON.relative_to(ROOT)}")

    return 0 if report["summary"]["status"] == "pass" else 1


if __name__ == "__main__":
    sys.exit(main())
