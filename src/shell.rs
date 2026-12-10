//! Le bureau : un fond et un îlot par écran, et ce qu'on leur demande par `dot ipc`.
use std::cell::RefCell;

use slint::ComponentHandle;
use smithay_client_toolkit::reexports::calloop::LoopHandle;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};
use wayland_client::QueueHandle;

use crate::platform::{Role, with_role};
use crate::wl::State;
use crate::Island;

struct Screen {
    name: String,
    island: Island,
}

thread_local! {
    static SCREENS: RefCell<Vec<Screen>> = const { RefCell::new(Vec::new()) };
}

/// Les écrans voulus : DOT_OUTPUTS=DOTTEST pour un banc d'essai sur un écran caché.
fn wanted(name: &str) -> bool {
    std::env::var("DOT_OUTPUTS").map_or(true, |v| v.split(',').any(|n| n == name))
}

thread_local! {
    pub static STANDALONE_APP: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub fn start(st: &mut State, handle: &LoopHandle<'static, State>, qh: &QueueHandle<State>) {
    if let Some(app) = STANDALONE_APP.with(|a| a.borrow().clone()) {
        if !crate::apps::open(&app) {
            eprintln!("unknown window: {app}");
            let _ = slint::quit_event_loop();
        }
        return;
    }
    crate::ipc::listen(handle, |args| command(args));
    outputs_changed(st, qh);
}

pub fn outputs_changed(st: &mut State, qh: &QueueHandle<State>) {
    if STANDALONE_APP.with(|a| a.borrow().is_some()) {
        return;
    }
    for (name, output, _) in st.outputs() {
        if !wanted(&name) || SCREENS.with(|s| s.borrow().iter().any(|s| s.name == name)) {
            continue;
        }
        if let Some(wp) = crate::wallpaper::Wallpaper::new(st, qh, &output) {
            st.wallpapers.push(wp);
        }
        let island = with_role(
            Role::Layer {
                namespace: "dot-island",
                layer: Layer::Top,
                anchor: Anchor::TOP,
                size: (560, 1000),
                exclusive: 40,
                keyboard: KeyboardInteractivity::None,
                output: Some(name.clone()),
            },
            || Island::new().unwrap(),
        );
        island.show().unwrap();
        SCREENS.with(|s| s.borrow_mut().push(Screen { name, island }));
    }
}

pub fn session_locked() {
    crate::apps::packages::forget_password();
}

fn command(args: &[&str]) -> String {
    match args {
        ["island", "clock", t] => {
            SCREENS.with(|s| s.borrow().iter().for_each(|s| s.island.set_clock((*t).into())));
            "ok".into()
        }
        ["island", app @ ("notes" | "files" | "packages" | "monitor" | "hello")] => {
            crate::apps::open(app);
            "ok".into()
        }
        _ => format!("unknown: {}", args.join(" ")),
    }
}
