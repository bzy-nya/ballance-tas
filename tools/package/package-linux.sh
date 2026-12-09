#!/usr/bin/env bash
# Build and package a portable Linux zip containing ballance-player,
# ballance-tas-gui, desktop entry, icon, and self-contained native assets (~26 MiB).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

ARCH="$(uname -m)"
DIST_DIR="$ROOT/dist"
STAGE="$DIST_DIR/Ballance-Linux-${ARCH}"
ARCHIVE="$DIST_DIR/Ballance-Linux-${ARCH}.zip"

SKIP_BUILD=0
for arg in "$@"; do
  case "$arg" in
    --skip-build) SKIP_BUILD=1 ;;
    *) echo "Unknown argument: $arg" >&2; exit 1 ;;
  esac
done

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  echo "==> Building dist binaries (ballance-player, ballance-tas-gui)..."
  cargo build --profile dist -p ballance-player --bin ballance-player
  cargo build --profile dist -p ballance-tas --features gui --bin ballance-tas-gui
fi

if [[ ! -f "assets/runtime/resource.pack" ]]; then
  echo "error: assets/runtime/resource.pack not found" >&2
  exit 1
fi

echo "==> Staging $STAGE ..."
rm -rf "$STAGE" "$ARCHIVE"
mkdir -p "$STAGE/assets/runtime" "$STAGE/assets/player"

cp target/dist/ballance-player "$STAGE/"
cp target/dist/ballance-tas-gui "$STAGE/"
chmod +x "$STAGE/ballance-player" "$STAGE/ballance-tas-gui"
cp README.md "$STAGE/"
cp assets/icons/ballance-player.png "$STAGE/ballance.png"

cp assets/runtime/shared.pack "$STAGE/assets/runtime/"
cp assets/runtime/resource.pack "$STAGE/assets/runtime/"
cp assets/runtime/Level_*.pack "$STAGE/assets/runtime/"
cp assets/player/Menu.scene.json.gz "$STAGE/assets/player/"
cp assets/player/menu.json "$STAGE/assets/player/"
cp -R assets/player/player_locales "$STAGE/assets/player/player_locales"

cat > "$STAGE/ballance.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Ballance
Comment=Native Rust Ballance Player
Exec=./ballance-player
Icon=./ballance.png
Terminal=false
Categories=Game;ActionGame;
EOF

if command -v zip >/dev/null 2>&1; then
  (cd "$DIST_DIR" && zip -qr "$(basename "$ARCHIVE")" "$(basename "$STAGE")")
else
  python3 - "$DIST_DIR" "$(basename "$STAGE")" "$ARCHIVE" <<'PY'
import os, stat, sys, zipfile
dist_dir, folder, archive = sys.argv[1], sys.argv[2], sys.argv[3]
root = os.path.join(dist_dir, folder)
with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
    for dp, _, fns in os.walk(root):
        for fn in sorted(fns):
            full = os.path.join(dp, fn)
            rel = os.path.relpath(full, dist_dir)
            st = os.stat(full)
            info = zipfile.ZipInfo(rel)
            info.external_attr = (stat.S_IMODE(st.st_mode) | stat.S_IFREG) << 16
            with open(full, "rb") as f:
                zf.writestr(info, f.read(), compress_type=zipfile.ZIP_DEFLATED)
PY
fi
rm -rf "$STAGE"
echo "==> Created $ARCHIVE ($(du -sh "$ARCHIVE" | awk '{print $1}'))"
