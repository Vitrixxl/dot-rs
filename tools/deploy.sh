#!/bin/bash
# Installe le dotsh compilé et le relance (le superviseur dot-shell le redémarre).
# Jamais pendant un verrouillage : tuer le verrou laisse l'écran « lockscreen app died » de Hyprland.
set -e
here=$(cd "$(dirname "$0")/.." && pwd)
if ls "${XDG_RUNTIME_DIR:-/tmp}"/dot-locked-* >/dev/null 2>&1; then
    echo "écran verrouillé : pas maintenant" >&2; exit 1
fi
install -m755 "$here/target/release/dot" ~/.local/bin/dotsh.new
mv ~/.local/bin/dotsh.new ~/.local/bin/dotsh
pkill -x dotsh || true
sleep 2
# Le superviseur tient ce verrou ; s'il est libre, il est mort (pgrep compterait aussi un dotsh zombie).
flock -n "${XDG_RUNTIME_DIR:-/tmp}/dot-shell.run" true && hyprctl dispatch "hl.dsp.exec_cmd(\"$HOME/.local/bin/dot-shell\")" >/dev/null
sleep 1
pgrep -r R,S,D -x dotsh
