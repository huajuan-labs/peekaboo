#!/usr/bin/env python3
"""Generate packaging/macos/DS_Store for the styled drag-to-Applications DMG.

The generated file is committed so make_dmg.sh never needs Finder scripting or
Python packages at build time. Regenerate it only when the layout constants
below change:

    python3 -m pip install ds_store mac_alias
    python3 packaging/macos/make_ds_store.py

Volume name and background path are encoded in the Finder background alias, so
DMG_VOLUME_NAME in make_dmg.sh must stay "Peekaboo" to keep the background.
"""

from __future__ import annotations

from datetime import datetime, timezone
from pathlib import Path

from ds_store import DSStore
from mac_alias import Alias, TargetInfo, VolumeInfo

VOLUME = "Peekaboo"
WIDTH, HEIGHT = 660, 400
TITLE_BAR = 32
ICON_SIZE = 128
APP_POS = (165, 195)
APPS_POS = (495, 195)
BACKGROUND = "background.tiff"
WINDOW_BOUNDS = "{{200, 300}, {660, 432}}"
FIXED_DATE = datetime(2026, 12, 24, 0, 0, 0, tzinfo=timezone.utc)


def background_alias() -> bytes:
    volume = VolumeInfo(VOLUME, FIXED_DATE, b"H+", 5, 0x0D02, b"\0\0")
    volume.posix_path = f"/Volumes/{VOLUME}"
    target = TargetInfo(0, BACKGROUND, 25, 26, FIXED_DATE, b"\0\0\0\0", b"\0\0\0\0")
    target.folder_name = ".background"
    target.cnid_path = [25]
    target.carbon_path = f"{VOLUME}:.background:\0{BACKGROUND}"
    target.posix_path = f"/.background/{BACKGROUND}"
    return Alias(volume=volume, target=target).to_bytes()


def main() -> None:
    out = Path(__file__).with_name("DS_Store")
    if out.exists():
        out.unlink()
    with DSStore.open(str(out), "w+") as store:
        store["."]["bwsp"] = {
            "ShowStatusBar": False,
            "ShowSidebar": False,
            "ShowToolbar": False,
            "ShowTabView": False,
            "ShowPathbar": False,
            "WindowBounds": WINDOW_BOUNDS,
        }
        store["."]["icvp"] = {
            "backgroundType": 2,
            "backgroundImageAlias": background_alias(),
            "iconSize": float(ICON_SIZE),
            "labelOnBottom": True,
            "textSize": 16.0,
            "showIconPreview": True,
            "arrangeBy": "none",
        }
        store["."]["vSrn"] = ("long", 1)
        store["Peekaboo.app"]["Iloc"] = APP_POS
        store["Applications"]["Iloc"] = APPS_POS
    print(f"wrote {out} ({out.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
