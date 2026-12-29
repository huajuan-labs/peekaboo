#!/usr/bin/env bash
# Builds and installs the local Vision person-segmentation sidecar (macOS 11+).
# No network access, no model download, no telemetry.
set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "packs/bgremove/build.sh requires macOS 11+ (Vision); on other platforms set PEEKABOO_BGREMOVE_BIN to a local backend" >&2
  exit 1
fi

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
VERSION="0.1.0"
PACKS_DIR="${PEEKABOO_PACKS_DIR:-$HOME/Library/Application Support/Peekaboo/packs}"
TARGET_DIR="$PACKS_DIR/bgremove/$VERSION"
TARGET="$TARGET_DIR/peekaboo-bgremove"

mkdir -p "$TARGET_DIR"
swiftc -O "$ROOT/packs/bgremove/peekaboo-bgremove.swift" -o "$TARGET"

MANIFEST="$PACKS_DIR/packs.json"
python3 - "$MANIFEST" <<'PY'
import json, pathlib, sys
path = pathlib.Path(sys.argv[1])
data = {"schema_version": 1, "packs": []}
if path.is_file():
    try:
        loaded = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(loaded, dict) and isinstance(loaded.get("packs"), list):
            data = loaded
    except (OSError, ValueError):
        pass
entry = {
    "name": "bgremove",
    "version": "0.1.0",
    "binary": "peekaboo-bgremove",
    "description": "Local Vision person-segmentation background removal sidecar (CPU)",
    "platforms": ["macos"],
}
data["packs"] = [p for p in data["packs"] if not (isinstance(p, dict) and p.get("name") == "bgremove")]
data["packs"].append(entry)
path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
PY

echo "installed $TARGET"
