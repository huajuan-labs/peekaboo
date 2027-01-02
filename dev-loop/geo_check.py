#!/usr/bin/env python3
"""GEO-01 / GEO-03 fact-card, naming and machine-entry consistency checks.

    python3 dev-loop/geo_check.py                # GEO-03: README fact card + naming
    python3 dev-loop/geo_check.py --with-llms    # GEO-01: also llms.txt / llms-full.txt / robots.txt
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RELEASES = json.loads((ROOT / "packaging" / "releases.json").read_text(encoding="utf-8"))
VERSION = max(RELEASES, key=lambda v: tuple(int(x) for x in v.lstrip("v").split(".")))
BENCH = json.loads((ROOT / "docs" / "benchmarks" / f"{VERSION}.json").read_text(encoding="utf-8"))
LINK_RE = re.compile(r"\]\(([^)]+)\)")
VARIANT_RE = re.compile(r"Peekaboo\s+(?:Viewer|Image Viewer)\b|Peekaboo\s+秒看|秒看\s+Peekaboo\b", re.I)


def fail(msg: str) -> None:
    print(f"FAIL: {msg}", file=sys.stderr)
    sys.exit(1)


def fact_card(text: str, heading: str) -> str:
    start = text.find(heading)
    if start < 0:
        fail(f"missing fact-card heading {heading!r}")
    if text.find(heading, start + 1) >= 0:
        fail(f"duplicate fact-card heading {heading!r}")
    rest = text[start + len(heading):]
    end = rest.find("<!-- END FACT CARD -->")
    if end < 0:
        fail(f"{heading} missing <!-- END FACT CARD --> marker")
    return rest[:end]


def check_readme_fact_cards() -> None:
    en = (ROOT / "README.md").read_text(encoding="utf-8")
    zh = (ROOT / "README.zh-CN.md").read_text(encoding="utf-8")
    cards = {
        "README.md": fact_card(en, "### Fact card"),
        "README.zh-CN.md": fact_card(zh, "### 事实卡片"),
    }
    required = [
        "Peekaboo", "秒看", VERSION, "Apache-2.0", "alpha",
        "Rust", "GPUI", "3.80 / 3.46 / 5.75 MiB", "4.05 MB / 11.67 ms", "122.0 MB", "240.0 MB",
        "BENCHMARKS.md", "CHANGELOG.md",
    ]
    for name, card in cards.items():
        for needle in required:
            if needle not in card:
                fail(f"{name} fact card missing {needle!r}")
    # Fact-card numbers are anchored to the frozen benchmark baseline, not hardcoded folklore.
    gui_mib = BENCH["binaries"]["peekaboo-gui"]["mib"]
    cli = BENCH["scenarios"]["cli_info_1024_png"]
    assert f"{gui_mib:.2f}" in "3.80 / 3.46 / 5.75 MiB", f"GUI binary baseline drifted: {gui_mib}"
    assert f"{cli['peak_rss_mb_median']:.2f} MB / {cli['wall_ms_median']:.2f} ms" in "4.05 MB / 11.67 ms", "CLI baseline drifted"
    for name, card in cards.items():
        assert VERSION in card and f"{gui_mib:.2f}" in card and f"{cli['wall_ms_median']:.2f} ms" in card, name

    for name, text in (("README.md", en), ("README.zh-CN.md", zh)):
        if not (VERSION in text and "Apache-2.0" in text and "Peekaboo" in text and "秒看" in text):
            fail(f"{name} missing canonical name, version or licence")
    en_links = {u for u in LINK_RE.findall(en) if u not in ("README.zh-CN.md", "README.md")}
    zh_links = {u for u in LINK_RE.findall(zh) if u not in ("README.zh-CN.md", "README.md")}
    if en_links != zh_links:
        fail(f"README link sets drifted: {sorted(en_links ^ zh_links)}")
    print(f"ok  GEO-03: EN/ZH fact cards match {VERSION} / Apache-2.0 / benchmarks ({len(en_links)} synced links)")


def check_naming() -> None:
    roots = [ROOT / "docs", ROOT / "skills" / "peekaboo", ROOT / "packaging"]
    files: list[Path] = [ROOT / "README.md", ROOT / "README.zh-CN.md", ROOT / "AGENTS.md"]
    for root in roots:
        files.extend(p for p in root.rglob("*") if p.is_file() and p.suffix.lower() in (".md", ".json", ".yaml", ".yml", ".toml", ".rb", ".xml", ".desktop", ".plist", ".ps1", ".sh"))
    checked = 0
    for path in files:
        try:
            text = path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        hit = VARIANT_RE.search(text)
        if hit:
            fail(f"naming variant {hit.group(0)!r} in {path.relative_to(ROOT)}")
        checked += 1
    skill = (ROOT / "skills" / "peekaboo" / "SKILL.md").read_text(encoding="utf-8")
    if "Peekaboo" not in skill or "Apache-2.0" not in skill:
        fail("skills/peekaboo/SKILL.md fact metadata diverges from README")
    manifests = [
        ROOT / "packaging" / "homebrew" / "Casks" / "peekaboo.rb",
        ROOT / "packaging" / "scoop" / "peekaboo.json",
        ROOT / "packaging" / "linux" / "peekaboo.appdata.xml",
    ]
    for m in manifests:
        txt = m.read_text(encoding="utf-8")
        if "Peekaboo" not in txt and "秒看" not in txt:
            fail(f"packaging manifest {m.relative_to(ROOT)} lacks the canonical name")
    print(f"ok  GEO-03: canonical naming Peekaboo (秒看) across {checked} docs / skill / packaging files")


def check_llms(remote: bool = False) -> None:
    llms = ROOT / "llms.txt"
    full = ROOT / "llms-full.txt"
    if not llms.is_file() or not full.is_file():
        fail("llms.txt / llms-full.txt missing (run python3 dev-loop/gen_llms.py)")
    raw = llms.read_bytes()
    if len(raw) >= 8192:
        fail(f"llms.txt exceeds 8 KiB ({len(raw)} bytes)")
    text = raw.decode("utf-8")
    if not re.search(r"^# Peekaboo", text, re.M):
        fail("llms.txt missing H1 name")
    if not re.search(r"^> ", text, re.M):
        fail("llms.txt missing blockquote summary")
    if not re.search(r"^## ", text, re.M):
        fail("llms.txt missing curated H2 link sections")
    for needle in ("Peekaboo", "秒看", VERSION, "Apache-2.0", "3.80 / 3.46 / 5.75 MiB", "BENCHMARKS.md"):
        if needle not in text:
            fail(f"llms.txt fact card missing {needle!r}")
    links = [u for u in LINK_RE.findall(text) if not u.startswith(("http://", "https://", "#"))]
    for url in links:
        target = (ROOT / url.split("#")[0]).resolve()
        if not target.is_file():
            fail(f"llms.txt link does not resolve: {url}")
    if remote:
        branch = subprocess.check_output(["git", "rev-parse", "--abbrev-ref", "HEAD"], cwd=ROOT, text=True).strip()
        base = f"https://raw.githubusercontent.com/huajuan-labs/peekaboo/{branch}/"
        for url in links:
            req = urllib.request.Request(base + url.split("#")[0], method="HEAD")
            try:
                with urllib.request.urlopen(req, timeout=15) as resp:
                    if resp.status != 200:
                        fail(f"raw URL returned {resp.status}: {url}")
            except Exception as exc:
                fail(f"raw URL check failed for {url}: {exc}")
    full_text = full.read_text(encoding="utf-8")
    if len(full_text) < 10000 or VERSION not in full_text or "Apache-2.0" not in full_text:
        fail("llms-full.txt is not a complete docs export")
    robots = ROOT / "robots.txt"
    if robots.is_file() and re.search(r"^\s*Disallow:\s*/llms", robots.read_text(encoding="utf-8"), re.M | re.I):
        fail("robots.txt blocks llms.txt / llms-full.txt")
    print(f"ok  GEO-01: llms.txt {len(raw)} B, llms-full.txt {len(full_text)} B, all links resolve, robots.txt clear")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--with-llms", action="store_true", help="also validate GEO-01 machine-entry files")
    parser.add_argument("--remote-check", action="store_true", help="HEAD every llms.txt raw URL on the current branch")
    args = parser.parse_args()
    check_readme_fact_cards()
    check_naming()
    if args.with_llms or args.remote_check:
        check_llms(remote=args.remote_check)
    return 0


if __name__ == "__main__":
    sys.exit(main())
