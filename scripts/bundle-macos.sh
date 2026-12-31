#!/bin/sh
# Builds Tinta.app (macOS bundle with the app icon) into target/bundle/ by default.
# Usage: scripts/bundle-macos.sh [output-dir]
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${1:-$ROOT/target/bundle}"
APP="$OUT/Tinta.app"
VERSION="${TINTA_VERSION:-}"
[ -n "$VERSION" ] || VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/src-tauri/Cargo.toml" | head -1)"
VERSION="${VERSION#v}"

if [ -n "${TINTA_BUNDLE_BIN:-}" ]; then
  BIN="$TINTA_BUNDLE_BIN"
else
  cargo build --release --manifest-path "$ROOT/Cargo.toml"
  BIN="$ROOT/target/release/tinta"
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/tinta"
chmod +x "$APP/Contents/MacOS/tinta"
cp "$ROOT/assets/icon.icns" "$APP/Contents/Resources/icon.icns"
cp "$ROOT/LICENSE" "$ROOT/licenses/Geist-OFL.txt" "$APP/Contents/Resources/"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleExecutable</key><string>tinta</string>
  <key>CFBundleIconFile</key><string>icon.icns</string>
  <key>CFBundleIdentifier</key><string>dev.tinta.editor</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>Tinta</string>
  <key>CFBundleDisplayName</key><string>Tinta</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
PLIST

# Signs for distribution when TINTA_SIGN_IDENTITY names a "Developer ID Application" certificate.
# Without one the app still gets a local signature, which Apple Silicon needs to run it.
if [ -n "${TINTA_SIGN_IDENTITY:-}" ]; then
  codesign --force --options runtime --timestamp --sign "$TINTA_SIGN_IDENTITY" "$APP"
else
  codesign --force --sign - "$APP"
fi
codesign --verify --strict "$APP"

printf '%s\n' "$APP"
