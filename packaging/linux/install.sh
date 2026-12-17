#!/bin/sh
set -e
here=$(cd "$(dirname "$0")" && pwd)
share=${XDG_DATA_HOME:-$HOME/.local/share}

install -Dm755 "$here/peerless" "$HOME/.local/bin/peerless"
install -Dm644 "$here/peerless.png" "$share/icons/hicolor/256x256/apps/peerless.png"
install -Dm644 "$here/peerless.desktop" "$share/applications/peerless.desktop"
sed -i "s|^Exec=peerless|Exec=$HOME/.local/bin/peerless|" "$share/applications/peerless.desktop"
echo "Peerless is in your app menu now."
