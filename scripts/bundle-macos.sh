#!/usr/bin/env bash
# Build Kinora and wrap it in a macOS .app bundle (signed with your Apple Development identity
# when there is one, ad-hoc otherwise).
# Usage: scripts/bundle-macos.sh [--install]   (--install copies it to /Applications)
set -euo pipefail
cd "$(dirname "$0")/.."

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
# .cargo/config.toml points CMAKE (whisper.cpp for captions) at the Windows build machine's copy;
# use the one on this Mac instead (Homebrew: `brew install cmake`).
export CMAKE="${CMAKE:-$(command -v cmake || echo /opt/homebrew/bin/cmake)}"
cargo build --release -p kinora

APP="$CARGO_TARGET_DIR/Kinora.app"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$CARGO_TARGET_DIR/release/kinora" "$APP/Contents/MacOS/kinora"

# icon
ICONSET="$(mktemp -d)/Kinora.iconset"
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s assets/logo-1024.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) assets/logo-1024.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/Kinora.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Kinora</string>
  <key>CFBundleDisplayName</key><string>Kinora</string>
  <key>CFBundleIdentifier</key><string>com.drsamiadel.kinora</string>
  <key>CFBundleExecutable</key><string>kinora</string>
  <key>CFBundleIconFile</key><string>Kinora</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>14.4</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.video</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSCameraUsageDescription</key><string>Kinora records your webcam as a bubble on top of the screen recording.</string>
  <key>NSMicrophoneUsageDescription</key><string>Kinora records your microphone with the screen recording.</string>
  <key>NSAudioCaptureUsageDescription</key><string>Kinora records the sound your Mac plays (system audio).</string>
  <key>NSScreenCaptureUsageDescription</key><string>Kinora records your screen.</string>
  <key>NSAppleEventsUsageDescription</key><string>Kinora shows what Music or Spotify is playing in the notch and lets you pause or skip from there.</string>
</dict>
</plist>
PLIST

# Sign with a stable identity so macOS keeps the Screen Recording / Microphone grants across
# rebuilds (an ad-hoc signature changes every build and macOS then asks again).
IDENTITY="${KINORA_SIGN_IDENTITY:-$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Apple Development[^"]*\)".*/\1/p' | head -1)}"
if [[ -z "$IDENTITY" ]]; then
  echo "warning: no code-signing identity found; using ad-hoc (permissions reset on every rebuild)"
  IDENTITY="-"
fi
codesign --force --deep --sign "$IDENTITY" --identifier com.drsamiadel.kinora "$APP"
echo "Signed with: $IDENTITY"
echo "Built $APP"

if [[ "${1:-}" == "--install" ]]; then
  rm -rf /Applications/Kinora.app
  cp -R "$APP" /Applications/Kinora.app
  echo "Installed /Applications/Kinora.app"
fi
