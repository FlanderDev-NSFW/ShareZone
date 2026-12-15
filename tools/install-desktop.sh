#!/usr/bin/env bash
# Install the ShareZone desktop app for this user (no root): the binary in ~/.local/bin, a
# launcher with a "Share files…" action, the icon, and a "Share with ShareZone" entry in the
# context menu of Nautilus (Scripts submenu) and Dolphin (service menu). The app adds its own autostart entry
# (Settings → "Start ShareZone in the tray when I log in").
# Usage: tools/install-desktop.sh [--uninstall]   (builds a release first unless SZ_BIN is set
# or the binary is next to the tools folder, as in a downloaded release)
set -euo pipefail
REPO="$(cd "$(dirname "$0")/.." && pwd)"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
BIN_DIR="$HOME/.local/bin"
APP_ID=dev.sharezone.ShareZone
DESKTOP="$DATA/applications/$APP_ID.desktop"
ICON="$DATA/icons/hicolor/scalable/apps/$APP_ID.svg"
AUTOSTART="${XDG_CONFIG_HOME:-$HOME/.config}/autostart/$APP_ID.desktop"
NAUTILUS_SCRIPT="$DATA/nautilus/scripts/Share with ShareZone"
DOLPHIN_MENU="$DATA/kio/servicemenus/$APP_ID.desktop"

if [[ "${1:-}" == "--uninstall" ]]; then
  pkill -x sharezone 2>/dev/null || true
  rm -f "$BIN_DIR/sharezone" "$DESKTOP" "$ICON" "$AUTOSTART" "$NAUTILUS_SCRIPT" "$DOLPHIN_MENU"
  command -v update-desktop-database >/dev/null && update-desktop-database -q "$DATA/applications" || true
  echo "Removed the app. Your ShareZone data stays in ${XDG_DATA_HOME:-$HOME/.local/share}/sharezone (delete it to start over)."
  exit 0
fi

BIN="${SZ_BIN:-}"
[[ -z "$BIN" && -x "$REPO/sharezone" ]] && BIN="$REPO/sharezone"
if [[ -z "$BIN" ]]; then
  BIN="$("$REPO/tools/build-desktop.sh" | tail -n1)"
fi
mkdir -p "$BIN_DIR" "$(dirname "$DESKTOP")" "$(dirname "$ICON")"
# Replace a running binary safely: write next to it, then rename.
install -m 755 "$BIN" "$BIN_DIR/.sharezone.new"
mv -f "$BIN_DIR/.sharezone.new" "$BIN_DIR/sharezone"
sed "s|@BIN@|$BIN_DIR/sharezone|g" "$REPO/desktop/assets/$APP_ID.desktop" > "$DESKTOP"
install -m 644 "$REPO/desktop/assets/$APP_ID.svg" "$ICON"
# File manager entries: both hand the selected files to the running app, which asks for the zone.
mkdir -p "$(dirname "$NAUTILUS_SCRIPT")" "$(dirname "$DOLPHIN_MENU")"
cat > "$NAUTILUS_SCRIPT" <<SCRIPT
#!/bin/sh
# Nautilus passes the selection one path per line; split on newlines only, no globbing.
set -f
IFS='
'
exec "$BIN_DIR/sharezone" --share \$NAUTILUS_SCRIPT_SELECTED_FILE_PATHS
SCRIPT
chmod 755 "$NAUTILUS_SCRIPT"
cat > "$DOLPHIN_MENU" <<MENU
[Desktop Entry]
Type=Service
MimeType=application/octet-stream;
X-KDE-ServiceTypes=KonqPopupMenu/Plugin
Actions=share

[Desktop Action share]
Name=Share with ShareZone
Icon=$APP_ID
Exec=$BIN_DIR/sharezone --share %F
MENU
chmod 755 "$DOLPHIN_MENU"
command -v update-desktop-database >/dev/null && update-desktop-database -q "$DATA/applications" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$DATA/icons/hicolor" 2>/dev/null || true
echo "Installed $BIN_DIR/sharezone and the ShareZone launcher. A running ShareZone keeps the old version until restarted (tray → Quit)."
