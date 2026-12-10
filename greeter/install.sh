#!/bin/sh
# Installe le greeter Dot (Rust) pour greetd. D'abord `cargo build --release`, puis avec sudo :
#   sudo greeter/install.sh
# Retour en arrière : sudo cp /etc/greetd/config.toml.before-dot /etc/greetd/config.toml
# (l'ancien greeter Quickshell : ~/.config/quickshell/greeter/install.sh)
set -eu
repo=$(cd "$(dirname "$0")/.." && pwd)

# Le greeter tourne en utilisateur « greeter » : il ne lit pas le dossier personnel.
# Les polices Dot sont dans le binaire ; Geist vient du paquet otf-geist.
# Pas /usr/local/bin/dot : graphviz a déjà un `dot`.
install -Dm755 "$repo/target/release/dot" /usr/local/lib/dot/dot

# Son état (dernier utilisateur, dernière session) : le greeter a / pour dossier.
install -d -o greeter -g greeter -m700 /var/lib/dot-greeter

[ -e /etc/greetd/config.toml.before-dot ] || cp /etc/greetd/config.toml /etc/greetd/config.toml.before-dot
cat > /etc/greetd/config.toml <<'EOT'
# Greeter Dot (Rust dans cage), installé par dot-rs/greeter/install.sh.
# Avant : /etc/greetd/config.toml.before-dot
[terminal]
vt = 1

[default_session]
# cage -s garde Ctrl+Alt+Fn : une console texte reste toujours à un raccourci.
command = "env XKB_DEFAULT_LAYOUT=fr XDG_STATE_HOME=/var/lib/dot-greeter cage -s -- /usr/local/lib/dot/dot greeter"
user = "greeter"
EOT
echo "Greeter Dot installé ; il s'affichera au prochain démarrage de greetd."
