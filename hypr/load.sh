#!/bin/sh
# Charge le plugin d'aperçu des bureaux dans le Hyprland qui tourne (lancé au démarrage par hyprland.lua).
# Un plugin ne se charge que dans la version de Hyprland pour laquelle il a été compilé : on le recompile
# donc après chaque mise à jour, sous un nom propre à la version. Ainsi on n'écrase jamais un fichier
# chargé : réécrire un .so en cours d'utilisation ferait planter Hyprland.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=${XDG_DATA_HOME:-$HOME/.local/share}/dot/hypr
commit=$(hyprctl version | sed -n 's/.* at commit \([0-9a-f]*\).*/\1/p' | head -1)
[ -n "$commit" ] || { echo "Hyprland ne répond pas" >&2; exit 1; }
so="$out/dot-overview-$commit.so"
hyprctl plugin list | grep -q "^Plugin dot-overview " && exit 0
if [ ! -f "$so" ] || [ "$here/overview.cpp" -nt "$so" ]; then
    mkdir -p "$out"
    make -C "$here" -sB # -B : make ne voit pas que les en-têtes de Hyprland ont changé
    install -m755 "$here/dot-overview.so" "$so.new"
    mv "$so.new" "$so"
    find "$out" -name 'dot-overview-*.so' ! -name "${so##*/}" -delete # les versions d'avant
fi
hyprctl plugin load "$so"
