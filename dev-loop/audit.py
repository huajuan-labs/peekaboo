#!/usr/bin/env python3
"""Reproducible hard-rule audit for Peekaboo (INF-01, INF-02, INF-03).

Runs offline with the Python standard library plus `cargo metadata` and
`dev_loop.py lint`. One command checks:

  * INF-01: `peekaboo-core` has no UI, windowing or networking dependency
    (direct or transitive in the normal dependency graph).
  * INF-02: every direct dependency is MIT or Apache-2.0, and no runtime, GC,
    WebView, JS engine or bundled model-weight crate reaches `core`.
  * INF-03: `dev-loop/backlog.toml` passes `dev_loop.py lint`.
  * M4-04: the core viewer (core / app / mcp) never depends on `peekaboo-packs`,
    and no Rust source sends telemetry or performs update checks.
  * M4-01: the local OCR sidecar is a standalone Vision executable with no
    network API or model download in its build script.

Exit 0 on success, 1 on any violation.
"""
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CORE_DIR = ROOT / "crates" / "peekaboo-core"

# Crates that must never enter `core`: UI toolkits, windowing, GPU surfaces, networking.
CORE_FORBIDDEN = (
    "gpui", "winit", "tao", "gtk", "qt", "egui", "iced", "slint", "fltk",
    "webview", "webkit", "wry", "cef", "wgpu", "metal", "cocoa", "appkit",
    "x11", "wayland", "winapi", "windows-sys", "font-kit",
    "tokio", "async-std", "reqwest", "hyper", "ureq", "curl", "rustls",
    "openssl", "native-tls", "socket2", "tungstenite", "zbus", "ashpd",
)

# Crates that must not be linked into the core binary: runtimes, GC, WebView, JS, model weights.
CORE_BINARY_FORBIDDEN = (
    "v8", "deno", "boa", "quickjs", "rquickjs", "duktape", "jsparagus",
    "wasmer", "wasmtime", "onnx", "ort", "tract", "burn",
    "candle", "tch", "torch", "llama", "webview", "wry", "webkit", "cef",
)

ALLOWED_LICENSES = ("MIT", "Apache-2.0")


def matches_any(name: str, patterns: tuple[str, ...]) -> str | None:
    """Match a pattern against a crate name on `-`/`_` segment boundaries."""
    segments = re.split(r"[-_]", name.lower())
    for pat in patterns:
        if pat in segments:
            return pat
    return None


def fail(message: str) -> None:
    print(f"FAIL: {message}", file=sys.stderr)
    sys.exit(1)


def metadata() -> dict:
    out = subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--locked"],
        cwd=ROOT,
        text=True,
        encoding="utf-8",
    )
    return json.loads(out)


def reachable_from(pkg_id: str, nodes: list[dict]) -> set[str]:
    """Return the set of package ids reachable via normal + build deps from `pkg_id`."""
    by_id = {n["id"]: n for n in nodes}
    seen: set[str] = set()
    stack = [pkg_id]
    while stack:
        cur = stack.pop()
        if cur in seen or cur not in by_id:
            continue
        seen.add(cur)
        for dep in by_id[cur]["deps"]:
            if dep.get("kind") in (None, "build"):
                stack.append(dep["pkg"])
    return seen


def core_package_id(meta: dict) -> str:
    for p in meta["packages"]:
        if p["name"] == "peekaboo-core" and p["source"] is None:
            return p["id"]
    fail("peekaboo-core workspace package not found")


def check_inf_01(meta: dict) -> list[str]:
    """core must have no UI, windowing or networking dependency, direct or transitive."""
    pkgs = {p["id"]: p for p in meta["packages"]}
    core_id = core_package_id(meta)
    reachable = reachable_from(core_id, meta["resolve"]["nodes"])

    # Direct declaration check in crates/peekaboo-core/Cargo.toml (covers target-specific deps).
    manifest = tomllib.loads((CORE_DIR / "Cargo.toml").read_text(encoding="utf-8"))
    direct: set[str] = set()
    for key, val in manifest.items():
        if key == "dependencies" or (key.startswith("target.") and key.endswith(".dependencies")):
            if isinstance(val, dict):
                direct.update(val)
            elif isinstance(val, list):
                for item in val:
                    direct.update(item.get("dependencies", {}))
    for name in sorted(direct):
        if matches_any(name, CORE_FORBIDDEN):
            fail(f"INF-01: core declares forbidden dependency '{name}'")

    for pid in sorted(reachable):
        name = pkgs[pid]["name"]
        if name == "peekaboo-core":
            continue
        pat = matches_any(name, CORE_FORBIDDEN)
        if pat:
            fail(f"INF-01: core transitively depends on '{name}' (matched '{pat}')")
    print(f"ok  INF-01: core has {len(reachable) - 1} normal deps, none UI/windowing/network")
    return sorted(pkgs[p]["name"] for p in reachable if p != core_id)


def spdx_allows(expr: str | None) -> bool:
    """True when the SPDX expression offers MIT or Apache-2.0 as a choice."""
    if not expr:
        return False
    tokens = set(re.split(r"[\s()]+", expr))
    return any(lic in tokens for lic in ALLOWED_LICENSES)


def check_inf_02(meta: dict, core_transitive: list[str]) -> None:
    """Every direct dependency is MIT or Apache-2.0; no forbidden runtime in core."""
    pkgs = {p["id"]: p for p in meta["packages"]}
    workspace = {p["id"] for p in meta["packages"] if p["source"] is None}
    by_name_normal: dict[str, str] = {}
    for p in meta["packages"]:
        if p["source"] is not None:
            by_name_normal.setdefault(p["name"], p.get("license") or "")

    direct_external: set[str] = set()
    for p in meta["packages"]:
        if p["id"] not in workspace:
            continue
        for dep in p["dependencies"]:
            if dep.get("kind") is None and dep["name"] in by_name_normal:
                direct_external.add(dep["name"])
    for name in sorted(direct_external):
        lic = by_name_normal[name]
        if not spdx_allows(lic):
            fail(f"INF-02: direct dependency '{name}' has licence {lic!r} (need MIT or Apache-2.0)")
    print(f"ok  INF-02: {len(direct_external)} direct external deps all MIT / Apache-2.0")

    for name in core_transitive:
        pat = matches_any(name, CORE_BINARY_FORBIDDEN)
        if pat:
            fail(f"INF-02: core links forbidden crate '{name}' (matched '{pat}')")
    print(f"ok  INF-02: no runtime / GC / WebView / JS / model-weight crate in core")


def check_inf_03() -> None:
    """The dev-loop backlog must pass lint (schema, ids, cycles, acceptance/verify)."""
    subprocess.run([sys.executable, str(ROOT / "dev-loop" / "dev_loop.py"), "lint"], cwd=ROOT, check=True)
    print("ok  INF-03: dev-loop backlog lint passes")


def self_test() -> None:
    """Prove the checks reject violations (no vacuous passes)."""
    assert matches_any("gpui", CORE_FORBIDDEN) == "gpui"
    assert matches_any("gpui-macros", CORE_FORBIDDEN) == "gpui"
    assert matches_any("tokio-util", CORE_FORBIDDEN) == "tokio"
    assert matches_any("wasm-bindgen-macro-support", CORE_BINARY_FORBIDDEN) is None
    assert matches_any("ort", CORE_BINARY_FORBIDDEN) == "ort"
    assert spdx_allows("MIT OR Apache-2.0")
    assert spdx_allows("MIT OR Apache-2.0 OR Zlib")
    assert not spdx_allows("GPL-3.0")
    assert not spdx_allows(None)
    assert any(m in "send_telemetry()" for m in TELEMETRY_MARKERS)
    # Synthetic core graph containing a forbidden network crate must be rejected.
    fake_meta = {
        "packages": [
            {"id": "core", "name": "peekaboo-core", "source": None},
            {"id": "reqwest", "name": "reqwest", "source": "registry"},
        ],
        "resolve": {"nodes": [
            {"id": "core", "deps": [{"pkg": "reqwest"}]},
            {"id": "reqwest", "deps": []},
        ]},
    }
    before = sys.stderr
    import io
    sys.stderr = io.StringIO()
    try:
        check_inf_01(fake_meta)
    except SystemExit as e:
        assert e.code == 1
    else:
        raise AssertionError("check_inf_01 accepted a forbidden network crate")
    finally:
        sys.stderr = before
    print("ok  self-test: audit rejects forbidden deps and licences")


TELEMETRY_MARKERS = (
    "telemetry", "analytics", "posthog", "sentry", "mixpanel",
    "check_for_update", "update_check", "send_event", "track_event",
)
VIEWER_CRATES = ("peekaboo-core", "peekaboo-app", "peekaboo-mcp")


def check_m4_04(meta: dict) -> None:
    """AI packs are opt-in sidecars: viewer crates never link them; no telemetry."""
    pkgs = {p["id"]: p for p in meta["packages"]}
    for viewer in VIEWER_CRATES:
        pid = next(
            (p["id"] for p in meta["packages"] if p["name"] == viewer and p["source"] is None),
            None,
        )
        if pid is None:
            fail(f"M4-04: workspace crate '{viewer}' not found")
        for rid in reachable_from(pid, meta["resolve"]["nodes"]):
            if pkgs[rid]["name"] == "peekaboo-packs":
                fail(f"M4-04: '{viewer}' depends on peekaboo-packs (must stay offline)")
    packs_pid = next(
        (p["id"] for p in meta["packages"] if p["name"] == "peekaboo-packs" and p["source"] is None),
        None,
    )
    if packs_pid is None:
        fail("M4-04: workspace crate 'peekaboo-packs' not found")
    for rid in reachable_from(packs_pid, meta["resolve"]["nodes"]):
        name = pkgs[rid]["name"]
        if name == "peekaboo-packs":
            continue
        pat = matches_any(name, CORE_BINARY_FORBIDDEN)
        if pat:
            fail(f"M4-04: peekaboo-packs links forbidden crate '{name}' (matched '{pat}')")

    for path in (ROOT / "crates").glob("peekaboo-*/src/**/*.rs"):
        # i18n.rs is generated UI copy (including "no telemetry" privacy text), not code.
        if path.name == "i18n.rs":
            continue
        for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            code = line.split("//", 1)[0]
            for marker in TELEMETRY_MARKERS:
                if marker in code.lower():
                    fail(f"M4-04: telemetry/update-check marker '{marker}' in {path.relative_to(ROOT)}:{lineno}")
    print("ok  M4-04: viewer crates offline, no telemetry or automatic update checks, packs sidecar-free")


OCR_SWIFT = ROOT / "packs" / "ocr" / "peekaboo-ocr.swift"
OCR_BUILD = ROOT / "packs" / "ocr" / "build.sh"
OCR_FORBIDDEN = ("urlsession", "nsurlsession", "cfnetwork", "socket", "downloadtask")
OCR_WINDOWS_CS = ROOT / "packs" / "ocr-windows" / "peekaboo-ocr.cs"
OCR_WINDOWS_BUILD = ROOT / "packs" / "ocr-windows" / "build.ps1"
OCR_NETWORK_MARKERS = (
    "httpclient", "webclient", "webrequest", "downloadfile", "downloadstring",
    "socket", "urlsession", "nsurlsession", "cfnetwork", "downloadtask",
    "http://", "https://", "curl", "wget", "start-bitstransfer",
)


def check_m4_01() -> None:
    """The OCR pack is a local sidecar: no network API and no model download."""
    for path in (OCR_SWIFT, OCR_BUILD):
        if not path.is_file() or path.stat().st_size == 0:
            fail(f"M4-01: missing or empty OCR pack file '{path.relative_to(ROOT)}'")
    swift = OCR_SWIFT.read_text(encoding="utf-8")
    if "VNRecognizeTextRequest" not in swift:
        fail("M4-01: OCR sidecar must use the local Vision framework")
    for marker in OCR_FORBIDDEN:
        if marker in swift.lower():
            fail(f"M4-01: OCR sidecar contains network marker '{marker}'")
    build = OCR_BUILD.read_text(encoding="utf-8")
    for marker in ("curl", "wget", "invoke-webrequest", "http://", "https://"):
        if marker in build.lower():
            fail(f"M4-01: OCR build script must not download anything (found '{marker}')")
    print("ok  M4-01: local Vision OCR sidecar, offline build, no network")


def check_m4_05() -> None:
    """Windows OCR sidecar is local Windows.Media.Ocr, offline, with a thin CLI alias."""
    for path in (OCR_WINDOWS_CS, OCR_WINDOWS_BUILD):
        if not path.is_file() or path.stat().st_size == 0:
            fail(f"M4-05: missing or empty Windows OCR pack file '{path.relative_to(ROOT)}'")
    source = OCR_WINDOWS_CS.read_text(encoding="utf-8")
    if "Windows.Media.Ocr" not in source or "OcrEngine" not in source:
        fail("M4-05: Windows OCR sidecar must use the local Windows.Media.Ocr API")
    for path in (OCR_WINDOWS_CS, OCR_WINDOWS_BUILD):
        content = path.read_text(encoding="utf-8").lower()
        for marker in OCR_NETWORK_MARKERS:
            if marker in content:
                fail(f"M4-05: network marker '{marker}' in {path.relative_to(ROOT)}")
    alias = ROOT / "crates" / "peekaboo-cli" / "src" / "ocr.rs"
    if not alias.is_file() or "peekaboo-ocr.exe" not in alias.read_text(encoding="utf-8"):
        fail("M4-05: CLI ocr alias must discover the Windows .exe sidecar")
    print("ok  M4-05: offline Windows.Media.Ocr sidecar, offline build, platform-aware discovery")


def check_m4_07() -> None:
    """Windows upscale/bgremove parity uses offline GDI+ sidecars on the existing pack lifecycle."""
    paths = (
        ROOT / "packs" / "upscale-windows" / "peekaboo-upscale.cs",
        ROOT / "packs" / "upscale-windows" / "build.ps1",
        ROOT / "packs" / "bgremove-windows" / "peekaboo-bgremove.cs",
        ROOT / "packs" / "bgremove-windows" / "build.ps1",
        ROOT / "packs" / "windows-ai-smoke.ps1",
    )
    for path in paths:
        if not path.is_file() or path.stat().st_size == 0:
            fail(f"M4-07: missing or empty Windows AI sidecar file '{path.relative_to(ROOT)}'")
        content = path.read_text(encoding="utf-8").lower()
        for marker in OCR_NETWORK_MARKERS:
            if marker in content:
                fail(f"M4-07: network marker '{marker}' in {path.relative_to(ROOT)}")
    for name in ("upscale-windows", "bgremove-windows"):
        source = (ROOT / "packs" / name / f"peekaboo-{name.split('-')[0]}.cs").read_text(encoding="utf-8")
        build = (ROOT / "packs" / name / "build.ps1").read_text(encoding="utf-8")
        if "System.Drawing" not in source or "JavaScriptSerializer" not in source:
            fail(f"M4-07: {name} sidecar must use local GDI+ and line-JSON")
        if "csc.exe" not in build or "pack install" not in build:
            fail(f"M4-07: {name} build.ps1 must compile offline with csc.exe and install via pack install")
    plugins = (ROOT / "crates" / "peekaboo-app" / "src" / "plugins.rs").read_text(encoding="utf-8")
    if "pub(crate) fn binary_name(stem: &str) -> String" not in plugins:
        fail("M4-07: app plugins must append .exe for Windows sidecar discovery")
    ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    if "packs\\windows-ai-smoke.ps1" not in ci:
        fail("M4-07: CI must smoke-test the Windows AI sidecars")
    print("ok  M4-07: offline Windows GDI+ upscale/bgremove sidecars and smoke verification")


def check_print_02() -> None:
    """Windows/Linux print flows have no macOS-only placeholder and no third-party print stack."""
    for path in (
        ROOT / "crates" / "peekaboo-app" / "src" / "print_pdf.rs",
        ROOT / "crates" / "peekaboo-app" / "src" / "platform_print.rs",
        ROOT / "packs" / "print-windows" / "peekaboo-print.cs",
        ROOT / "packs" / "print-windows" / "build.ps1",
        ROOT / "packs" / "print-windows" / "smoke.ps1",
    ):
        if not path.is_file() or path.stat().st_size == 0:
            fail(f"PRINT-02: missing or empty print file '{path.relative_to(ROOT)}'")
        content = path.read_text(encoding="utf-8").lower()
        for marker in OCR_NETWORK_MARKERS:
            if marker in content:
                fail(f"PRINT-02: network marker '{marker}' in {path.relative_to(ROOT)}")
    shell = (ROOT / "crates" / "peekaboo-app" / "src" / "shell.rs").read_text(encoding="utf-8")
    if "打印面板目前仅在 macOS 可用" in shell:
        fail("PRINT-02: shell.rs still shows the macOS-only print placeholder")
    ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    if "packs\\print-windows\\smoke.ps1" not in ci:
        fail("PRINT-02: CI must smoke-test the Windows print sidecar")
    print("ok  PRINT-02: Windows print dialog sidecar, Linux lp/PDF flow and no macOS-only placeholder")


CODEC_DIR = ROOT / "packs" / "codec"
CODEC_DEPS = ("heifer", "jxl-oxide", "resvg")


def check_m3_07() -> None:
    """The codec sidecar is a standalone local pack: never a workspace member, never linked into the viewer."""
    for name in ("Cargo.toml", "Cargo.lock", "src/main.rs", "build.sh", "build.ps1"):
        path = CODEC_DIR / name
        if not path.is_file() or path.stat().st_size == 0:
            fail(f"M3-07: missing or empty codec pack file '{path.relative_to(ROOT)}'")
    manifest = (CODEC_DIR / "Cargo.toml").read_text(encoding="utf-8")
    if "[workspace]" not in manifest:
        fail("M3-07: packs/codec/Cargo.toml must declare an empty [workspace] to stay out of the root workspace")
    for dep in CODEC_DEPS:
        if dep not in manifest:
            fail(f"M3-07: codec pack must depend on '{dep}'")
    root_manifest = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    if "packs/codec" in root_manifest:
        fail("M3-07: packs/codec must not be listed in the root workspace manifest")
    for crate in sorted((ROOT / "crates").iterdir()):
        crate_manifest = crate / "Cargo.toml"
        if crate_manifest.is_file():
            text = crate_manifest.read_text(encoding="utf-8")
            for dep in CODEC_DEPS:
                if dep in text:
                    fail(f"M3-07: viewer crate '{crate.name}' must not depend on '{dep}'")
    for name in ("build.sh", "build.ps1"):
        script = (CODEC_DIR / name).read_text(encoding="utf-8")
        for marker in ("curl", "wget", "invoke-webrequest", "http://", "https://"):
            if marker in script.lower():
                fail(f"M3-07: codec build script {name} must not download anything (found '{marker}')")
    print("ok  M3-07: codec sidecar is a standalone local pack, offline build, not linked into the viewer")


PLATFORM_CODEC_DIR = ROOT / "packs" / "platform-codec"
PLATFORM_CODEC_NETWORK_MARKERS = (
    "httpclient", "webclient", "webrequest", "downloadfile", "downloadstring",
    "socket", "urlsession", "nsurlsession", "cfnetwork", "downloadtask",
    "http://", "https://", "curl", "wget", "start-bitstransfer",
    "invoke-webrequest", "invoke-restmethod",
)


def check_m3_05() -> None:
    """Platform codec shims are opt-in offline sidecars; core stays decoder-free."""
    files = {
        "peekaboo-platform-codec.swift": ("CGImageSource",),
        "peekaboo-wic.cs": ("BitmapDecoder", "Registry"),
        "build.sh": (),
        "build.ps1": (),
    }
    for name, required in files.items():
        path = PLATFORM_CODEC_DIR / name
        if not path.is_file() or path.stat().st_size == 0:
            fail(f"M3-05: missing or empty platform codec file '{path.relative_to(ROOT)}'")
        text = path.read_text(encoding="utf-8")
        for marker in required:
            if marker not in text:
                fail(f"M3-05: {name} must use '{marker}'")
        for marker in PLATFORM_CODEC_NETWORK_MARKERS:
            if marker in text.lower():
                fail(f"M3-05: network marker '{marker}' in platform-codec/{name}")
    host_manifest = (ROOT / "crates" / "peekaboo-codecs" / "Cargo.toml").read_text(encoding="utf-8")
    for forbidden in ("peekaboo-packs", "reqwest", "ureq", "curl", "heifer", "jxl-oxide"):
        if forbidden in host_manifest:
            fail(f"M3-05: peekaboo-codecs must not depend on '{forbidden}'")
    print("ok  M3-05: offline platform codec shims and decoder-free core host route")


def check_readme_sync() -> None:
    """Keep README.md (English) and README.zh-CN.md structurally in sync."""
    en = (ROOT / "README.md").read_text(encoding="utf-8")
    zh = (ROOT / "README.zh-CN.md").read_text(encoding="utf-8")
    if "](README.zh-CN.md)" not in en or "](README.md)" not in zh:
        fail("README.md and README.zh-CN.md must link to each other at the top")
    for marker in ("中文：", "中文版：", "中文索引："):
        if marker in en:
            fail(f"README.md should stay English-only (found '{marker}'); move Chinese text to README.zh-CN.md")
    en_sections = len(re.findall(r"^## ", en, re.M))
    zh_sections = len(re.findall(r"^## ", zh, re.M))
    if en_sections != zh_sections:
        fail(f"README section count drifted: README.md has {en_sections}, README.zh-CN.md has {zh_sections} (update both together)")
    link_re = re.compile(r"\]\(([^)]+)\)")
    en_links = {u for u in link_re.findall(en) if u not in ("README.zh-CN.md", "README.md")}
    zh_links = {u for u in link_re.findall(zh) if u not in ("README.zh-CN.md", "README.md")}
    if en_links != zh_links:
        missing_zh = sorted(en_links - zh_links)
        extra_zh = sorted(zh_links - en_links)
        fail(f"README links out of sync (missing in zh: {missing_zh}, extra in zh: {extra_zh})")
    print(f"ok  README.md / README.zh-CN.md in sync ({en_sections} sections, {len(en_links)} doc links)")


def check_uxh_04() -> None:
    """UI strings must live in design/i18n.json, not inline in widget code."""
    subprocess.run([sys.executable, str(ROOT / "design" / "gen_i18n.py"), "--check"], cwd=ROOT, check=True)
    print("ok  UXH-04: EN/ZH catalog in sync, no unextracted widget literals")


def check_geo_03() -> None:
    """README fact cards and canonical naming must stay in sync."""
    subprocess.run([sys.executable, str(ROOT / "dev-loop" / "geo_check.py")], cwd=ROOT, check=True)


def check_geo_01() -> None:
    """llms.txt / llms-full.txt must be reproducible from the canonical README fact card."""
    subprocess.run([sys.executable, str(ROOT / "dev-loop" / "gen_llms.py"), "--check"], cwd=ROOT, check=True)
    subprocess.run([sys.executable, str(ROOT / "dev-loop" / "geo_check.py"), "--with-llms"], cwd=ROOT, check=True)


def check_uxh_03() -> None:
    """Release lookup must be user-initiated only, never scheduled by a timer."""
    shell = (ROOT / "crates" / "peekaboo-app" / "src" / "shell.rs").read_text(encoding="utf-8")
    if shell.count("this.explicit_release_lookup(cx)") != 1:
        fail("UXH-03: release lookup must have exactly one explicit user-action entry point")
    for lineno, line in enumerate(shell.splitlines(), 1):
        if "explicit_release_lookup" in line and ("timer(" in line or "interval(" in line):
            fail(f"UXH-03: automatic release lookup detected at shell.rs:{lineno}")
    print("ok  UXH-03: release lookup is user-initiated only, no background timer")


def main() -> None:
    if "--self-test" in sys.argv:
        self_test()
        return
    meta = metadata()
    core_transitive = check_inf_01(meta)
    check_inf_02(meta, core_transitive)
    check_inf_03()
    check_m4_04(meta)
    check_m4_01()
    check_m4_05()
    check_m4_07()
    check_print_02()
    check_m3_07()
    check_m3_05()
    check_readme_sync()
    check_uxh_04()
    check_geo_03()
    check_geo_01()
    check_uxh_03()
    print("audit OK")


if __name__ == "__main__":
    main()
