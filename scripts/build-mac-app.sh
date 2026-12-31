#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_NAME="H-Cue.app"
BUILD_APP="$ROOT_DIR/target/release/$APP_NAME"
INSTALL=0
ENABLE_AUTOSTART=0

for arg in "$@"; do
  case "$arg" in
    --install) INSTALL=1 ;;
    --enable-autostart) ENABLE_AUTOSTART=1 ;;
    -h|--help)
      echo "Usage: $0 [--install] [--enable-autostart]"
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 2
      ;;
  esac
done

echo "[1/5] Building Rust backend (hcue-prewarm release)..."
(cd "$ROOT_DIR" && cargo build --release --bin hcue-prewarm)

echo "[2/5] Generating AppIcon.icns from assets/app.ico..."
TMP_ICON_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_ICON_DIR"' EXIT
ICONSET_DIR="$TMP_ICON_DIR/AppIcon.iconset"
mkdir -p "$ICONSET_DIR"

swift - "$ROOT_DIR/assets/app.ico" "$ICONSET_DIR" <<'SWIFT'
import AppKit
import Foundation

let args = CommandLine.arguments
let src = URL(fileURLWithPath: args[1])
let outDir = URL(fileURLWithPath: args[2])

guard let img = NSImage(contentsOf: src) else {
    fputs("Failed to load icon image: \(src.path)\n", stderr)
    exit(1)
}

let specs: [(String, Int)] = [
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
]

for (name, px) in specs {
    guard let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil,
        pixelsWide: px,
        pixelsHigh: px,
        bitsPerSample: 8,
        samplesPerPixel: 4,
        hasAlpha: true,
        isPlanar: false,
        colorSpaceName: .deviceRGB,
        bytesPerRow: 0,
        bitsPerPixel: 0
    ) else {
        fputs("Failed to allocate bitmap for \(name)\n", stderr)
        exit(1)
    }
    rep.size = NSSize(width: px, height: px)
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    NSGraphicsContext.current?.imageInterpolation = .high
    img.draw(in: NSRect(x: 0, y: 0, width: px, height: px), from: .zero, operation: .copy, fraction: 1.0)
    NSGraphicsContext.restoreGraphicsState()
    guard let png = rep.representation(using: .png, properties: [:]) else {
        fputs("Failed to encode PNG for \(name)\n", stderr)
        exit(1)
    }
    try png.write(to: outDir.appendingPathComponent(name))
}
SWIFT

iconutil -c icns "$ICONSET_DIR" -o "$TMP_ICON_DIR/AppIcon.icns"

echo "[3/5] Compiling native macOS menu bar shell (HCueApp.swift)..."
mkdir -p "$ROOT_DIR/target/release"
swiftc -O \
  -framework AppKit \
  -framework WebKit \
  -framework Security \
  "$ROOT_DIR/macos/HCueApp.swift" \
  -o "$TMP_ICON_DIR/H-Cue"

echo "[4/5] Assembling $BUILD_APP..."
rm -rf "$BUILD_APP"
mkdir -p "$BUILD_APP/Contents/MacOS" "$BUILD_APP/Contents/Resources"
cp "$ROOT_DIR/macos/Info.plist" "$BUILD_APP/Contents/Info.plist"
cp "$TMP_ICON_DIR/AppIcon.icns" "$BUILD_APP/Contents/Resources/AppIcon.icns"
cp "$TMP_ICON_DIR/H-Cue" "$BUILD_APP/Contents/MacOS/H-Cue"
cp "$ROOT_DIR/target/release/hcue-prewarm" "$BUILD_APP/Contents/MacOS/hcue-prewarm"
chmod +x "$BUILD_APP/Contents/MacOS/H-Cue" "$BUILD_APP/Contents/MacOS/hcue-prewarm"

echo "[5/5] Ad-hoc signing $BUILD_APP..."
codesign --force --deep --sign - "$BUILD_APP"

if [ "$INSTALL" -eq 1 ]; then
  echo "Stopping existing H-Cue / hcue-prewarm ui processes..."
  pkill -x "H-Cue" 2>/dev/null || true
  pkill -f "hcue-prewarm ui" 2>/dev/null || true
  sleep 0.5

  DEST="/Applications/$APP_NAME"
  STAGING="/Applications/.${APP_NAME}.new.$$"
  rm -rf "$STAGING"
  cp -R "$BUILD_APP" "$STAGING"
  rm -rf "$DEST"
  mv "$STAGING" "$DEST"
  echo "Installed to $DEST"
fi

if [ "$ENABLE_AUTOSTART" -eq 1 ]; then
  PLIST="$HOME/Library/LaunchAgents/com.hcue.app.plist"
  mkdir -p "$(dirname "$PLIST")"
  cat > "$PLIST" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.hcue.app</string>
    <key>ProgramArguments</key>
    <array>
        <string>/Applications/H-Cue.app/Contents/MacOS/H-Cue</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
PLIST
  plutil -lint "$PLIST"
  echo "Enabled LaunchAgent autostart at $PLIST"
fi
