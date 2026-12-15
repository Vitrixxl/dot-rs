#!/bin/sh
# Compile Dot et l'installe pour cet utilisateur, sans relancer celui qui tourne (pour ça : tools/deploy.sh).
#   ./install.sh
# Le dépôt doit rester à sa place : Dot lit ses scripts Python dans backends/.
# L'écran de connexion est à part : sudo greeter/install.sh
set -eu
cd "$(dirname "$0")"
cargo build --release --locked
mkdir -p ~/.local/bin ~/.local/share/applications ~/.local/state/dot
# Par un nom provisoire : on ne peut pas écrire dans un programme qui tourne.
for f in target/release/dot:dotsh bin/dot-shell:dot-shell; do
    install -m755 "${f%:*}" ~/.local/bin/"${f#*:}".new
    mv ~/.local/bin/"${f#*:}".new ~/.local/bin/"${f#*:}"
done
install -m644 applications/*.desktop ~/.local/share/applications/
echo "Dot installé : ~/.local/bin/dot-shell le lance."
