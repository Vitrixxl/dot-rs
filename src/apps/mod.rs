//! Les vraies fenêtres (Notes, Files, Packages, Monitor…). Une seule de chaque :
//! la rouvrir la met au premier plan.
use std::cell::RefCell;

use slint::ComponentHandle;

use crate::platform::{Role, with_role};

pub mod agenda;
pub mod files;
pub mod hello;
pub mod monitor;
pub mod notes;
pub mod packages;
pub mod vim;

thread_local! {
    /// Les fenêtres ouvertes, par nom : les garder en vie, et ne pas en ouvrir deux.
    static OPEN: RefCell<Vec<(&'static str, Box<dyn std::any::Any>)>> = const { RefCell::new(Vec::new()) };
}

/// Ouvre la fenêtre `name`, ou va dessus si elle l'est déjà. Faux si le nom est inconnu.
pub fn open(name: &str) -> bool {
    let known: &[&'static str] = &["hello", "packages", "notes", "agenda", "files", "monitor", "lock-preview", "shot-preview", "greeter", "notif-preview"];
    let Some(&name) = known.iter().find(|n| **n == name) else { return false };
    if OPEN.with(|o| o.borrow().iter().any(|(n, _)| *n == name)) {
        crate::hypr::dispatch(&format!("hl.dsp.focus({{ window = \"title:^{}$\" }})", title(name)));
        return true;
    }
    let handle: Box<dyn std::any::Any> = match name {
        "hello" => Box::new(hello::open()),
        "packages" => Box::new(packages::open()),
        "notes" => Box::new(notes::open()),
        "agenda" => Box::new(agenda::open()),
        "files" => Box::new(files::open()),
        "monitor" => Box::new(monitor::open()),
        "lock-preview" => Box::new(crate::lock::preview()),
        "shot-preview" => Box::new(crate::shot::preview()),
        "greeter" => Box::new(crate::greeter::open()),
        "notif-preview" => Box::new(toplevel("notif-preview", (500, 300), || crate::NotifPreview::new().unwrap())),
        _ => return false,
    };
    OPEN.with(|o| o.borrow_mut().push((name, handle)));
    true
}

/// Oublie une fenêtre fermée. Hors du shell (`dot window …`), la fermer quitte.
pub fn closed(name: &str) {
    OPEN.with(|o| o.borrow_mut().retain(|(n, _)| *n != name));
    if STANDALONE.with(|s| s.get()) {
        let _ = slint::quit_event_loop();
    }
}

thread_local! {
    pub static STANDALONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Le chemin d'un script de `backends/` (notes.py, files.py…).
pub fn backend(script: &str) -> std::path::PathBuf {
    let dir = std::env::var("DOT_BACKENDS").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/backends").into());
    std::path::Path::new(&dir).join(script)
}

fn title(name: &str) -> String {
    let mut c = name.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Crée la fenêtre d'une app : rôle « vraie fenêtre », fermer l'oublie.
pub fn toplevel<C: ComponentHandle>(name: &'static str, min: (u32, u32), make: impl FnOnce() -> C) -> C {
    let c = with_role(Role::Toplevel { title: title(name), app_id: "dot", min }, make);
    c.window().on_close_requested(move || {
        closed(name);
        slint::CloseRequestResponse::HideWindow
    });
    c.show().unwrap();
    c
}
