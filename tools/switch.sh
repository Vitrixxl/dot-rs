#!/bin/bash
# Passe le bureau de Dot QML (Quickshell) à Dot Rust, ou revient en arrière.
#   tools/switch.sh rust   installe ~/.local/bin/dotsh, réécrit hyprland.lua et dot-shell, relance
#   tools/switch.sh qml    remet les fichiers d'avant et relance Quickshell
# À lancer depuis la session (pas pendant que l'écran est verrouillé : relancer le shell casserait le verrou).
set -e
here=$(cd "$(dirname "$0")/.." && pwd)
lua=~/.config/hypr/hyprland.lua
launcher=~/.local/bin/dot-shell
desktop=~/.local/share/applications/dot-*.desktop # les applis de Dot dans le lanceur
case $1 in
  rust)
    cargo build --release --manifest-path "$here/Cargo.toml"
    install -Dm755 "$here/target/release/dot" ~/.local/bin/dotsh
    [ -e "$lua.before-rust" ] || cp "$lua" "$lua.before-rust"
    [ -e "$launcher.before-rust" ] || cp "$launcher" "$launcher.before-rust"
    sed -i 's/qs ipc call/dotsh ipc call/g' "$lua" $desktop
    sed -i 's|^    qs >/dev/null 2>&1.*|    dotsh >/dev/null 2>\&1 # journaux : ~/.local/state/dot|' "$launcher"
    ;;
  qml)
    [ -e "$lua.before-rust" ] && cp "$lua.before-rust" "$lua"
    [ -e "$launcher.before-rust" ] && cp "$launcher.before-rust" "$launcher"
    sed -i 's/dotsh ipc call/qs ipc call/g' $desktop
    ;;
  *) echo "usage: $0 rust|qml"; exit 1;;
esac
# Relance : le superviseur relit son script, l'ancien shell s'arrête.
pkill -f "$launcher" || true
pkill -x qs || true
pkill -x quickshell || true
pkill -x dotsh || true
sleep 0.5
hyprctl dispatch "hl.dsp.exec_cmd(\"$launcher\")" >/dev/null
hyprctl reload >/dev/null
echo "Dot : $1"
