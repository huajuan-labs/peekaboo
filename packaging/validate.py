#!/usr/bin/env python3
"""Validate package-manager manifests against the published release checksums.

Every manifest must point at a tagged GitHub Release asset and carry the exact
SHA-256 recorded in packaging/releases.json (which mirrors the release's
SHA256SUMS-*.txt files). Runs offline with the Python standard library only.
"""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PACKAGING = ROOT / "packaging"
BASE = "https://github.com/wuding129/peekaboo/releases/download"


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
    folder = PACKAGING / "winget/manifests/w/wuding129/Peekaboo"
    versions = [p.name for p in folder.iterdir() if p.is_dir()]
    if len(versions) != 1:
        fail(f"winget: expected one version folder, found {versions}")
    version_dir = folder / versions[0]
    base = f"wuding129.Peekaboo"
    version_text = (version_dir / f"{base}.yaml").read_text(encoding="utf-8")
    installer_text = (version_dir / f"{base}.installer.yaml").read_text(encoding="utf-8")
    locale_text = (version_dir / f"{base}.locale.en-US.yaml").read_text(encoding="utf-8")
    version = re.search(r"^PackageVersion:\s*(\S+)", version_text, re.M).group(1)
    if versions[0] != version:
        fail(f"winget: folder {versions[0]} != PackageVersion {version}")
    for name, text in (("installer", installer_text), ("locale", locale_text)):
        if f"PackageVersion: {version}" not in text:
            fail(f"winget {name}: PackageVersion does not match {version}")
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
    print("all manifests match the published release checksums")


if __name__ == "__main__":
    main()
