#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
DIST_MODE=false
if [[ "${1:-}" == "--dist" ]]; then
  DIST_MODE=true
fi

VERSION="$(awk -F'"' '/^version *=/{print $2; exit}' "$ROOT_DIR/Cargo.toml")"
BIN_SRC="$ROOT_DIR/target/release/CrossOver"

if [[ "$DIST_MODE" == true ]]; then
  APP_NAME="CrossOver.app"
  APP_DIR="$ROOT_DIR/target/release/dist/$APP_NAME"
else
  APP_NAME="CrossOver Rust.app"
  APP_DIR="$ROOT_DIR/target/release/$APP_NAME"
fi

if [[ ! -f "$BIN_SRC" ]]; then
  echo "Building release binary..."
  (cd "$ROOT_DIR" && cargo build --release)
fi

rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$BIN_SRC" "$APP_DIR/Contents/MacOS/CrossOver"
chmod +x "$APP_DIR/Contents/MacOS/CrossOver"

# Bundle our custom open-source Ferris x CrossOver icon in --dist builds;
# for local personal installs, optionally reuse local icon assets if present.
if [[ "$DIST_MODE" == true ]]; then
  if [[ -f "$ROOT_DIR/assets/CrossOverRS.icns" ]]; then
    cp "$ROOT_DIR/assets/CrossOverRS.icns" "$APP_DIR/Contents/Resources/CrossOver.icns"
  fi
else
  for candidate in "$HOME/Applications/CrossOver.app/Contents/Resources" "/Applications/CrossOver.app/Contents/Resources"; do
    if [[ -d "$candidate" ]]; then
      for icon in Assets.car CrossOver.icns c4pIcon.icns cxarchive.icns exeIcon.icns genericDocumentIcon.icns lnkIcon.icns tieIcon.icns app-icon-roundrect-mask.png; do
        if [[ -f "$candidate/$icon" ]]; then
          cp "$candidate/$icon" "$APP_DIR/Contents/Resources/$icon"
        fi
      done
      break
    fi
  done
  if [[ ! -f "$APP_DIR/Contents/Resources/CrossOver.icns" && -f "$ROOT_DIR/assets/CrossOverRS.icns" ]]; then
    cp "$ROOT_DIR/assets/CrossOverRS.icns" "$APP_DIR/Contents/Resources/CrossOver.icns"
  fi
fi

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>English</string>
  <key>CFBundleDisplayName</key>
  <string>CrossOver</string>
  <key>CFBundleExecutable</key>
  <string>CrossOver</string>
  <key>CFBundleIconFile</key>
  <string>CrossOver</string>
  <key>CFBundleIconName</key>
  <string>CrossOver</string>
  <key>CFBundleIdentifier</key>
  <string>com.crossover-rs.CrossOver</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>CrossOver</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION%.*}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSRequiresAquaSystemAppearance</key>
  <false/>
  <key>NSAppleEventsUsageDescription</key>
  <string>CrossOver controls Terminal to open a shell for use with a given bottle.</string>
  <key>NSCameraUsageDescription</key>
  <string>A Windows application is trying to access the camera.</string>
  <key>NSMicrophoneUsageDescription</key>
  <string>A Windows application is trying to access the microphone.</string>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeExtensions</key>
      <array><string>cxarchive</string></array>
      <key>CFBundleTypeIconFile</key>
      <string>cxarchive</string>
      <key>CFBundleTypeName</key>
      <string>CrossOver Bottle Archive</string>
      <key>CFBundleTypeRole</key>
      <string>Viewer</string>
    </dict>
    <dict>
      <key>CFBundleTypeExtensions</key>
      <array><string>lnk</string></array>
      <key>CFBundleTypeIconFile</key>
      <string>lnkIcon</string>
      <key>CFBundleTypeName</key>
      <string>Windows Shortcut</string>
      <key>CFBundleTypeRole</key>
      <string>Editor</string>
    </dict>
    <dict>
      <key>CFBundleTypeExtensions</key>
      <array><string>exe</string><string>msi</string></array>
      <key>CFBundleTypeIconFile</key>
      <string>exeIcon</string>
      <key>CFBundleTypeName</key>
      <string>Microsoft Windows application</string>
      <key>CFBundleTypeRole</key>
      <string>Viewer</string>
    </dict>
    <dict>
      <key>CFBundleTypeExtensions</key>
      <array><string>c4p</string></array>
      <key>CFBundleTypeIconFile</key>
      <string>c4pIcon</string>
      <key>CFBundleTypeName</key>
      <string>CrossOver Installation Profile</string>
      <key>CFBundleTypeRole</key>
      <string>Editor</string>
    </dict>
    <dict>
      <key>CFBundleTypeExtensions</key>
      <array><string>tie</string></array>
      <key>CFBundleTypeIconFile</key>
      <string>tieIcon</string>
      <key>CFBundleTypeName</key>
      <string>CrossOver CrossTie File</string>
      <key>CFBundleTypeRole</key>
      <string>Viewer</string>
    </dict>
  </array>
  <key>CFBundleURLTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeRole</key>
      <string>Viewer</string>
      <key>CFBundleURLName</key>
      <string>CrossOver CrossTie URL</string>
      <key>CFBundleURLSchemes</key>
      <array><string>com-codeweavers-crossover-crosstie</string></array>
    </dict>
  </array>
</dict>
</plist>
EOF

codesign --force --deep --sign - "$APP_DIR" 2>/dev/null || true
echo "Bundled: $APP_DIR"

if [[ "$DIST_MODE" == true ]]; then
  ZIP_PATH="$ROOT_DIR/target/release/CrossOver-RS-v${VERSION}-macos-arm64.zip"
  rm -f "$ZIP_PATH"
  (cd "$ROOT_DIR/target/release/dist" && ditto -c -k --sequesterRsrc --keepParent "$APP_NAME" "$ZIP_PATH")
  echo "Release archive: $ZIP_PATH"
fi
