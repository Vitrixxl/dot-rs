//! Le bureau : un fond et un îlot par écran, ce que l'îlot montre, et ce qu'on lui demande par `dot ipc`.
use std::cell::RefCell;

use slint::{ComponentHandle, ModelRc, VecModel};
use smithay_client_toolkit::reexports::calloop::LoopHandle;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};
use wayland_client::QueueHandle;

use crate::platform::{Role, adapter, with_role};
use crate::wl::State;
use crate::{DotSlot, Island, Ui};

pub struct Screen {
    pub name: String,
    pub island: Island,
    pub home: crate::Home,
}

/// L'état partagé : ce que l'îlot montre, où, et les réglages gardés.
#[derive(Default)]
pub struct Shell {
    pub screens: Vec<Screen>,
    pub mode: String,
    pub page: String,
    pub screen: String, // l'écran où le panneau est ouvert
    pub focused: String,
    pub digits: [Vec<DotSlot>; 4],
    pub date: String,
    pub long_date: String,
    pub settings: Settings,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub dnd: bool,
    pub night_light: bool,
    pub launches: std::collections::HashMap<String, u32>,
    pub apps_grid: (i32, i32), // colonnes et rangées du widget Applis ; (0, 0) : pas encore choisi
}

thread_local! {
    pub static SHELL: RefCell<Shell> = RefCell::new(Shell::default());
    pub static STANDALONE_APP: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub fn with<R>(f: impl FnOnce(&mut Shell) -> R) -> R {
    SHELL.with(|s| f(&mut s.borrow_mut()))
}

/// Applique `f` au `Ui` de chaque îlot.
pub fn each(f: impl Fn(&Ui)) {
    let (islands, homes): (Vec<Island>, Vec<crate::Home>) =
        with(|s| s.screens.iter().map(|s| (s.island.clone_strong(), s.home.clone_strong())).unzip());
    for i in islands {
        f(&i.global::<Ui>());
    }
    for h in homes {
        f(&h.global::<Ui>());
    }
    crate::lock::each_lock(&f);
}

/// Un modèle Slint fait d'une liste Rust.
pub fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

pub fn state_dir() -> std::path::PathBuf {
    let base = std::env::var("XDG_STATE_HOME").map(std::path::PathBuf::from).unwrap_or_else(|_| {
        std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state")
    });
    let d = base.join("dot");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn load_settings() -> Settings {
    std::fs::read(state_dir().join("state.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save_settings() {
    with(|s| {
        if let Ok(b) = serde_json::to_vec_pretty(&s.settings) {
            let _ = std::fs::write(state_dir().join("state.json"), b);
        }
    });
}

/// Les écrans voulus : DOT_OUTPUTS=DOTTEST pour un banc d'essai sur un écran caché.
fn wanted(name: &str) -> bool {
    std::env::var("DOT_OUTPUTS").map_or(true, |v| v.split(',').any(|n| n == name))
}

pub fn start(st: &mut State, handle: &LoopHandle<'static, State>, qh: &QueueHandle<State>) {
    if let Some(app) = STANDALONE_APP.with(|a| a.borrow().clone()) {
        if !crate::apps::open(&app) {
            eprintln!("unknown window: {app}");
            let _ = slint::quit_event_loop();
        }
        return;
    }
    with(|s| {
        s.settings = load_settings();
        s.page = "main".into();
    });
    crate::ipc::listen(handle, |args| command(args));
    outputs_changed(st, qh);
    crate::svc::start();
}

/// La barre de l'îlot (réservée en haut) et la taille de l'accueil : le fond en a besoin pour pousser ses points.
pub const BAR: i32 = 40;

pub fn outputs_changed(st: &mut State, qh: &QueueHandle<State>) {
    if STANDALONE_APP.with(|a| a.borrow().is_some()) {
        return;
    }
    for (name, output, _) in st.outputs() {
        if !wanted(&name) || with(|s| s.screens.iter().any(|s| s.name == name)) {
            continue;
        }
        if let Some(wp) = crate::wallpaper::Wallpaper::new(st, qh, &output, name.clone()) {
            st.wallpapers.push(wp);
        }
        let island = with_role(
            Role::Layer {
                namespace: "dot-island",
                layer: Layer::Top,
                anchor: Anchor::TOP,
                size: (600, 1100),
                exclusive: BAR,
                keyboard: KeyboardInteractivity::None,
                output: Some(name.clone()),
            },
            || Island::new().unwrap(),
        );
        wire(&island, &name);
        island.show().unwrap();
        // L'accueil, sous les fenêtres : seule la rangée d'icônes prend la souris (le fond garde sa lumière).
        let home = with_role(
            Role::Layer {
                namespace: "dot-home",
                layer: Layer::Bottom,
                // Tout l'écran, barre comprise : les mêmes coordonnées que le fond, qui pousse ses points.
                anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                size: (0, 0),
                exclusive: -1,
                keyboard: KeyboardInteractivity::None,
                output: Some(name.clone()),
            },
            || crate::Home::new().unwrap(),
        );
        let hui = home.global::<Ui>();
        hui.on_home_open(|id| match id.as_str() {
            "launcher" => open("launcher", ""),
            "control" => open("control", ""),
            "power" => open("power", ""),
            app => { crate::apps::open(app); }
        });
        let weak = home.as_weak();
        hui.on_home_want_keys(move || if let Some(h) = weak.upgrade() { home_keys(&h, true) });
        crate::svc::wire(&hui);
        crate::svc::home::wire(&hui);
        crate::svc::home::wire_grid(&hui);
        crate::svc::spectrum::wire(&hui);
        let out = name.clone();
        hui.on_home_live(move |i, x, y, w, h| crate::wallpaper::live(&out, (i >= 0).then_some((i as usize, [x, y, w, h]))));
        if let Some(a) = adapter(home.window()) {
            let w = home.as_weak();
            *a.on_scale.borrow_mut() = Some(Box::new(move |k| if let Some(h) = w.upgrade() { h.global::<Ui>().set_dpr(k) }));
        }
        // Pas montré au départ : sa surface (tout l'écran, 16 Mo) n'existe que tant qu'on le voit.
        with(|s| s.screens.push(Screen { name, island, home }));
        crate::svc::refresh_all();
    }
}

/// Un écran disparaît : son îlot et son accueil partent avec lui (rebranché, il en retrouvera).
pub fn output_gone(name: &str) {
    let gone = with(|s| s.screens.iter().position(|x| x.name == name).map(|i| s.screens.remove(i)));
    if let Some(screen) = gone {
        let _ = screen.island.hide();
        let _ = screen.home.hide();
        home(name, false);
    }
}

/// Les rappels d'un îlot vers le Rust.
fn wire(island: &Island, name: &str) {
    let ui = island.global::<Ui>();
    if let Some(a) = adapter(island.window()) {
        let w = island.as_weak();
        *a.on_scale.borrow_mut() = Some(Box::new(move |k| if let Some(i) = w.upgrade() { i.global::<Ui>().set_dpr(k) }));
    }
    let weak = island.as_weak();
    let n = name.to_string();
    ui.on_pill(move |x, y, w, h| {
        let Some(i) = weak.upgrade() else { return };
        let Some(a) = adapter(i.window()) else { return };
        let open = with(|s| !s.mode.is_empty() && s.screen == n);
        // Fermé, seule la pilule prend la souris ; ouvert, tout l'îlot (un clic à côté ferme).
        a.set_input(if open { None } else { Some([x as i32, y as i32, w.ceil() as i32 + 1, h.ceil() as i32 + 1]) });
    });
    ui.on_close(close);
    ui.on_open(|m, p| open(&m, &p));
    ui.on_open_app(|a| {
        close();
        crate::apps::open(&a);
    });
    ui.on_hypr_workspace(|id| crate::hypr::dispatch(&format!("hl.dsp.focus({{ workspace = {id} }})")));
    crate::svc::wire(&ui);
}

pub fn open(mode: &str, page: &str) {
    with(|s| {
        s.screen = s.focused.clone();
        s.page = if page.is_empty() { "main".into() } else { page.into() };
        s.mode = mode.into();
    });
    apply();
}

pub fn toggle(mode: &str, page: &str) {
    let same = with(|s| s.mode == mode && s.screen == s.focused && (page.is_empty() || s.page == page));
    if same { close() } else { open(mode, page) }
}

pub fn close() {
    with(|s| s.mode.clear());
    apply();
}

/// Pousse le mode, la page et l'écran dans chaque îlot ; le clavier va à l'îlot ouvert.
pub fn apply() {
    let (mode, page, screen, focused) = with(|s| (s.mode.clone(), s.page.clone(), s.screen.clone(), s.focused.clone()));
    let islands: Vec<(String, Island)> = with(|s| s.screens.iter().map(|s| (s.name.clone(), s.island.clone_strong())).collect());
    for (name, i) in islands {
        let ui = i.global::<Ui>();
        let here = !mode.is_empty() && screen == name;
        ui.set_here(here);
        ui.set_focused(focused == name || focused.is_empty());
        ui.set_mode(mode.as_str().into());
        ui.set_page(page.as_str().into());
        if let Some(a) = adapter(i.window()) {
            let grab = here && std::env::var_os("DOT_NO_GRAB").is_none();
            a.set_keyboard(if grab { KeyboardInteractivity::Exclusive } else { KeyboardInteractivity::None });
            if here {
                a.set_input(None);
            }
        }
    }
    crate::svc::opened(&mode, &page);
}


fn command(args: &[&str]) -> String {
    match args {
        ["island", "launcher"] => toggle("launcher", ""),
        ["island", "control"] => toggle("control", ""),
        ["island", p @ ("wifi" | "share" | "bluetooth" | "sound")] => toggle("control", p),
        ["island", "power"] => toggle("power", ""),
        ["island", "clipboard"] => toggle("clipboard", ""),
        ["island", "close"] => close(),
        ["lock", "lock"] => crate::lock::lock(),
        ["home", "timer", m] => crate::svc::home::timer(m.parse().unwrap_or(0)),
        ["home", "show", out, on] => home(out, *on == "true"), // banc d'essai
        ["home", rest @ ..] if crate::svc::home::command(rest) => {}
        ["overview", "toggle"] => crate::overview::toggle(),
        ["overview", "open"] => crate::overview::show(),
        ["overview", "close"] => crate::overview::hide(-1),
        ["shot", "take", mode, save] => crate::shot::take(mode, *save == "true"),
        ["shot", "take", mode] => crate::shot::take(mode, false),
        ["shot", "done", x, y, w, h] => crate::shot::done_ipc(x.parse().unwrap_or(0.0), y.parse().unwrap_or(0.0), w.parse().unwrap_or(0.0), h.parse().unwrap_or(0.0)),
        ["island", "phone", on] => each(|u| u.set_phone(*on == "true")),
        ["island", app @ ("notes" | "agenda" | "files" | "packages" | "monitor" | "hello")] => {
            close();
            crate::apps::open(app);
        }
        _ => return crate::svc::command(args).unwrap_or_else(|| format!("unknown: {}", args.join(" "))),
    }
    "ok".into()
}

/// Le clavier pour l'accueil, seulement quand on clique dans un de ses champs (note, mot de passe Wi-Fi). Le
/// demander dès qu'il apparaît lui donnait le focus sur chaque bureau vide, et le reprenait au lanceur ouvert au
/// même moment : Hyprland donne le focus au calque qui se met à le réclamer.
fn home_keys(h: &crate::Home, on: bool) {
    h.global::<Ui>().set_home_keys(on);
    if let Some(a) = adapter(h.window()) {
        a.set_keyboard(if on && std::env::var_os("DOT_NO_GRAB").is_none() { KeyboardInteractivity::OnDemand } else { KeyboardInteractivity::None });
    }
}

/// Montre ou cache l'accueil d'un écran.
pub fn home(name: &str, shown: bool) {
    crate::wallpaper::home(name, shown);
    let h = with(|s| s.screens.iter().find(|s| s.name == name).map(|s| s.home.clone_strong()));
    if let Some(h) = h {
        let ui = h.global::<Ui>();
        if ui.get_home_shown() != shown {
            if shown {
                let _ = h.show();
            }
            ui.set_home_shown(shown);
            if let Some(a) = adapter(h.window()) {
                // Caché, il laisse passer la souris jusqu'au fond.
                a.set_input(if shown { None } else { Some([0, 0, 0, 0]) });
            }
            home_keys(&h, false);
            if shown {
                crate::svc::home::refresh();
            } else {
                ui.set_home_edit(false);
                // Les cartes rentrent dans leurs points (0,35 s), puis la surface est rendue.
                let weak = h.as_weak();
                slint::Timer::single_shot(std::time::Duration::from_millis(450), move || {
                    if let Some(h) = weak.upgrade().filter(|h| !h.global::<Ui>().get_home_shown()) {
                        let _ = h.hide();
                    }
                });
            }
        }
    }
    let any = with(|s| s.screens.iter().any(|s| s.home.global::<Ui>().get_home_shown()));
    crate::svc::home::sampling(any);
    crate::svc::home_shown(any);
    crate::svc::spectrum::home_shown(any);
}
