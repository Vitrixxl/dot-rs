//! La zone de notification (StatusNotifierItem) : les icônes des applis, leur activation et leur menu (dbusmenu).
//! Dot tient lui-même org.kde.StatusNotifierWatcher si personne ne l'a ; sinon il lit celui qui existe.
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use zbus::blocking::Connection;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::icons::{self, Pixels};
use crate::shell::{each, model};
use crate::svc::{background, main_thread};
use crate::{MenuEntry, TrayItem, Ui};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WPATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU_IFACE: &str = "com.canonical.dbusmenu";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const SIZE: u32 = 36; // 18 px affichés, nets à l'échelle 2

#[derive(Clone)]
struct Item {
    key: String,   // « bus/chemin », tel que le veilleur l'annonce
    owner: String, // le nom unique, celui qui émet les signaux
    title: String,
    icon: Option<Pixels>,
    is_menu: bool,
    menu: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Entry {
    id: i32,
    label: String,
    enabled: bool,
    visible: bool,
    separator: bool,
    toggle: String, // "" | checkmark | radio
    on: bool,
    submenu: bool,
    children: Vec<Entry>,
}

struct Menu {
    key: String,
    title: String,
    root: Entry,
    stack: Vec<i32>, // les sous-menus ouverts
}

thread_local! {
    static ITEMS: RefCell<Vec<Item>> = const { RefCell::new(Vec::new()) };
    static MENU: RefCell<Option<Menu>> = const { RefCell::new(None) };
}

static CONN: OnceLock<Connection> = OnceLock::new();
static OWNED: AtomicBool = AtomicBool::new(false);
static REGISTERED: Mutex<Vec<String>> = Mutex::new(Vec::new());

// ── Le veilleur, quand c'est nous ──────────────────────────────────────────

struct Watcher;

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    async fn register_status_notifier_item(&self, service: String, #[zbus(header)] hdr: zbus::message::Header<'_>,
                                           #[zbus(signal_emitter)] em: SignalEmitter<'_>) {
        // Ayatana donne un chemin seul : le bus est alors l'appelant.
        let key = match (service.starts_with('/'), hdr.sender()) {
            (true, Some(s)) => format!("{s}{service}"),
            _ => service,
        };
        let new = { let mut r = REGISTERED.lock().unwrap(); !r.contains(&key) && { r.push(key.clone()); true } };
        if new {
            let _ = Self::status_notifier_item_registered(&em, &key).await;
        }
    }
    async fn register_status_notifier_host(&self, _service: String) {}
    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        REGISTERED.lock().unwrap().clone()
    }
    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }
    #[zbus(signal)]
    async fn status_notifier_item_registered(em: &SignalEmitter<'_>, service: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn status_notifier_item_unregistered(em: &SignalEmitter<'_>, service: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn status_notifier_host_registered(em: &SignalEmitter<'_>) -> zbus::Result<()>;
}

pub fn start() {
    std::thread::spawn(|| {
        if let Err(e) = run() {
            eprintln!("dot: tray: {e}");
        }
    });
}

fn run() -> zbus::Result<()> {
    // Une appli qui ne répond pas ne doit pas bloquer un fil pour toujours.
    let conn = zbus::blocking::connection::Builder::session()?.method_timeout(std::time::Duration::from_secs(5)).build()?;
    let _ = CONN.set(conn.clone());
    let dbus = zbus::blocking::fdo::DBusProxy::new(&conn)?;
    for rule in [
        "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged'",
        "type='signal',interface='org.kde.StatusNotifierWatcher'",
        "type='signal',interface='org.kde.StatusNotifierItem'",
    ] {
        dbus.add_match_rule(zbus::MatchRule::try_from(rule)?)?;
    }
    // Avant de prendre le nom : nos propres signaux « enregistré » passent aussi par cette boucle.
    let messages = zbus::blocking::MessageIterator::from(&conn);
    conn.object_server().at(WPATH, Watcher)?;
    let owned = matches!(conn.request_name_with_flags(WATCHER, zbus::fdo::RequestNameFlags::DoNotQueue.into()),
                         Ok(zbus::fdo::RequestNameReply::PrimaryOwner));
    OWNED.store(owned, Ordering::SeqCst);
    if !owned {
        conn.object_server().remove::<Watcher, _>(WPATH)?;
        let r = conn.call_method(Some(WATCHER), WPATH, Some(PROPS), "Get", &(WATCHER, "RegisteredStatusNotifierItems"))?;
        let v: OwnedValue = r.body().deserialize()?;
        for key in Vec::<String>::try_from(v).unwrap_or_default() {
            refresh(key);
        }
    }
    for msg in messages {
        let Ok(msg) = msg else { continue };
        let h = msg.header();
        if h.message_type() != zbus::message::Type::Signal {
            continue;
        }
        let (Some(iface), Some(member)) = (h.interface(), h.member()) else { continue };
        let sender = h.sender().map(|s| s.to_string()).unwrap_or_default();
        match (iface.as_str(), member.as_str()) {
            ("org.freedesktop.DBus", "NameOwnerChanged") => {
                if let Ok((name, _, new)) = msg.body().deserialize::<(String, String, String)>() {
                    if new.is_empty() {
                        vanished(&conn, name);
                    }
                }
            }
            (WATCHER, "StatusNotifierItemRegistered") => {
                if let Ok(key) = msg.body().deserialize::<String>() {
                    refresh(key);
                }
            }
            (WATCHER, "StatusNotifierItemUnregistered") => {
                if let Ok(key) = msg.body().deserialize::<String>() {
                    main_thread(move || remove(|i| i.key == key));
                }
            }
            (ITEM, "NewIcon" | "NewAttentionIcon" | "NewStatus" | "NewTitle") => main_thread(move || {
                for key in ITEMS.with(|v| v.borrow().iter().filter(|i| i.owner == sender).map(|i| i.key.clone()).collect::<Vec<_>>()) {
                    refresh(key);
                }
            }),
            _ => {}
        }
    }
    Ok(())
}

/// Un nom a quitté le bus : ses icônes partent.
fn vanished(conn: &Connection, name: String) {
    if OWNED.load(Ordering::SeqCst) {
        let gone: Vec<String> = {
            let mut r = REGISTERED.lock().unwrap();
            let gone = r.iter().filter(|k| split(k).0 == name).cloned().collect();
            r.retain(|k| split(k).0 != name);
            gone
        };
        for k in gone {
            let _ = conn.emit_signal(None::<&str>, WPATH, WATCHER, "StatusNotifierItemUnregistered", &(k,));
        }
    }
    main_thread(move || remove(|i| split(&i.key).0 == name || i.owner == name));
}

/// « :1.4/org/ayatana/x » → (":1.4", "/org/ayatana/x") ; sans chemin, celui de la spécification.
fn split(key: &str) -> (&str, &str) {
    match key.find('/') {
        Some(i) => (&key[..i], &key[i..]),
        None => (key, "/StatusNotifierItem"),
    }
}

// ── Lire un élément ────────────────────────────────────────────────────────

fn refresh(key: String) {
    std::thread::spawn(move || {
        if let Some(it) = fetch(&key) {
            main_thread(move || upsert(it));
        }
    });
}

fn fetch(key: &str) -> Option<Item> {
    let conn = CONN.get()?;
    let (bus, path) = split(key);
    let r = conn.call_method(Some(bus), path, Some(PROPS), "GetAll", &(ITEM,)).ok()?;
    let p: HashMap<String, OwnedValue> = r.body().deserialize().ok()?;
    let get = |k: &str| p.get(k).and_then(|v| v.try_clone().ok());
    let s = |k: &str| get(k).and_then(|v| String::try_from(v).ok()).unwrap_or_default();
    let pix = |k: &str| get(k).and_then(|v| Vec::<(i32, i32, Vec<u8>)>::try_from(v).ok()).and_then(|v| pixmap(&v));
    let owner = if bus.starts_with(':') {
        bus.to_string()
    } else {
        let r = conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetNameOwner", &(bus,)).ok()?;
        r.body().deserialize::<String>().ok()?
    };
    let pre = if s("Status") == "NeedsAttention" { "Attention" } else { "" };
    let icon = named(&s(&format!("{pre}IconName")), &s("IconThemePath"))
        .or_else(|| pix(&format!("{pre}IconPixmap")))
        .or_else(|| named(&s("IconName"), &s("IconThemePath")))
        .or_else(|| pix("IconPixmap"));
    let menu = get("Menu").and_then(|v| OwnedObjectPath::try_from(v).ok()).map(|o| o.to_string()).filter(|m| m != "/");
    let title = [s("Title"), s("Id")].into_iter().find(|t| !t.is_empty()).unwrap_or_default();
    Some(Item {
        key: key.to_string(),
        owner,
        title,
        icon,
        is_menu: get("ItemIsMenu").and_then(|v| bool::try_from(v).ok()).unwrap_or(false),
        menu,
    })
}

/// Une icône par son nom : d'abord dans le dossier que l'appli donne, puis dans le thème.
fn named(name: &str, theme_path: &str) -> Option<Pixels> {
    if name.is_empty() {
        return None;
    }
    let local = (!theme_path.is_empty()).then(|| {
        ["png", "svg"].iter().map(|e| std::path::Path::new(theme_path).join(format!("{name}.{e}"))).find(|p| p.exists())
    }).flatten();
    icons::load(&local.or_else(|| icons::find(name))?, SIZE)
}

/// La plus grande des images brutes (ARGB32, octets dans l'ordre du réseau), en RGBA.
fn pixmap(list: &[(i32, i32, Vec<u8>)]) -> Option<Pixels> {
    let (w, h, data) = list.iter().filter(|(w, h, d)| *w > 0 && *h > 0 && d.len() >= (*w * *h * 4) as usize).max_by_key(|(w, h, _)| w * h)?;
    let rgba: Vec<u8> = data[..(*w * *h * 4) as usize].chunks_exact(4).flat_map(|p| [p[1], p[2], p[3], p[0]]).collect();
    let mut img = image::RgbaImage::from_raw(*w as u32, *h as u32, rgba)?;
    if img.width() > SIZE || img.height() > SIZE {
        img = image::imageops::resize(&img, SIZE, SIZE, image::imageops::FilterType::Triangle);
    }
    Some(Pixels::clone_from_slice(img.as_raw(), img.width(), img.height()))
}

fn upsert(it: Item) {
    ITEMS.with(|v| {
        let mut v = v.borrow_mut();
        match v.iter_mut().find(|i| i.key == it.key) {
            Some(i) => *i = it,
            None => v.push(it),
        }
    });
    push();
}

fn remove(f: impl Fn(&Item) -> bool) {
    let gone: Vec<String> = ITEMS.with(|v| {
        let mut v = v.borrow_mut();
        let gone = v.iter().filter(|i| f(i)).map(|i| i.key.clone()).collect();
        v.retain(|i| !f(i));
        gone
    });
    if MENU.with(|m| m.borrow().as_ref().is_some_and(|m| gone.contains(&m.key))) {
        close_menu();
    }
    push();
}

pub fn push() {
    let items: Vec<TrayItem> = ITEMS.with(|v| v.borrow().iter().map(|i| TrayItem {
        icon: i.icon.clone().map(slint::Image::from_rgba8).unwrap_or_default(),
        title: i.title.as_str().into(),
    }).collect());
    let open = MENU.with(|m| m.borrow().as_ref().map(|m| m.key.clone()));
    let index = ITEMS.with(|v| v.borrow().iter().position(|i| Some(&i.key) == open.as_ref()).map_or(-1, |i| i as i32));
    each(|u| {
        u.set_tray(model(items.clone()));
        u.set_tray_menu_item(index);
    });
    push_menu();
}

// ── Activer, et le menu ────────────────────────────────────────────────────

fn item(i: usize) -> Option<Item> {
    ITEMS.with(|v| v.borrow().get(i).cloned())
}

/// Clic gauche : activer (puis fermer le panneau) ; clic droit, ou élément qui n'est qu'un menu : son menu.
fn click(i: usize, right: bool) {
    let Some(it) = item(i) else { return };
    if right || it.is_menu {
        if MENU.with(|m| m.borrow().as_ref().is_some_and(|m| m.key == it.key)) { close_menu() } else { open_menu(&it, vec![]) }
        return;
    }
    crate::shell::close();
    let (bus, path) = split(&it.key);
    let (bus, path) = (bus.to_string(), path.to_string());
    background(
        move || CONN.get().is_some_and(|c| c.call_method(Some(bus.as_str()), path.as_str(), Some(ITEM), "Activate", &(0i32, 0i32)).is_ok()),
        // Pas d'Activate (certaines applis Ayatana) : le menu, comme ailleurs.
        move |ok| if !ok && it.menu.is_some() { crate::shell::open("control", "main"); open_menu(&it, vec![]) },
    );
}

/// Charge le menu (prévenu par AboutToShow) et le montre au niveau `stack`.
fn open_menu(it: &Item, stack: Vec<i32>) {
    let Some(path) = it.menu.clone() else { return };
    let bus = split(&it.key).0.to_string();
    let (key, title) = (it.key.clone(), it.title.to_uppercase());
    let parent = stack.last().copied().unwrap_or(0);
    background(
        move || {
            let c = CONN.get()?;
            let _ = c.call_method(Some(bus.as_str()), path.as_str(), Some(MENU_IFACE), "AboutToShow", &(parent,));
            let r = c.call_method(Some(bus.as_str()), path.as_str(), Some(MENU_IFACE), "GetLayout", &(0i32, -1i32, Vec::<String>::new())).ok()?;
            let (_, root): (u32, Layout) = r.body().deserialize().ok()?;
            Some(parse(root))
        },
        move |root| {
            let Some(root) = root else { return };
            MENU.with(|m| *m.borrow_mut() = Some(Menu { key, title, root, stack }));
            each(|u| u.set_tray_menu_sel(-1));
            push();
        },
    );
}

fn close_menu() {
    MENU.with(|m| *m.borrow_mut() = None);
    each(|u| u.set_tray_menu_item(-1));
    push_menu();
}

type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

/// Une branche de GetLayout : (id, propriétés, enfants en variantes).
fn parse((id, props, children): Layout) -> Entry {
    let get = |k: &str| props.get(k).and_then(|v| v.try_clone().ok());
    let s = |k: &str| get(k).and_then(|v| String::try_from(v).ok()).unwrap_or_default();
    let flag = |k: &str| get(k).and_then(|v| bool::try_from(v).ok()).unwrap_or(true);
    let children: Vec<Entry> = children.into_iter().filter_map(|c| Layout::try_from(c).ok()).map(parse).collect();
    Entry {
        id,
        label: mnemonic(&s("label")),
        enabled: flag("enabled"),
        visible: flag("visible"),
        separator: s("type") == "separator",
        toggle: s("toggle-type"),
        on: get("toggle-state").and_then(|v| i32::try_from(v).ok()) == Some(1),
        submenu: s("children-display") == "submenu" || !children.is_empty(),
        children,
    }
}

/// « _Ouvrir » → « Ouvrir », « a__b » → « a_b ».
fn mnemonic(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '_' {
            out.push(c);
        } else if it.peek() == Some(&'_') {
            out.push(it.next().unwrap());
        }
    }
    out
}

/// Les entrées visibles du niveau ouvert.
fn level(m: &Menu) -> Vec<Entry> {
    let mut e = &m.root;
    for id in &m.stack {
        match e.children.iter().find(|c| c.id == *id) {
            Some(c) => e = c,
            None => break,
        }
    }
    e.children.iter().filter(|c| c.visible).cloned().collect()
}

fn selectable(e: &Entry) -> bool {
    !e.separator && e.enabled
}

fn push_menu() {
    let (shown, title, nested, entries) = MENU.with(|m| match &*m.borrow() {
        None => (false, String::new(), false, vec![]),
        Some(m) => {
            let title = m.stack.last().and_then(|id| find(&m.root, *id)).map_or(m.title.clone(), |e| e.label.to_uppercase());
            (true, title, !m.stack.is_empty(), level(m))
        }
    });
    let view: Vec<MenuEntry> = entries.iter().map(|e| MenuEntry {
        label: e.label.as_str().into(),
        enabled: e.enabled,
        separator: e.separator,
        check: match (e.toggle.as_str(), e.on) {
            ("checkmark", true) => "check_box",
            ("checkmark", false) => "check_box_outline_blank",
            ("radio", true) => "radio_button_checked",
            ("radio", false) => "radio_button_unchecked",
            _ => "",
        }.into(),
        sub: e.submenu,
    }).collect();
    each(|u| {
        u.set_tray_menu(model(view.clone()));
        u.set_tray_menu_shown(shown);
        u.set_tray_menu_title(title.as_str().into());
        u.set_tray_menu_nested(nested);
    });
}

fn find(e: &Entry, id: i32) -> Option<&Entry> {
    if e.id == id { Some(e) } else { e.children.iter().find_map(|c| find(c, id)) }
}

/// Une entrée du niveau ouvert : un sous-menu s'ouvre, le reste est envoyé à l'appli et le panneau se ferme.
fn menu_click(i: usize) {
    let Some((it, e, stack)) = MENU.with(|m| {
        let m = m.borrow();
        let m = m.as_ref()?;
        Some((ITEMS.with(|v| v.borrow().iter().find(|x| x.key == m.key).cloned())?, level(m).get(i)?.clone(), m.stack.clone()))
    }) else { return };
    if !selectable(&e) {
        return;
    }
    if e.submenu {
        open_menu(&it, [stack, vec![e.id]].concat());
        return;
    }
    let Some(path) = it.menu.clone() else { return };
    let bus = split(&it.key).0.to_string();
    std::thread::spawn(move || {
        if let Some(c) = CONN.get() {
            let _ = c.call_method(Some(bus.as_str()), path.as_str(), Some(MENU_IFACE), "Event", &(e.id, "clicked", Value::from(0i32), 0u32));
        }
    });
    close_menu();
    crate::shell::close();
}

fn back() {
    let nested = MENU.with(|m| m.borrow_mut().as_mut().is_some_and(|m| m.stack.pop().is_some()));
    if nested {
        each(|u| u.set_tray_menu_sel(-1));
        push_menu();
    } else {
        close_menu();
    }
}

/// Flèches : l'entrée suivante qu'on peut choisir, en bouclant.
fn step(cur: i32, d: i32) -> i32 {
    let entries = MENU.with(|m| m.borrow().as_ref().map(level).unwrap_or_default());
    let n = entries.len() as i32;
    let mut j = if cur < 0 { if d > 0 { -1 } else { n } } else { cur };
    for _ in 0..n {
        j = (j + d).rem_euclid(n);
        if selectable(&entries[j as usize]) {
            return j;
        }
    }
    -1
}

/// Le panneau a changé de vue : le menu ne vit que sur la page principale du centre.
pub fn opened(mode: &str, page: &str) {
    if (mode != "control" || page != "main") && MENU.with(|m| m.borrow().is_some()) {
        close_menu();
    }
}

pub fn wire(ui: &Ui) {
    ui.on_tray_click(|i, right| click(i as usize, right));
    ui.on_tray_menu_click(|i| menu_click(i as usize));
    ui.on_tray_menu_back(back);
    ui.on_tray_menu_move(|cur, d| {
        let j = step(cur, d);
        each(|u| u.set_tray_menu_sel(j));
    });
}

/// `dot ipc tray …` : pour tester sans souris (list, click <i> [right], menu, menu <i>, menu back).
pub fn command(args: &[&str]) -> Option<String> {
    match args {
        ["list"] => Some(ITEMS.with(|v| v.borrow().iter().enumerate().map(|(i, it)| format!("{i}:{}", it.title)).collect::<Vec<_>>().join(" | "))),
        ["click", i, rest @ ..] => {
            click(i.parse().ok()?, rest == ["right"]);
            Some("ok".into())
        }
        ["menu"] => Some(MENU.with(|m| m.borrow().as_ref().map(|m| {
            level(m).iter().enumerate().map(|(i, e)| format!("{i}:{}", if e.separator { "—" } else { &e.label })).collect::<Vec<_>>().join(" | ")
        })).unwrap_or_else(|| "no menu".into())),
        ["menu", "back"] => {
            back();
            Some("ok".into())
        }
        ["menu", i] => {
            menu_click(i.parse().ok()?);
            Some("ok".into())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::StructureBuilder;

    #[test]
    fn pixmap_takes_largest_and_converts_argb() {
        // 1×1 rouge opaque, et 2×2 : un pixel vert à moitié transparent puis du bleu.
        let small = (1, 1, vec![255, 255, 0, 0]);
        let big = (2, 2, vec![128, 0, 255, 0, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255]);
        let p = pixmap(&[small, big, (4, 4, vec![0; 3])]).unwrap(); // le 4×4 tronqué est ignoré
        assert_eq!((p.width(), p.height()), (2, 2));
        assert_eq!(p.as_bytes()[..8], [0, 255, 0, 128, 0, 0, 255, 255]);
        assert!(pixmap(&[]).is_none());
    }

    fn node(id: i32, props: &[(&str, Value<'static>)], children: Vec<Value<'static>>) -> Value<'static> {
        let props: HashMap<String, Value<'static>> = props.iter().map(|(k, v)| (k.to_string(), v.try_clone().unwrap())).collect();
        StructureBuilder::new()
            .add_field(id)
            .add_field(props)
            .add_field(children)
            .build()
            .unwrap()
            .into()
    }

    #[test]
    fn layout_parsing() {
        let sub = node(3, &[("label", "_Recent".into()), ("children-display", "submenu".into())],
                       vec![node(4, &[("label", "a__b.txt".into())], vec![])]);
        let tree = node(0, &[], vec![
            node(1, &[("label", "_Show".into()), ("toggle-type", "checkmark".into()), ("toggle-state", 1i32.into())], vec![]),
            node(2, &[("type", "separator".into())], vec![]),
            sub,
            node(5, &[("label", "Hidden".into()), ("visible", false.into())], vec![]),
            node(6, &[("label", "Quit".into()), ("enabled", false.into())], vec![]),
        ]);
        // Comme la réponse de GetLayout : passer par l'encodage D-Bus.
        let ctx = zbus::zvariant::serialized::Context::new_dbus(zbus::zvariant::LE, 0);
        let bytes = zbus::zvariant::to_bytes(ctx, &tree).unwrap();
        let v: OwnedValue = bytes.deserialize::<Value>().unwrap().0.try_to_owned().unwrap();
        let root = parse(Layout::try_from(v).unwrap());
        assert_eq!(root.children.len(), 5);
        let c = &root.children;
        assert_eq!((c[0].label.as_str(), c[0].toggle.as_str(), c[0].on, c[0].enabled), ("Show", "checkmark", true, true));
        assert!(c[1].separator);
        assert!(c[2].submenu && c[2].label == "Recent" && c[2].children[0].label == "a_b.txt");
        assert!(!c[3].visible && !c[4].enabled);
        let m = Menu { key: String::new(), title: String::new(), root: root.clone(), stack: vec![] };
        assert_eq!(level(&m).len(), 4);
        assert_eq!(level(&Menu { stack: vec![3], ..m })[0].id, 4);
    }
}
