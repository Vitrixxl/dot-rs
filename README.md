# Dot

A quiet desktop for [Hyprland](https://hypr.land), in black, dots and one red. Written in Rust with [Slint](https://slint.dev)'s
software renderer, straight on Wayland surfaces. It replaces the first version, [in QML for Quickshell](https://github.com/Vitrixxl/dot).

- **The island**: clock and workspaces, which unfold into the launcher, the control center, the clipboard, the power menu and notifications.
- **Home**: on an empty workspace, cards you place on a grid: agenda, notes, apps and more.
- **Windows**: Files, Notes (Markdown, Vim keys), Agenda, Packages (`yay`), Monitor (cores, GPU, memory, network, processes).
- Lock screen, overview, screenshots, screen recording, and a matching greeter for `greetd`.

## Install

On Arch, [my dotfiles](https://github.com/Vitrixxl/dotfiles) set up the whole thing, key bindings included. Dot alone:

```sh
sudo pacman -S --needed rust pkgconf fontconfig libxkbcommon pam python networkmanager bluez-utils libpulse pipewire-audio playerctl \
  brightnessctl power-profiles-daemon hyprsunset grim wf-recorder wl-clipboard cliphist libnotify fd foot pacman-contrib cage greetd
yay -S --needed otf-geist otf-geist-mono
git clone https://github.com/Vitrixxl/dot-rs.git ~/.local/src/dot-rs   # keep it there: Dot runs scripts from backends/
~/.local/src/dot-rs/install.sh
sudo ~/.local/src/dot-rs/greeter/install.sh && sudo systemctl enable --force greetd   # only if you want the greeter
```

Start `~/.local/bin/dot-shell` with Hyprland, then bind keys to `dotsh ipc call <target> <function>`:

```sh
dotsh ipc call island launcher     # control, wifi, bluetooth, sound, clipboard, power, packages, monitor, files, notes, agenda
dotsh ipc call lock lock
dotsh ipc call overview toggle
dotsh ipc call shot take region true
```

The greeter's keyboard is French: change `XKB_DEFAULT_LAYOUT` in `greeter/install.sh`.

## Fonts

`DotoRound.ttf` is made from [Doto](https://fonts.google.com/specimen/Doto), under the [OFL](ui/fonts/OFL.txt).
`MaterialDot.ttf` and `MaterialDotFill.ttf` are made from [Material Symbols](https://github.com/google/material-design-icons),
under the [Apache License 2.0](ui/fonts/LICENSE-Material.txt).
