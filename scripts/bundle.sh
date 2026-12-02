#!/bin/bash
# Assembles dist/Fract.app around a built binary and signs it with the stable
# "Fract Local Signing" identity (see make-signing-identity.sh).
#   scripts/bundle.sh <path-to-binary> [version]
# Set APP=<path>.app to write somewhere else; the bundle id and signing identity
# stay the same, so the same Accessibility grant applies.
set -euo pipefail

BIN=${1:?usage: bundle.sh <binary> [version]}
VERSION=${2:-0.0.0}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
APP=${APP:-"$ROOT/dist/Fract.app"}

# Signing asks for the keychain password, so a bundle that already holds this
# exact binary with a valid signature is kept as it is. The hash of the
# unsigned binary lives next to the bundle (a file inside would break the seal).
STAMP="$APP.source-sha256"
SUM="$(shasum -a 256 "$BIN" | cut -d' ' -f1) $VERSION"
if [[ -f $STAMP && $(cat "$STAMP") == "$SUM" ]] && codesign --verify --strict "$APP" 2>/dev/null; then
  echo "unchanged $APP"
  exit 0
fi

rm -rf "$APP" "$STAMP"
mkdir -p "$APP/Contents/MacOS"
cp "$BIN" "$APP/Contents/MacOS/fract"
cat >"$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>dev.fract.Fract</string>
  <key>CFBundleName</key><string>Fract</string>
  <key>CFBundleExecutable</key><string>fract</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><true/>
</dict>
</plist>
PLIST
codesign --force --sign "Fract Local Signing" --identifier dev.fract.Fract --options runtime "$APP"
echo "$SUM" >"$STAMP"
echo "built $APP"
