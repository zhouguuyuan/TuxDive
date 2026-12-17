#!/usr/bin/env bash
# Install a per-user desktop entry for this checkout's GTK front end.
# Writes only into ${XDG_DATA_HOME:-$HOME/.local/share}; never starts the app.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
DEST="${XDG_DATA_HOME:-$HOME/.local/share}"
APP="$ROOT/.venv/bin/tuxdive"
if [ ! -x "$APP" ]; then
  echo "missing $APP; run make linux-app first" >&2
  exit 1
fi
mkdir -p "$DEST/applications" "$DEST/icons/hicolor/scalable/apps"
install -m 0644 "$ROOT/clients/linux/packaging/freefall.svg" "$DEST/icons/hicolor/scalable/apps/tuxdive.svg"
TMP=$(mktemp "$DEST/applications/.tuxdive.XXXXXX.desktop")
cat >"$TMP" <<DESKTOP
[Desktop Entry]
Type=Application
Name=TuxDive
Comment=Computer-use agent with local Orchestra planning and a GTK 4 front end
Exec="$APP"
TryExec=$APP
Icon=tuxdive
Terminal=false
Categories=Utility;
DESKTOP
chmod 0644 "$TMP"
if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate "$TMP"
fi
mv "$TMP" "$DEST/applications/tuxdive.desktop"
echo "installed $DEST/applications/tuxdive.desktop"
