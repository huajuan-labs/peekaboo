#!/usr/bin/env python3
"""Validate package-manager manifests against the published release checksums.

Every manifest must point at a tagged GitHub Release asset and carry the exact
SHA-256 recorded in packaging/releases.json (which mirrors the release's
SHA256SUMS-*.txt files). Runs offline with the Python standard library only.
"""
import json
import plistlib
import re
import struct
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PACKAGING = ROOT / "packaging"
BASE = "https://github.com/huajuan-labs/peekaboo/releases/download"


def fail(message: str) -> None:
    print(f"FAIL: {message}")
    sys.exit(1)


def check_asset(releases, version, key, file_name, sha256, where):
    release = releases.get(f"v{version}")
    if release is None:
        fail(f"{where}: no release entry for v{version} in packaging/releases.json")
    asset = release.get(key)
    if asset is None:
        fail(f"{where}: release v{version} has no asset key '{key}'")
    if asset["file"] != file_name:
        fail(f"{where}: file {file_name!r} != expected {asset['file']!r}")
    if asset["sha256"] != sha256:
        fail(f"{where}: sha256 {sha256} != release checksum {asset['sha256']}")
    print(f"ok  {where}: {file_name} sha256 {sha256[:12]}…")


def validate_homebrew(releases):
    text = (PACKAGING / "homebrew/Casks/peekaboo.rb").read_text(encoding="utf-8")
    version = re.search(r'version "([^"]+)"', text).group(1)
    sha256 = re.search(r'sha256 "([0-9a-f]{64})"', text).group(1)
    file_name = re.search(r"releases/download/v#\{version\}/([^\"]+)", text).group(1)
    check_asset(releases, version, "macos-universal", file_name, sha256, "homebrew cask")


def validate_scoop(releases):
    data = json.loads((PACKAGING / "scoop/peekaboo.json").read_text(encoding="utf-8"))
    version = data["version"]
    arch = data["architecture"]["64bit"]
    url = arch["url"]
    file_name = url.split("/releases/download/v")[1].split("/", 1)[1]
    if not url.startswith(f"{BASE}/v{version}/"):
        fail(f"scoop: unexpected url {url}")
    check_asset(releases, version, "windows-x86_64", file_name, arch["hash"], "scoop")


def validate_winget(releases):
    folder = PACKAGING / "winget/manifests/h/HuajuanLabs/Peekaboo"
    versions = [p.name for p in folder.iterdir() if p.is_dir()]
    if len(versions) != 1:
        fail(f"winget: expected one version folder, found {versions}")
    version_dir = folder / versions[0]
    base = "HuajuanLabs.Peekaboo"
    version_text = (version_dir / f"{base}.yaml").read_text(encoding="utf-8")
    installer_text = (version_dir / f"{base}.installer.yaml").read_text(encoding="utf-8")
    locale_text = (version_dir / f"{base}.locale.en-US.yaml").read_text(encoding="utf-8")
    version = re.search(r"^PackageVersion:\s*(\S+)", version_text, re.M).group(1)
    if versions[0] != version:
        fail(f"winget: folder {versions[0]} != PackageVersion {version}")
    for name, text in (("installer", installer_text), ("locale", locale_text)):
        if f"PackageVersion: {version}" not in text:
            fail(f"winget {name}: PackageVersion does not match {version}")
    for text in (version_text, installer_text, locale_text):
        if f"PackageIdentifier: {base}" not in text:
            fail(f"winget PackageIdentifier must be {base}")
    url = re.search(r"^\s*InstallerUrl:\s*(\S+)", installer_text, re.M).group(1)
    sha256 = re.search(r"^\s*InstallerSha256:\s*([0-9a-f]{64})", installer_text, re.M).group(1)
    if not url.startswith(f"{BASE}/v{version}/"):
        fail(f"winget: unexpected InstallerUrl {url}")
    file_name = url.split(f"/v{version}/", 1)[1]
    check_asset(releases, version, "windows-x86_64", file_name, sha256, "winget")


def validate_aur(releases):
    text = (PACKAGING / "aur/PKGBUILD").read_text(encoding="utf-8")
    version = re.search(r"^pkgver=(\S+)", text, re.M).group(1)
    source = re.search(r'^source=\("([^"]+)"\)', text, re.M).group(1)
    sha256 = re.search(r"^sha256sums=\('([0-9a-f]{64})'\)", text, re.M).group(1)
    if "${pkgver}" not in source:
        fail(f"aur: source must use ${{pkgver}}: {source}")
    file_name = source.split("/releases/download/v${pkgver}/", 1)[1]
    check_asset(releases, version, "linux-x86_64", file_name, sha256, "aur")


def validate_associations():
    """Ensure the OS file associations launch peekaboo-gui with the opened path."""
    plist = plistlib.loads((PACKAGING / "macos/Info.plist").read_bytes())
    if plist.get("CFBundleExecutable") != "peekaboo-gui":
        fail("Info.plist: CFBundleExecutable must be peekaboo-gui")
    doc_types = plist.get("CFBundleDocumentTypes", [])
    image_types = [
        entry for entry in doc_types
        if entry.get("CFBundleTypeRole") == "Viewer"
        and "public.image" in entry.get("LSItemContentTypes", [])
    ]
    if not image_types:
        fail("Info.plist: missing Viewer CFBundleDocumentTypes with public.image")
    print("ok  macOS Info.plist: public.image -> peekaboo-gui (Viewer)")

    desktop = (PACKAGING / "linux/peekaboo.desktop").read_text(encoding="utf-8")
    if not re.search(r"^Exec=peekaboo-gui %f$", desktop, re.M):
        fail("peekaboo.desktop: Exec must be 'peekaboo-gui %f'")
    mimes = re.search(r"^MimeType=(.+)$", desktop, re.M)
    if not mimes or "image/jpeg;" not in mimes.group(1) or "image/png;" not in mimes.group(1):
        fail("peekaboo.desktop: MimeType must declare image/jpeg and image/png")
    print("ok  Linux peekaboo.desktop: image/* -> peekaboo-gui %f")

    win = (PACKAGING / "windows/associate.ps1").read_text(encoding="utf-8")
    for needle in ("peekaboo.exe", "peekaboo-gui.exe", "assoc", "install", "remove",
                   "--allow-writes", "--dry-run"):
        if needle not in win:
            fail(f"windows/associate.ps1: must delegate opt-in association changes to peekaboo.exe ({needle})")
    if any(marker in win for marker in ("Set-ItemProperty", "New-ItemProperty", "New-Item ")):
        fail("windows/associate.ps1: must delegate to `peekaboo assoc` instead of writing the registry directly")

    assoc_rs = (ROOT / "crates/peekaboo-cli/src/assoc.rs").read_text(encoding="utf-8")
    if "format_capabilities" not in assoc_rs or "OpenWithProgids" not in assoc_rs:
        fail("crates/peekaboo-cli/src/assoc.rs: must derive formats from format_capabilities and write OpenWithProgids only")
    if r'view \"%1\"' not in assoc_rs:
        fail('crates/peekaboo-cli/src/assoc.rs: Windows launch command must invoke peekaboo.exe view "%1"')
    if "pack_for_format" not in assoc_rs or "installed_packs" not in assoc_rs:
        fail("crates/peekaboo-cli/src/assoc.rs: optional formats must be gated on installed codec packs")
    forbidden = ("UserChoice", "ContextMenuHandlers", "CurrentVersion\\\\Run", "schtasks",
                 "Register-Shell", "New-Service")
    combined = win + "\n" + assoc_rs
    for marker in forbidden:
        if marker.lower() in combined.lower():
            fail(f"Windows associations must not write {marker} (no default handler, shell extension, autostart, service or scheduled task)")
    print('ok  Windows associate.ps1 -> peekaboo.exe assoc install/remove (dry-run preview; no default handler written)')
    print('ok  Windows launch command: peekaboo.exe view "%1"; optional formats gated by installed codec packs')


def validate_dmg_recipe():
    """Ensure the styled macOS DMG is reproducible and wired into CI."""
    macos = PACKAGING / "macos"
    background_png = macos / "dmg-background.png"
    background_2x = macos / "dmg-background@2x.png"
    background_tiff = macos / "dmg-background.tiff"
    generator = macos / "make_dmg_background.swift"
    ds_store = macos / "DS_Store"
    ds_generator = macos / "make_ds_store.py"
    script = macos / "make_dmg.sh"

    for label, path in (("1x PNG", background_png), ("2x PNG", background_2x)):
        if not path.is_file():
            fail(f"DMG: missing {label} background asset packaging/macos/{path.name}")
        data = path.read_bytes()
        if len(data) < 24 or data[:8] != b"\x89PNG\r\n\x1a\n":
            fail(f"DMG: packaging/macos/{path.name} is not a valid PNG")
        width, height = struct.unpack(">II", data[16:24])
        expected = (660, 400) if path == background_png else (1320, 800)
        if (width, height) != expected:
            fail(f"DMG: {path.name} must be {expected[0]}x{expected[1]}, got {width}x{height}")
    print(f"ok  DMG background: 660x400 PNG + 1320x800 HiDPI PNG")

    if not background_tiff.is_file():
        fail("DMG: missing two-page background packaging/macos/dmg-background.tiff")
    tiff = background_tiff.read_bytes()
    if not (tiff.startswith(b"II*\x00") or tiff.startswith(b"MM\x00*")):
        fail("DMG: packaging/macos/dmg-background.tiff is not a TIFF file")
    if tiff.count(b"\x89PNG") or len(tiff) < 10_000:
        fail("DMG: packaging/macos/dmg-background.tiff looks invalid")
    print(f"ok  DMG background TIFF: {len(tiff)} bytes (two-page HiDPI)")

    if not generator.is_file():
        fail("DMG: missing background generator packaging/macos/make_dmg_background.swift")
    print("ok  DMG background generator source present")

    if not ds_generator.is_file():
        fail("DMG: missing DS_Store generator packaging/macos/make_ds_store.py")
    if not ds_store.is_file():
        fail("DMG: missing committed Finder layout packaging/macos/DS_Store")
    blob = ds_store.read_bytes()
    if not blob.startswith(b"\x00\x00\x00\x01Bud1"):
        fail("DMG: packaging/macos/DS_Store does not have the DS_Store magic header")
    needles = (
        b"WindowBounds",
        b"background.tiff",
        b"/Volumes/Peekaboo",
        "Peekaboo.app".encode("utf-16-be"),
        "Applications".encode("utf-16-be"),
    )
    for needle in needles:
        if needle not in blob:
            fail(f"DMG: DS_Store is missing expected layout marker {needle!r}")
    print(f"ok  DMG Finder layout: committed DS_Store ({len(blob)} bytes) with window bounds, background alias and icon positions")

    if not script.is_file():
        fail("DMG: missing packaging/macos/make_dmg.sh")
    text = script.read_text(encoding="utf-8")
    required = {
        "volume name Peekaboo": r'VOL_NAME=.*Peekaboo',
        "Applications symlink": r"ln -s /Applications",
        "background asset in image": r"\.background/background\.tiff",
        "committed DS_Store in image": r"cp \"?\$DS_STORE\"? .*\.DS_Store|cp \"\$DS_STORE\"",
        "compressed UDZO output": r"-format UDZO",
        "srcfolder staging": r"-srcfolder",
    }
    for label, pattern in required.items():
        if not re.search(pattern, text):
            fail(f"DMG: make_dmg.sh missing {label} ({pattern})")
    print("ok  DMG script: Peekaboo volume, TIFF background, committed DS_Store layout, Applications symlink, UDZO")

    workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
    if "packaging/macos/make_dmg.sh" not in workflow:
        fail("release.yml: macOS job must invoke packaging/macos/make_dmg.sh")
    if "hdiutil create" in workflow:
        fail("release.yml: raw hdiutil create recipe must live in packaging/macos/make_dmg.sh")
    print("ok  release.yml macOS job builds the DMG through make_dmg.sh")


def validate_license_consistency():
    root = PACKAGING.parent
    license_text = (root / "LICENSE").read_text(encoding="utf-8")
    if "Apache License" not in license_text or "Version 2.0, January 2004" not in license_text:
        fail("LICENSE must contain the verbatim Apache License 2.0 text")
    cargo = (root / "Cargo.toml").read_text(encoding="utf-8")
    if 'license = "Apache-2.0"' not in cargo:
        fail('Cargo.toml workspace license must be "Apache-2.0"')
    scoop = json.loads((PACKAGING / "scoop/peekaboo.json").read_text(encoding="utf-8"))
    if scoop.get("license") != "Apache-2.0":
        fail('scoop manifest license must be "Apache-2.0"')
    winget_root = PACKAGING / "winget/manifests/h/HuajuanLabs/Peekaboo"
    winget_versions = [p for p in winget_root.iterdir() if p.is_dir()]
    if len(winget_versions) != 1:
        fail(f"winget: expected one version folder, found {[p.name for p in winget_versions]}")
    winget = (winget_versions[0] / "HuajuanLabs.Peekaboo.locale.en-US.yaml").read_text(encoding="utf-8")
    if "License: Apache-2.0\n" not in winget + "\n":
        fail("winget manifest License must be Apache-2.0")
    aur = (PACKAGING / "aur/PKGBUILD").read_text(encoding="utf-8")
    if "license=('Apache-2.0')" not in aur:
        fail("PKGBUILD license must be ('Apache-2.0')")
    appdata = (PACKAGING / "linux/peekaboo.appdata.xml").read_text(encoding="utf-8")
    if "<project_license>Apache-2.0</project_license>" not in appdata:
        fail("appdata.xml project_license must be Apache-2.0")
    cask = (PACKAGING / "homebrew/Casks/peekaboo.rb").read_text(encoding="utf-8")
    if 'license "Apache-2.0"' not in cask:
        fail('Homebrew cask license must be "Apache-2.0"')
    notice = (root / "NOTICE").read_text(encoding="utf-8")
    if "Trademark notice" not in notice:
        fail("NOTICE must contain the trademark non-grant notice")
    print("ok  Apache-2.0 license + NOTICE consistent across manifests")


def main():
    releases = json.loads((PACKAGING / "releases.json").read_text(encoding="utf-8"))
    for version, assets in releases.items():
        for key, asset in assets.items():
            if not re.fullmatch(r"[0-9a-f]{64}", asset["sha256"]):
                fail(f"releases.json {version}/{key}: malformed sha256")
    validate_homebrew(releases)
    validate_scoop(releases)
    validate_winget(releases)
    validate_aur(releases)
    validate_associations()
    validate_dmg_recipe()
    validate_license_consistency()
    print("all manifests match the published release checksums")


if __name__ == "__main__":
    main()
