#!/bin/bash
# Lance `dot window <nom>` (ou `dot greeter`) dans un cage sans écran : rien n'apparaît sur le bureau, le clavier
# de l'utilisateur n'est pas touché. Ensuite :
#   tools/cage-test.sh start notes            démarre (DOT_NOTES, etc. passent par l'environnement)
#   tools/cage-test.sh key -k Return          wtype vers la fenêtre (mêmes arguments que wtype)
#   tools/cage-test.sh type "texte"
#   tools/cage-test.sh shot /chemin/image.png capture
#   tools/cage-test.sh mem                    mémoire (PSS) du processus
#   tools/cage-test.sh stop
# Ne JAMAIS utiliser wtype/ydotool sans passer par ce script : ce serait le bureau de l'utilisateur.
set -e
ST=${XDG_RUNTIME_DIR:-/tmp}/dot-cage-${CAGE_ID:-0}
here=$(cd "$(dirname "$0")/.." && pwd)
disp() { cat "$ST.display" 2>/dev/null; }
safe() { d=$(disp); [ -n "$d" ] && [ "$d" != "${HYPR_DISPLAY:-wayland-1}" ] || { echo "pas de cage" >&2; exit 1; }; }
case $1 in
  start)
    shift
    [ "$1" = greeter ] && mode=greeter || mode="window $1"   # GREETD_SOCK passe par l'environnement
    pkill -f "cage -- $here/target/release/dot $mode\$" 2>/dev/null || true
    WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 WLR_HEADLESS_OUTPUTS=1 \
      setsid cage -- "$here/target/release/dot" $mode "${@:2}" > "$ST.log" 2>&1 < /dev/null &
    echo $! > "$ST.pid"
    for i in $(seq 40); do
      p=$(pgrep -f "^$here/target/release/dot $mode" | head -1 || true)
      if [ -n "$p" ]; then
        d=$(tr '\0' '\n' < /proc/$p/environ | sed -n 's/^WAYLAND_DISPLAY=//p')
        [ -n "$d" ] && { echo "$d" > "$ST.display"; echo "$p" > "$ST.app"; break; }
      fi
      sleep 0.1
    done
    sleep 1
    safe; WAYLAND_DISPLAY=$(disp) wtype -k shift_L # la première touche se perd
    echo "started on $(disp)";;
  key|type)
    safe; [ "$1" = type ] && { shift; WAYLAND_DISPLAY=$(disp) wtype -- "$@"; } || { shift; WAYLAND_DISPLAY=$(disp) wtype "$@"; }
    sleep 0.3;;
  shot) safe; WAYLAND_DISPLAY=$(disp) grim "$2";;
  mem) p=$(cat "$ST.app"); awk '/^Pss:/{print "pss_mb", int($2/1024)}' /proc/$p/smaps_rollup;;
  log) cat "$ST.log";;
  stop) kill "$(cat "$ST.pid")" 2>/dev/null || true; rm -f "$ST.display" "$ST.app";;
esac
