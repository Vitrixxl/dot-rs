# Porter une fenêtre de Dot (QML/Quickshell) vers Rust + Slint

Dot est le bureau de l'utilisateur (Hyprland), aujourd'hui en QML sous Quickshell dans
`~/.config/quickshell/`. On le réécrit en Rust ici (`~/.local/src/dot-rs`) pour qu'il consomme moins
(mémoire, processeur). Le rendu est **Slint avec le moteur logiciel**, dans nos propres surfaces Wayland.

## Ce qui existe déjà

- `src/platform.rs` : la plateforme Slint (une fenêtre Slint = une surface Wayland).
- `src/wl.rs` : la boucle Wayland, clavier (avec répétition), souris, échelle fractionnaire.
- `src/apps/mod.rs` : les vraies fenêtres. `toplevel(name, min_size, || Comp::new().unwrap())` crée et montre
  la fenêtre ; fermer l'oublie. `apps::open("notes")` l'ouvre. Exemple complet : `src/apps/hello.rs` + `ui/apps/hello.slint`.
- `ui/common.slint` : `Theme` (couleurs, polices, durées), `Icon` (Material Symbols par nom de ligature, `fill` pour
  la version pleine), `Caps` (étiquette mono — **mettre le texte en majuscules soi-même**), `Mono`, `DotText`
  (chiffres en points ronds), `IconButton`, `DotBar`, `Pill`. Réutiliser, ne pas redéfinir.
- `backends/*.py` : les scripts Python de la version QML (notes.py, files.py, packages.py, monitor.py). On les garde :
  ils ne tournent que quand la fenêtre est ouverte. Les lancer avec `python3 <dossier du binaire>/../../backends/x.py`
  — utiliser `crate::apps::backend("x.py")` s'il existe, sinon l'ajouter dans `src/apps/mod.rs` :
  le chemin vient de `DOT_BACKENDS` ou, à défaut, de `env!("CARGO_MANIFEST_DIR")/backends`.

## Ajouter une app `xxx`

1. `ui/apps/xxx.slint` : `export component XxxWindow inherits Window { title: "Xxx"; background: Theme.bg; … }`.
2. Une ligne dans `ui/shell.slint` : `export { XxxWindow } from "apps/xxx.slint";`
3. `src/apps/xxx.rs` : `pub fn open() -> XxxWindow { super::toplevel("xxx", (w, h), || XxxWindow::new().unwrap()) }`
   puis la logique (callbacks, modèles `slint::VecModel`, processus en fil : résultat ramené par
   `slint::invoke_from_event_loop` avec un `Weak` du composant).
4. Dans `src/apps/mod.rs` : `pub mod xxx;`, `"xxx"` dans `known`, et `"xxx" => Box::new(xxx::open())`.

## Tester sans jamais toucher au bureau de l'utilisateur

**Interdit** : `wtype`, `ydotool`, `hyprctl dispatch`, `grim` sans `-o`, ou tout ce qui agit sur sa session Hyprland :
il travaille dessus en même temps. On teste dans un cage sans écran :

```
cargo build --release
CAGE_ID=xxx tools/cage-test.sh start xxx      # la fenêtre seule, invisible
CAGE_ID=xxx tools/cage-test.sh type "abc"     # du texte
CAGE_ID=xxx tools/cage-test.sh key -k Return  # une touche (arguments de wtype : -M ctrl c -m ctrl…)
CAGE_ID=xxx tools/cage-test.sh shot /tmp/…/x.png   # puis regarder l'image
CAGE_ID=xxx tools/cage-test.sh mem            # mémoire
CAGE_ID=xxx tools/cage-test.sh stop
```

Pas de souris dans le cage : tout ce qui se fait au clavier doit marcher au clavier. Pour comparer avec
l'original, on peut lancer la version QML dans un cage de la même façon :
`WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 cage -- qs -p <un shell.qml qui n'ouvre que cette fenêtre>`
(voir comment `~/.config/quickshell/shell.qml` crée la fenêtre ; copier ce qu'il faut dans un dossier temporaire).
Les données de test (notes, fichiers…) vont dans un dossier jetable, jamais dans les vrais dossiers de l'utilisateur.

## Le style

- Même rendu et même comportement que la version QML : couleurs, tailles, espacements, raccourcis, animations.
  L'interface est en anglais ; les commentaires du code en français, courts, qui disent pourquoi.
- Simple : le moins de code qui marche. Pas d'abstraction pour un seul usage.
- Slint : pas de `std-widgets` (on dessine nos pièces), `TextInput`/`TextEdit` pour la saisie, `Flickable`
  ou `ListView` pour les listes. Les animations : `animate x { duration: Theme.med; easing: ease-out; }`.
- Vérifier à la fin : `cargo build --release` sans avertissement nouveau, la fenêtre testée dans le cage
  (captures regardées), et un commit sur la branche (auteur déjà configuré ; terminer le message par
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`).
