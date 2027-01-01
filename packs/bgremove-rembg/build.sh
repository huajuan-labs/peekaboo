#!/usr/bin/env bash
# Installs the offline rembg / U2-Net CPU background-removal sidecar into the
# local pack store as the cross-platform `bgremove` backend (AGENT-15).
# No model download, no network access, no telemetry. Explicit local opt-in.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
PACK_NAME="bgremove"
VERSION="0.2.0"
BIN_NAME="peekaboo-bgremove"
SCRIPT="$ROOT/packs/bgremove-rembg/peekaboo-bgremove-rembg.py"

case "$(uname -s)" in
  Darwin) PACKS_DIR="${PEEKABOO_PACKS_DIR:-$HOME/Library/Application Support/Peekaboo/packs}" ;;
  *) PACKS_DIR="${PEEKABOO_PACKS_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/peekaboo/packs}" ;;
esac

TARGET_DIR="$PACKS_DIR/$PACK_NAME/$VERSION"
TARGET="$TARGET_DIR/$BIN_NAME"
mkdir -p "$TARGET_DIR"
cp "$SCRIPT" "$TARGET"
chmod 755 "$TARGET"

python3 - "$PACKS_DIR" "$PACK_NAME" "$VERSION" "$BIN_NAME" "$TARGET" <<'PY'
import hashlib, json, pathlib, sys

packs_dir, name, version, bin_name, target = sys.argv[1:6]
sha = hashlib.sha256(pathlib.Path(target).read_bytes()).hexdigest()
path = pathlib.Path(packs_dir) / "packs.json"
data = {"schema_version": 1, "packs": []}
if path.is_file():
    try:
        loaded = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(loaded, dict) and isinstance(loaded.get("packs"), list):
            data = loaded
    except (OSError, ValueError):
        pass

entry = {
    "name": name,
    "version": version,
    "binary": bin_name,
    "sha256": sha,
    "platforms": ["linux", "macos", "windows"],
    "idle_secs": 30,
    "timeout_secs": 180,
    "description": (
        "Offline rembg / U2-Net CPU background-removal sidecar (transparent/white/black cutout; "
        "weights provisioned explicitly; Linux parity where no platform-native backend exists)"
    ),
    "semantic": True,
    "model_id": "u2net",
    "weight_license": "Apache-2.0",
    "commercial_use": "allowed",
}
data["packs"] = [
    p for p in data["packs"]
    if not (isinstance(p, dict) and p.get("name") == name)
]
data["packs"].append(entry)
path.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
PY

echo "installed $TARGET"
echo "recorded $PACK_NAME $VERSION in $PACKS_DIR/packs.json (sha256 verified by PackStore)"
echo "note: this pack takes precedence over the older native 0.1.0 bgremove because discovery picks the newest version"
echo "next: provision the U2-Net weights once online (see docs/REMBG.md), then run:"
echo "  peekaboo bgremove /abs/in.png --out /abs/new.png --allow-writes"
