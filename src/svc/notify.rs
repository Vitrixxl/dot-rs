//! Le serveur de notifications (org.freedesktop.Notifications) : la pastille, le centre, l'historique.
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use zbus::zvariant::OwnedValue;

use crate::icons::{self, Pixels};
use crate::shell::{each, model, with};
use crate::svc::main_thread;
use crate::{Notif, Ui};

const PATH: &str = "/org/freedesktop/Notifications";
const IFACE: &str = "org.freedesktop.Notifications";

#[derive(Clone)]
struct Note {
    id: u32,
    app: String,
    summary: String,
    body: String,
    image: Option<Pixels>,
    icon: Option<Pixels>,
    critical: bool,
    actions: Vec<(String, String)>, // id, libellé
    entry: String,
    resident: bool,
    icon_name: String, // pour retrouver l'icône après un redémarrage
}

/// Ce qu'on garde d'une notification d'un démarrage à l'autre (sans images ni actions : l'appli a pu partir).
#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    id: u32,
    app: String,
    summary: String,
    body: String,
    critical: bool,
    entry: String,
    icon: String,
}

fn history() -> std::path::PathBuf {
    crate::shell::state_dir().join("notifications.json")
}

/// L'historique sur disque, réécrit à chaque changement (c'est petit).
fn save() {
    let saved: Vec<Saved> = NOTES.with(|ns| ns.borrow().iter().take(100).map(|n| Saved {
        id: n.id, app: n.app.clone(), summary: n.summary.clone(), body: n.body.clone(),
        critical: n.critical, entry: n.entry.clone(), icon: n.icon_name.clone(),
    }).collect());
    if let Ok(b) = serde_json::to_vec(&saved) {
        let tmp = history().with_extension("tmp");
        if std::fs::write(&tmp, b).is_ok() {
            let _ = std::fs::rename(tmp, history());
        }
    }
}

thread_local! {
    static LOADED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// L'historique est lu avant tout le reste (un îlot peut demander les notifications avant le démarrage
/// du serveur) : sinon on enregistrerait une liste vide par-dessus.
fn loaded() {
    if !LOADED.with(|l| l.replace(true)) {
        load();
    }
}

fn load() {
    let saved: Vec<Saved> = std::fs::read(history()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let max = saved.iter().map(|s| s.id).max().unwrap_or(0);
    NEXT.fetch_max(max + 1, Ordering::SeqCst);
    let notes = saved.into_iter().map(|s| Note {
        icon: icons::find(&s.icon).and_then(|f| icons::load(&f, 44)),
        id: s.id, app: s.app, summary: s.summary, body: s.body, image: None, critical: s.critical,
        actions: Vec::new(), entry: s.entry, resident: false, icon_name: s.icon,
    }).collect();
    NOTES.with(|ns| *ns.borrow_mut() = notes);
}

thread_local! {
    static NOTES: RefCell<Vec<Note>> = const { RefCell::new(Vec::new()) }; // la plus récente d'abord
    static POPUP: RefCell<Option<u32>> = const { RefCell::new(None) };
    static TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

static CONN: OnceLock<zbus::blocking::Connection> = OnceLock::new();
static NEXT: AtomicU32 = AtomicU32::new(1);

struct Server;

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Server {
    #[allow(clippy::too_many_arguments)]
    fn notify(&self, app_name: String, replaces_id: u32, app_icon: String, summary: String, body: String,
              actions: Vec<String>, hints: HashMap<String, OwnedValue>, _expire_timeout: i32) -> u32 {
        let id = if replaces_id > 0 { replaces_id } else { NEXT.fetch_add(1, Ordering::SeqCst) };
        let hint_str = |k: &str| hints.get(k).and_then(|v| String::try_from(v.try_clone().ok()?).ok()).unwrap_or_default();
        let urgency = hints.get("urgency").and_then(|v| u8::try_from(v.try_clone().ok()?).ok()).unwrap_or(1);
        let resident = hints.get("resident").and_then(|v| bool::try_from(v.try_clone().ok()?).ok()).unwrap_or(false);
        let entry = hint_str("desktop-entry");
        let image = ["image-data", "image_data", "icon_data"].iter().find_map(|k| hints.get(*k).and_then(raw_image))
            .or_else(|| { let p = hint_str("image-path"); let p = p.strip_prefix("file://").unwrap_or(&p).to_string(); icons::find(&p).and_then(|f| icons::load(&f, 76)) })
            .or_else(|| app_icon.starts_with('/').then(|| icons::load(std::path::Path::new(app_icon.strip_prefix("file://").unwrap_or(&app_icon)), 76)).flatten());
        let icon = if image.is_some() { None } else {
            icons::find(&app_icon).or_else(|| icons::find(&entry)).or_else(|| icons::find(&app_name.to_lowercase())).and_then(|f| icons::load(&f, 44))
        };
        let icon_name = [app_icon.as_str(), entry.as_str(), &app_name.to_lowercase()].into_iter()
            .find(|n| icons::find(n).is_some()).unwrap_or("").to_string();
        let note = Note {
            id,
            app: app_name.to_uppercase(),
            summary,
            body: plain(&body),
            image,
            icon,
            critical: urgency == 2,
            actions: actions.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0].clone(), c[1].clone())).collect(),
            icon_name,
            entry,
            resident,
        };
        main_thread(move || arrived(note));
        id
    }
    fn close_notification(&self, id: u32) {
        main_thread(move || remove(id, 3));
    }
    fn get_capabilities(&self) -> Vec<String> {
        ["actions", "body", "body-markup", "body-hyperlinks", "icon-static", "persistence"].iter().map(|s| s.to_string()).collect()
    }
    fn get_server_information(&self) -> (String, String, String, String) {
        ("Dot".into(), "vitrixxl".into(), env!("CARGO_PKG_VERSION").into(), "1.2".into())
    }
}

/// Une image brute des indices (largeur, hauteur, pas, alpha, bits, canaux, octets).
fn raw_image(v: &OwnedValue) -> Option<Pixels> {
    let s: zbus::zvariant::Structure = v.try_clone().ok()?.try_into().ok()?;
    let f = s.fields();
    let w = i32::try_from(&f[0]).ok()? as u32;
    let h = i32::try_from(&f[1]).ok()? as u32;
    let stride = i32::try_from(&f[2]).ok()? as usize;
    let alpha = bool::try_from(&f[3]).ok()?;
    let data: Vec<u8> = <Vec<u8>>::try_from(f[6].try_clone().ok()?).ok()?;
    let ch = if alpha { 4 } else { 3 };
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let o = y * stride + x * ch;
            let p = data.get(o..o + ch)?;
            rgba.extend_from_slice(&[p[0], p[1], p[2], if alpha { p[3] } else { 255 }]);
        }
    }
    let img = image::RgbaImage::from_raw(w, h, rgba)?;
    let img = image::imageops::thumbnail(&img, 76, 76);
    Some(Pixels::clone_from_slice(img.as_raw(), img.width(), img.height()))
}

/// Le texte d'un corps en balises : sans balises, entités décodées.
fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in s.chars() {
        match c {
            '<' => tag = true,
            '>' if tag => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

pub fn start() {
    loaded();
    std::thread::spawn(|| {
        let conn = zbus::blocking::connection::Builder::session()
            .and_then(|b| b.serve_at(PATH, Server))
            .and_then(|b| b.build())
            // En file d'attente : si une autre instance prend le nom puis meurt, il nous revient.
            .and_then(|c| {
                use zbus::fdo::RequestNameFlags as F;
                c.request_name_with_flags(IFACE, F::ReplaceExisting | F::AllowReplacement).map(|_| c)
            });
        match conn {
            Ok(c) => {
                let _ = CONN.set(c);
                loop {
                    std::thread::park(); // la connexion vit dans son propre fil
                }
            }
            Err(e) => eprintln!("dot: notifications: {e}"),
        }
    });
}

fn signal(name: &str, body: &(u32, impl serde::Serialize + zbus::zvariant::Type)) {
    if let Some(c) = CONN.get() {
        let _ = c.emit_signal(None::<&str>, PATH, IFACE, name, body);
    }
}

fn arrived(n: Note) {
    let id = n.id;
    let critical = n.critical;
    NOTES.with(|ns| {
        let mut ns = ns.borrow_mut();
        ns.retain(|x| x.id != id);
        ns.insert(0, n);
    });
    if !with(|s| s.settings.dnd) || critical {
        POPUP.with(|p| *p.borrow_mut() = Some(id));
        arm(critical);
    }
    push();
}

/// La pastille reste 5 s (10 s si critique), et tant que la souris est dessus.
fn arm(critical: bool) {
    let t = slint::Timer::default();
    t.start(slint::TimerMode::SingleShot, std::time::Duration::from_secs(if critical { 10 } else { 5 }), move || {
        let held = with(|s| s.screens.iter().any(|sc| { use slint::ComponentHandle; sc.island.global::<Ui>().get_popup_held() }));
        if held { arm(critical) } else { POPUP.with(|p| *p.borrow_mut() = None); push(); }
    });
    TIMER.with(|c| *c.borrow_mut() = Some(t));
}

fn remove(id: u32, reason: u32) {
    let had = NOTES.with(|ns| { let mut ns = ns.borrow_mut(); let n = ns.len(); ns.retain(|x| x.id != id); n != ns.len() });
    POPUP.with(|p| if *p.borrow() == Some(id) { *p.borrow_mut() = None });
    if had {
        signal("NotificationClosed", &(id, reason));
    }
    push();
}

pub fn clear() {
    let ids: Vec<u32> = NOTES.with(|ns| ns.borrow().iter().map(|n| n.id).collect());
    for id in ids {
        remove(id, 2);
    }
}

fn view(n: &Note) -> Notif {
    Notif {
        id: n.id as i32,
        app: n.app.as_str().into(),
        summary: n.summary.as_str().into(),
        body: n.body.as_str().into(),
        has_image: n.image.is_some(),
        image: n.image.clone().map(slint::Image::from_rgba8).unwrap_or_default(),
        has_icon: n.icon.is_some(),
        icon: n.icon.clone().map(slint::Image::from_rgba8).unwrap_or_default(),
        critical: n.critical,
        actions: model(n.actions.iter().filter(|a| a.0 != "default").map(|a| a.1.to_uppercase().into()).collect()),
        action_ids: model(n.actions.iter().filter(|a| a.0 != "default").map(|a| a.0.as_str().into()).collect()),
    }
}

pub fn push() {
    loaded();
    save();
    let notes: Vec<Notif> = NOTES.with(|ns| ns.borrow().iter().map(view).collect());
    let popup = POPUP.with(|p| *p.borrow()).and_then(|id| notes.iter().find(|n| n.id == id as i32).cloned());
    each(|u| {
        u.set_notifications(model(notes.clone()));
        u.set_popup_shown(popup.is_some());
        if let Some(p) = &popup {
            u.set_popup(p.clone());
        }
    });
}

pub fn wire(ui: &Ui) {
    ui.on_clear_notifications(clear);
    ui.on_dismiss(|id| remove(id as u32, 2));
    ui.on_invoke(|id, action| {
        signal("ActionInvoked", &(id as u32, action.to_string()));
        POPUP.with(|p| if *p.borrow() == Some(id as u32) { *p.borrow_mut() = None });
        push();
    });
    ui.on_activate(|id| {
        let Some(n) = NOTES.with(|ns| ns.borrow().iter().find(|n| n.id == id as u32).cloned()) else { return };
        if n.actions.iter().any(|a| a.0 == "default") {
            signal("ActionInvoked", &(n.id, "default".to_string()));
        } else if !n.entry.is_empty() {
            crate::svc::launcher::launch_id(&n.entry);
        }
        if n.resident {
            POPUP.with(|p| *p.borrow_mut() = None);
            push();
        } else {
            remove(n.id, 2);
        }
    });
}
