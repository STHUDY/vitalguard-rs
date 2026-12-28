#!/usr/bin/env bash
#
# Install the vitalguard-rs-gui icon and desktop entry into the current user's
# XDG data directories so taskbars and application menus show the app icon.
#
# Usage: scripts/install-desktop.sh [PATH_TO_VITALGUARD_RS_GUI]
# Default binary path: <repo>/dist/vitalguard-rs-gui

set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${1:-$ROOT/dist/vitalguard-rs-gui}"

if [[ ! -x "$BIN" ]]; then
    echo "error: GUI binary not found or not executable: $BIN" >&2
    echo "usage: $0 [PATH_TO_VITALGUARD_RS_GUI]" >&2
    exit 1
fi

BIN="$(readlink -f "$BIN")"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
ICONS="$DATA_HOME/icons/hicolor"
APPS="$DATA_HOME/applications"

for size in 16 32 48 64 128 256; do
    install -Dm644 "$ROOT/assets/icon-$size.png" \
        "$ICONS/${size}x${size}/apps/vitalguard-rs-gui.png"
done
install -Dm644 "$ROOT/assets/icon.png" "$ICONS/512x512/apps/vitalguard-rs-gui.png"
install -Dm644 "$ROOT/assets/icon.svg" "$ICONS/scalable/apps/vitalguard-rs-gui.svg"

mkdir -p "$APPS"
sed -e "s|^Exec=.*|Exec=$BIN|" -e "s|^TryExec=.*|TryExec=$BIN|" \
    "$ROOT/assets/vitalguard-rs-gui.desktop" >"$APPS/vitalguard-rs-gui.desktop"
chmod 0644 "$APPS/vitalguard-rs-gui.desktop"

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f "$ICONS" >/dev/null 2>&1 || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q "$APPS" >/dev/null 2>&1 || true
fi

echo "==> Installed icon (hicolor 16-512 + scalable) under $ICONS"
echo "==> Installed desktop entry: $APPS/vitalguard-rs-gui.desktop"
echo "    Exec=$BIN"
