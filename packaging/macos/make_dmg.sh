#!/usr/bin/env bash
# Build a styled drag-to-Applications macOS disk image for Peekaboo.
#
# The image gets a custom background (.background/background.png), a fixed
# 660x400 Finder window with Peekaboo.app on the left and the Applications
# symlink on the right, then is converted to a compressed read-only UDZO DMG.
#
# Usage:
#   bash packaging/macos/make_dmg.sh [APP] [OUT_DMG]
#
# Defaults:
#   APP      dist/Peekaboo.app
#   OUT_DMG  dist/Peekaboo-macos-universal.dmg
#
# Finder layout is applied with AppleScript on a writable UDRW image. In a
# headless CI runner Finder scripting may be unavailable; in that case the
# script warns and still produces a valid DMG containing the app bundle, the
# Applications symlink and the background asset.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

APP="${1:-$ROOT/dist/Peekaboo.app}"
OUT="${2:-$ROOT/dist/Peekaboo-macos-universal.dmg}"
VOL_NAME="${DMG_VOLUME_NAME:-Peekaboo}"
BG_IMAGE="$SCRIPT_DIR/dmg-background.png"
WINDOW_BOUNDS="{200, 200, 860, 600}" # 660x400, matches the background image
ICON_SIZE=128
APP_POS="{165, 195}"
APPS_POS="{495, 195}"

if [[ ! -d "$APP" ]]; then
  echo "error: app bundle not found: $APP" >&2
  exit 2
fi
if [[ ! -f "$BG_IMAGE" ]]; then
  echo "error: DMG background image not found: $BG_IMAGE" >&2
  echo "       regenerate it with: swift packaging/macos/make_dmg_background.swift packaging/macos/dmg-background.png" >&2
  exit 2
fi
if ! command -v hdiutil >/dev/null 2>&1; then
  echo "error: hdiutil is only available on macOS" >&2
  exit 2
fi

# Resolve APP and OUT to absolute paths before changing directories.
APP="$(cd "$(dirname "$APP")" && pwd)/$(basename "$APP")"
APP_NAME="$(basename "$APP")"
OUT_DIR="$(dirname "$OUT")"
mkdir -p "$OUT_DIR"
OUT="$(cd "$OUT_DIR" && pwd)/$(basename "$OUT")"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/peekaboo-dmg.XXXXXX")"
STAGE="$WORK/stage"
MOUNT="$WORK/mnt"
RW_DMG="$WORK/Peekaboo-rw.dmg"
MOUNTED=0

mount_is_present() {
  local target="$1"
  local real
  real="$(cd "$target" 2>/dev/null && pwd -P || printf '%s' "$target")"
  mount | grep -Fq " on $real " || mount | grep -Fq " on $target "
}

detach_mount() {
  local target="$1"
  local attempt
  for attempt in 1 2 3 4 5 6; do
    if ! mount_is_present "$target"; then
      return 0
    fi
    if hdiutil detach "$target" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  # Busy volumes (Spotlight/Finder still holding handles) are force-detached
  # after the graceful retries.
  hdiutil detach -force "$target" >/dev/null 2>&1 || true
  ! mount_is_present "$target"
}

cleanup() {
  local status=$?
  set +e
  if [[ "$MOUNTED" == "1" ]]; then
    detach_mount "$MOUNT"
  fi
  rm -rf "$WORK" 2>/dev/null || true
  exit "$status"
}
trap cleanup EXIT

run_with_timeout() {
  local seconds="$1"
  shift
  "$@" >"$WORK/osascript.log" 2>&1 &
  local pid=$!
  (
    sleep "$seconds"
    kill "$pid" 2>/dev/null
  ) &
  local watchdog=$!
  local status=0
  wait "$pid" || status=$?
  kill "$watchdog" 2>/dev/null || true
  wait "$watchdog" 2>/dev/null || true
  return "$status"
}

echo "Staging $APP_NAME"
mkdir -p "$STAGE" "$MOUNT"
ditto "$APP" "$STAGE/$APP_NAME"
ln -s /Applications "$STAGE/Applications"
mkdir -p "$STAGE/.background"
cp "$BG_IMAGE" "$STAGE/.background/background.png"

echo "Creating writable image ($VOL_NAME)"
if ! hdiutil create -volname "$VOL_NAME" -srcfolder "$STAGE" -ov -format UDRW \
  -quiet "$RW_DMG" >"$WORK/hdiutil.log" 2>&1; then
  cat "$WORK/hdiutil.log" >&2
  exit 1
fi

echo "Mounting writable image"
if ! hdiutil attach -readwrite -noverify -noautoopen -nobrowse \
  -mountpoint "$MOUNT" "$RW_DMG" >"$WORK/hdiutil.log" 2>&1; then
  cat "$WORK/hdiutil.log" >&2
  exit 1
fi
MOUNTED=1

# Best-effort Finder layout. Writes .DS_Store with the fixed window bounds,
# background picture and icon positions.
cat >"$WORK/layout.applescript" <<APPLESCRIPT
with timeout of 60 seconds
  tell application "Finder"
    tell disk "$VOL_NAME"
      open
      set current view of container window to icon view
      set toolbar visible of container window to false
      set statusbar visible of container window to false
      set bounds of container window to $WINDOW_BOUNDS
      set viewOptions to the icon view options of container window
      set arrangement of viewOptions to not arranged
      set icon size of viewOptions to $ICON_SIZE
      set background picture of viewOptions to ((POSIX file "$MOUNT/.background/background.png") as alias)
      set position of item "$APP_NAME" of container window to $APP_POS
      set position of item "Applications" of container window to $APPS_POS
      close
      open
      update without registering applications
      delay 1
      close
    end tell
  end tell
end timeout
APPLESCRIPT

LAYOUT_OK=0
if command -v osascript >/dev/null 2>&1 \
  && run_with_timeout 45 osascript "$WORK/layout.applescript"; then
  LAYOUT_OK=1
  echo "Applied Finder background and icon layout"
  sleep 1
else
  echo "warning: Finder AppleScript layout failed (headless CI?); continuing without .DS_Store layout" >&2
  if [[ -s "$WORK/osascript.log" ]]; then
    sed 's/^/  osascript: /' "$WORK/osascript.log" >&2 || true
  fi
fi

echo "Detaching writable image"
if ! detach_mount "$MOUNT"; then
  echo "error: failed to detach $MOUNT" >&2
  exit 1
fi
MOUNTED=0

echo "Converting to compressed UDZO image"
if ! hdiutil convert "$RW_DMG" -format UDZO -imagekey zlib-level=9 -ov \
  -o "$OUT" >"$WORK/hdiutil.log" 2>&1; then
  cat "$WORK/hdiutil.log" >&2
  exit 1
fi

echo "Created $OUT ($(du -h "$OUT" | cut -f1))"
if [[ "$LAYOUT_OK" != "1" ]]; then
  echo "note: DMG is valid with app + Applications symlink + background, but Finder icon layout was not applied" >&2
fi
