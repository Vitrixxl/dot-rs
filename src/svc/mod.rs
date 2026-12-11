//! Les services : ce que l'îlot montre (heure, espaces, batterie, son, réseau…) et ce qu'il commande.
//! Chacun tourne dans son fil quand il attend quelque chose, et rapporte sur la boucle principale.
use std::process::{Command, Stdio};

use crate::Ui;

pub mod agenda;
pub mod audio;
pub mod bluetooth;
pub mod clip;
pub mod home;
pub mod spectrum;
pub mod hypr;
pub mod launcher;
pub mod media;
pub mod network;
pub mod notify;
pub mod power;
pub mod time;
pub mod tray;

/// Exécute sur la boucle principale (depuis un autre fil).
pub fn main_thread(f: impl FnOnce() + Send + 'static) {
    let _ = slint::invoke_from_event_loop(f);
}

/// Un programme qui doit mourir avec Dot (pactl subscribe, playerctl -F…) : sinon, à chaque relance
/// du shell, un de plus resterait connecté (PipeWire finit par refuser les connexions).
/// Le signal part à la mort du fil qui l'a lancé : à lancer depuis un fil qui vit autant que lui.
pub fn tied(cmd: &mut Command) -> &mut Command {
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        })
    }
}

/// Lance un programme sans l'attendre, détaché de Dot.
pub fn spawn(argv: &[&str]) {
    if argv.is_empty() {
        return;
    }
    let _ = Command::new(argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|mut c| std::thread::spawn(move || c.wait()));
}

pub fn sh(cmd: &str) {
    spawn(&["sh", "-c", cmd]);
}

/// La sortie d'un programme (bloquant : depuis un fil, ou pour une commande très courte).
pub fn output(argv: &[&str]) -> Option<String> {
    let o = Command::new(argv[0]).args(&argv[1..]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Lance `f` dans un fil, puis `done` avec son résultat sur la boucle principale.
pub fn background<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + Send + 'static) {
    std::thread::spawn(move || {
        let v = f();
        main_thread(move || done(v));
    });
}

pub fn start() {
    time::start();
    hypr::start();
    power::start();
    audio::start();
    media::start();
    network::start();
    bluetooth::start();
    notify::start();
    agenda::start();
    tray::start();
}

/// Un nouvel îlot : lui donner tout ce qu'on sait déjà.
pub fn refresh_all() {
    time::push();
    hypr::push();
    power::push();
    audio::push();
    media::push();
    network::push();
    bluetooth::push();
    notify::push();
    agenda::push();
    tray::push();
}

pub fn wire(ui: &Ui) {
    power::wire(ui);
    audio::wire(ui);
    media::wire(ui);
    network::wire(ui);
    bluetooth::wire(ui);
    notify::wire(ui);
    launcher::wire(ui);
    clip::wire(ui);
    tray::wire(ui);
}

/// Le panneau a changé de vue : charger ce qu'elle montre, arrêter ce qui ne sert plus.
pub fn opened(mode: &str, page: &str) {
    match mode {
        "launcher" => launcher::search(""),
        "clipboard" => clip::load(),
        _ => {}
    }
    VIEW.with(|v| *v.borrow_mut() = (mode.to_string(), page.to_string()));
    rescan();
    audio::detailed(mode == "control" && page == "sound");
    tray::opened(mode, page);
}

thread_local! {
    static VIEW: std::cell::RefCell<(String, String)> = const { std::cell::RefCell::new((String::new(), String::new())) };
    static HOME: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) }; // accueil montré, recherche Bluetooth
}

/// Wi-Fi et Bluetooth relus tant que le centre ou l'accueil les montre.
// ponytail: un scan Wi-Fi toutes les 8 s tant que l'accueil est là ; l'espacer si la batterie s'en ressent.
fn rescan() {
    let (mode, page) = VIEW.with(|v| v.borrow().clone());
    let (home, discover) = HOME.with(|h| h.get());
    let control = mode == "control";
    network::scanning(home || control && (page == "wifi" || page == "main"));
    bluetooth::scanning(home || control && (page == "bluetooth" || page == "main"), control && page == "bluetooth" || home && discover);
}

pub fn home_shown(on: bool) {
    HOME.with(|h| h.set((on, on && h.get().1)));
    rescan();
}

pub fn home_discover(on: bool) {
    HOME.with(|h| h.set((h.get().0, on)));
    rescan();
}

pub fn command(args: &[&str]) -> Option<String> {
    match args {
        ["brightness", "up"] => power::step_brightness(0.05),
        ["brightness", "down"] => power::step_brightness(-0.05),
        ["notifications", "dnd"] => power::toggle_dnd(),
        ["notifications", "clear"] => notify::clear(),
        ["volume", "up"] => audio::step(0.05),
        ["volume", "down"] => audio::step(-0.05),
        ["volume", "mute"] => audio::toggle_mute(),
        ["tray", rest @ ..] => return tray::command(rest),
        _ => return None,
    }
    Some("ok".into())
}
