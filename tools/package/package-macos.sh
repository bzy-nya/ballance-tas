#!/usr/bin/env bash
# Build and package a self-contained macOS Ballance.app bundle, .dmg, and portable .zip.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

VERSION="${BALLANCE_VERSION:-$(awk -F'"' '/^version =/{print $2; exit}' Cargo.toml)}"
ARCH="$(uname -m)"
DIST_DIR="$ROOT/dist"
APP_DIR="$DIST_DIR/Ballance.app"
CONTENTS="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS/MacOS"
RES_DIR="$CONTENTS/Resources"
ASSETS_DST="$RES_DIR/assets"

SKIP_BUILD=0
SKIP_DMG=0
for arg in "$@"; do
  case "$arg" in
    --skip-build) SKIP_BUILD=1 ;;
    --skip-dmg) SKIP_DMG=1 ;;
    *) echo "Unknown argument: $arg" >&2; exit 1 ;;
  esac
done

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  echo "==> Building dist binaries (ballance-player, ballance-tas-gui)..."
  cargo build --profile dist -p ballance-player --bin ballance-player
  cargo build --profile dist -p ballance-tas --features gui --bin ballance-tas-gui
fi

if [[ ! -f "assets/runtime/resource.pack" ]]; then
  echo "error: assets/runtime/resource.pack not found; run: cargo run --release -p ballance-transfer -- assets --resources assets/runtime" >&2
  exit 1
fi

echo "==> Assembling $APP_DIR ..."
rm -rf "$APP_DIR"
mkdir -p "$MACOS_DIR" "$ASSETS_DST/runtime" "$ASSETS_DST/player"

cp "target/dist/ballance-player" "$MACOS_DIR/ballance-player"
chmod +x "$MACOS_DIR/ballance-player"

# Copy native runtime packs (~34 MiB) and player menu/locale assets (~876 KiB).
cp assets/runtime/shared.pack "$ASSETS_DST/runtime/"
cp assets/runtime/resource.pack "$ASSETS_DST/runtime/"
cp assets/runtime/Level_*.pack "$ASSETS_DST/runtime/"
cp assets/player/Menu.scene.json.gz "$ASSETS_DST/player/"
cp assets/player/menu.json "$ASSETS_DST/player/"
cp -R assets/player/player_locales "$ASSETS_DST/player/player_locales"

# Generate Ballance.icns from assets/icons/ballance-player.png using sips + ICNS PNG chunks.
ICON_SRC="$ROOT/assets/icons/ballance-player.png"
if [[ -f "$ICON_SRC" ]] && command -v sips >/dev/null 2>&1 && command -v python3 >/dev/null 2>&1; then
  python3 - "$ICON_SRC" "$RES_DIR/Ballance.icns" <<'PY'
import os, struct, subprocess, sys, tempfile
src, dst = sys.argv[1], sys.argv[2]
with tempfile.TemporaryDirectory() as td:
    chunks = []
    for tag, sz in [
        (b"icp4", 16), (b"icp5", 32), (b"icp6", 64),
        (b"ic07", 128), (b"ic08", 256), (b"ic09", 512), (b"ic10", 1024),
    ]:
        out = os.path.join(td, f"{sz}.png")
        subprocess.run(
            ["sips", "-s", "format", "png", "-z", str(sz), str(sz), src, "--out", out],
            check=True, stdout=subprocess.DEVNULL,
        )
        data = open(out, "rb").read()
        chunks.append(tag + struct.pack(">I", len(data) + 8) + data)
    body = b"".join(chunks)
    with open(dst, "wb") as f:
        f.write(b"icns" + struct.pack(">I", len(body) + 8) + body)
PY
fi

cat > "$CONTENTS/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>ballance-player</string>
  <key>CFBundleIconFile</key>
  <string>Ballance</string>
  <key>CFBundleIdentifier</key>
  <string>dev.ballance-tas.player</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Ballance</string>
  <key>CFBundleDisplayName</key>
  <string>Ballance</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key>
  <true/>
</dict>
</plist>
EOF

if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "$APP_DIR" >/dev/null 2>&1 || true
fi

if [[ "$SKIP_DMG" -eq 0 ]] && command -v hdiutil >/dev/null 2>&1; then
  DMG_STAGE="$(mktemp -d)"
  cp -R "$APP_DIR" "$DMG_STAGE/Ballance.app"
  ln -s /Applications "$DMG_STAGE/Applications"
  DMG_OUT="$DIST_DIR/Ballance-macOS-${ARCH}.dmg"
  rm -f "$DMG_OUT"
  hdiutil create -volname "Ballance" -srcfolder "$DMG_STAGE" -ov -format UDZO "$DMG_OUT" >/dev/null
  rm -rf "$DMG_STAGE"
  echo "==> Created $DMG_OUT ($(du -sh "$DMG_OUT" | awk '{print $1}'))"
fi

# Also emit a portable macOS archive containing TAS Studio if compiled.
if [[ -f "target/dist/ballance-tas-gui" ]]; then
  TAS_STAGE="$DIST_DIR/Ballance-TAS-macOS-${ARCH}"
  rm -rf "$TAS_STAGE"
  mkdir -p "$TAS_STAGE/assets/runtime" "$TAS_STAGE/assets/player"
  cp "target/dist/ballance-player" "$TAS_STAGE/"
  cp "target/dist/ballance-tas-gui" "$TAS_STAGE/"
  cp README.md "$TAS_STAGE/"
  cp -R "$ASSETS_DST/runtime/." "$TAS_STAGE/assets/runtime/"
  cp -R "$ASSETS_DST/player/." "$TAS_STAGE/assets/player/"
  TAS_DMG="$DIST_DIR/Ballance-Studio-macOS-${ARCH}.dmg"
  if [[ "$SKIP_DMG" -eq 0 ]] && command -v hdiutil >/dev/null 2>&1; then
    rm -f "$TAS_DMG"
    hdiutil create -volname "Ballance Studio" -srcfolder "$TAS_STAGE" -ov -format UDZO "$TAS_DMG" >/dev/null
    echo "==> Created $TAS_DMG ($(du -sh "$TAS_DMG" | awk '{print $1}'))"
  fi
  rm -rf "$TAS_STAGE"
fi
