#!/bin/sh
# Install gdeck's icon and desktop entry for the current user, pointing at the
# release build in this checkout. Run from anywhere: sh data/install.sh
set -e
here=$(cd "$(dirname "$0")" && pwd)
root=$(dirname "$here")
exe="$root/target/release/gdeck-app"
[ -x "$exe" ] || { echo "Build first: cargo build --release" >&2; exit 1; }
icons="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor"
apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
install -Dm644 "$here/icons/io.github.gdeck.svg" "$icons/scalable/apps/io.github.gdeck.svg"
mkdir -p "$apps"
sed "s|@EXEC@|$exe|" "$here/io.github.gdeck.desktop" > "$apps/io.github.gdeck.desktop"
# Start at login, straight into the tray (remove it in Startup Applications).
autostart="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"
mkdir -p "$autostart"
sed "s|@EXEC@|$exe --background|" "$here/io.github.gdeck.desktop" > "$autostart/io.github.gdeck.desktop"
gtk-update-icon-cache -q -t "$icons" 2>/dev/null || true
update-desktop-database -q "$apps" 2>/dev/null || true
echo "Installed: $apps/io.github.gdeck.desktop and $autostart/io.github.gdeck.desktop"
