#!/usr/bin/env bash
# Optional Developer ID signing + notarization for the CI-built Peekaboo.app.
#
# The release workflow (.github/workflows/release.yml) ad-hoc signs the app on
# every release; this script is the documented manual path once a Developer ID
# Application certificate exists. It staples the notarization ticket to the
# .app and repackages the zip so that Gatekeeper accepts it without the
# right-click → Open workaround.
#
# Prerequisites (one-time, on a macOS machine with the certificate in the keychain):
#   xcrun notarytool store-credentials "PEEKABOO_NOTARY" \
#     --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_PASSWORD"
#
# Usage:
#   DEVELOPER_ID="Developer ID Application: Your Name (TEAMID)" \
#     bash packaging/macos/notarize.sh [APP] [ZIP]
set -euo pipefail

APP="${1:-dist/Peekaboo.app}"
ZIP="${2:-dist/Peekaboo-macos-universal.zip}"
PROFILE="${NOTARY_PROFILE:-PEEKABOO_NOTARY}"

if [[ -z "${DEVELOPER_ID:-}" ]]; then
  echo "DEVELOPER_ID is required, e.g. 'Developer ID Application: Your Name (TEAMID)'" >&2
  exit 2
fi
if [[ ! -d "$APP" ]]; then
  echo "app bundle not found: $APP (build it with .github/workflows/release.yml first)" >&2
  exit 2
fi
if ! command -v xcrun >/dev/null; then
  echo "xcrun is only available on macOS with Xcode command-line tools" >&2
  exit 2
fi

echo "1/6 Developer ID signing with hardened runtime + timestamp"
codesign --force --deep --options runtime --timestamp --sign "$DEVELOPER_ID" "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"

echo "2/6 Package for notarization"
mkdir -p "$(dirname "$ZIP")"
ditto -c -k --keepParent "$APP" "$ZIP"

echo "3/6 Submit to Apple notary service and wait"
xcrun notarytool submit "$ZIP" --keychain-profile "$PROFILE" --wait

echo "4/6 Staple the ticket to the app bundle"
xcrun stapler staple "$APP"

echo "5/6 Repackage zipped app with stapled ticket"
ditto -c -k --keepParent "$APP" "$ZIP"

echo "6/6 Validate stapled ticket and Gatekeeper assessment"
xcrun stapler validate "$APP"
spctl -a -vvv -t install "$APP"

echo "Notarized and stapled: $ZIP"
echo "Refresh dist/SHA256SUMS-macos-universal.txt and packaging/releases.json before publishing."
