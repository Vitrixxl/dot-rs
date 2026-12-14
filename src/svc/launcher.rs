//! Le lanceur : les applis souvent ouvertes d'abord, icônes en noir et blanc sauf la choisie.
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::icons::{self, Pixels};
use crate::shell::{close, each, model, save_settings, with};
use crate::svc::{background, spawn};
use crate::{App, Ui};

#[derive(Clone)]
pub struct Entry {
    id: String,
    name: String,
    generic: String,
    comment: String,
    keywords: String,
    icon: String,
    exec: String,
    terminal: bool,
}

thread_local! {
    static ENTRIES: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    static SHOWN: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    static ICONS: RefCell<HashMap<String, Option<(slint::Image, slint::Image)>>> = RefCell::new(HashMap::new());
    static QUERY: RefCell<String> = const { RefCell::new(String::new()) };
}

fn dirs() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let mut d = vec![std::env::var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or(home.join(".local/share"))];
    d.extend(std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into()).split(':').map(PathBuf::from));
    d.into_iter().map(|p| p.join("applications")).collect()
}

fn parse(id: String, text: &str) -> Option<Entry> {
    let mut in_main = false;
    let mut kv: HashMap<&str, &str> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if in_main {
            if let Some((k, v)) = line.split_once('=') {
                kv.entry(k.trim()).or_insert(v.trim());
            }
        }
    }
    let yes = |k: &str| kv.get(k).is_some_and(|v| *v == "true");
    if kv.get("Type").is_some_and(|t| *t != "Application") || yes("NoDisplay") || yes("Hidden") || !kv.contains_key("Exec") {
        return None;
    }
    let g = |k: &str| kv.get(k).copied().unwrap_or("").to_string();
    Some(Entry {
        id,
        name: g("Name"),
        generic: g("GenericName"),
        comment: g("Comment"),
        keywords: g("Keywords").replace(';', " "),
        icon: g("Icon"),
        exec: g("Exec"),
        terminal: yes("Terminal"),
    })
}

fn scan() -> Vec<Entry> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for d in dirs() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut files: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "desktop")).collect();
        files.sort();
        for p in files {
            let id = p.file_name().unwrap().to_string_lossy().to_string();
            if !seen.insert(id.clone()) {
                continue; // le premier dossier l'emporte (~/.local d'abord)
            }
            if let Some(e) = std::fs::read_to_string(&p).ok().and_then(|t| parse(id, &t)) {
                out.push(e);
            }
        }
    }
    out
}

fn score(e: &Entry, q: &str) -> u32 {
    let name = e.name.to_lowercase();
    if name.starts_with(q) { return 100; }
    if name.split(|c: char| c.is_whitespace() || "-_.".contains(c)).any(|w| w.starts_with(q)) { return 80; }
    if name.contains(q) { return 60; }
    if format!("{} {} {}", e.generic, e.id, e.keywords).to_lowercase().contains(q) { return 30; }
    let mut it = q.chars().peekable();
    for ch in name.chars() {
        if it.peek() == Some(&ch) { it.next(); }
    }
    if it.peek().is_none() { 10 } else { 0 }
}

pub fn search(q: &str) {
    QUERY.with(|c| *c.borrow_mut() = q.to_string());
    // Requête vide = le lanceur s'ouvre : on relit les .desktop, une appli installée depuis apparaît.
    if q.is_empty() || ENTRIES.with(|e| e.borrow().is_empty()) {
        background(scan, |es| {
            ENTRIES.with(|e| *e.borrow_mut() = es);
            list(&QUERY.with(|c| c.borrow().clone())); // ce qui est tapé maintenant, pas à l'ouverture
        });
    }
    list(q);
}

fn list(q: &str) {
    if ENTRIES.with(|e| e.borrow().is_empty()) {
        return;
    }
    let q = q.trim().to_lowercase();
    let uses = with(|s| s.settings.launches.clone());
    let n = |e: &Entry| uses.get(&e.id).copied().unwrap_or(0);
    let shown: Vec<Entry> = ENTRIES.with(|es| {
        let es = es.borrow();
        if q.is_empty() {
            let mut used: Vec<Entry> = es.iter().filter(|e| n(e) > 0).cloned().collect();
            used.sort_by_key(|e| std::cmp::Reverse(n(e)));
            if used.is_empty() {
                let mut all = es.clone();
                all.sort_by_key(|e| e.name.to_lowercase());
                all.truncate(6);
                return all;
            }
            used.truncate(6);
            used
        } else {
            let mut scored: Vec<(u32, &Entry)> = es.iter().map(|e| (score(e, &q), e)).filter(|x| x.0 > 0).collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(n(b.1).cmp(&n(a.1))));
            scored.into_iter().take(7).map(|x| x.1.clone()).collect()
        }
    });
    SHOWN.with(|s| *s.borrow_mut() = shown.clone());
    show(&shown);
    load_icons(&shown, || show(&SHOWN.with(|s| s.borrow().clone())));
}

/// Les icônes manquantes : chargées à part, puis `then` redessine la liste.
fn load_icons(shown: &[Entry], then: fn()) {
    let missing: Vec<String> = shown.iter().map(|e| e.icon.clone()).filter(|i| ICONS.with(|c| !c.borrow().contains_key(i))).collect();
    if !missing.is_empty() {
        background(
            move || missing.into_iter().map(|i| { let p = icons::find(&i).and_then(|f| icons::load(&f, 56)); (i, p) }).collect::<Vec<(String, Option<Pixels>)>>(),
            move |loaded| {
                ICONS.with(|c| {
                    for (i, p) in loaded {
                        c.borrow_mut().insert(i, p.map(|p| (slint::Image::from_rgba8(p.clone()), slint::Image::from_rgba8(icons::gray(&p)))));
                    }
                });
                then();
            },
        );
    }
}

thread_local! {
    static HOME_APPS: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
}

/// Le widget Apps de l'accueil : toutes les applis, les plus lancées d'abord, puis par nom.
pub fn home_apps() {
    background(scan, |es| {
        ENTRIES.with(|e| *e.borrow_mut() = es);
        list_home();
    });
    list_home(); // tout de suite avec la liste connue, puis avec la relue
}

fn list_home() {
    let uses = with(|s| s.settings.launches.clone());
    let mut all = ENTRIES.with(|e| e.borrow().clone());
    all.sort_by_cached_key(|e| (std::cmp::Reverse(uses.get(&e.id).copied().unwrap_or(0)), e.name.to_lowercase()));
    all.truncate(96);
    HOME_APPS.with(|h| *h.borrow_mut() = all.clone());
    show_home();
    load_icons(&all, show_home);
}

fn show_home() {
    let apps: Vec<App> = HOME_APPS.with(|h| h.borrow().iter().map(app).collect());
    each(|u| u.set_home_apps(model(apps.clone())));
}

pub fn home_launch(i: i32) {
    if let Some(e) = HOME_APPS.with(|h| h.borrow().get(i as usize).cloned()) {
        run(&e);
    }
}

fn app(e: &Entry) -> App {
    let icon = ICONS.with(|c| c.borrow().get(&e.icon).cloned().flatten());
    App {
        name: e.name.as_str().into(),
        sub: if e.generic.is_empty() { e.comment.to_uppercase() } else { e.generic.to_uppercase() }.into(),
        has_icon: icon.is_some(),
        icon: icon.as_ref().map(|i| i.0.clone()).unwrap_or_default(),
        gray: icon.map(|i| i.1).unwrap_or_default(),
    }
}

fn show(shown: &[Entry]) {
    let apps: Vec<App> = shown.iter().map(app).collect();
    each(|u| u.set_apps(model(apps.clone())));
}

/// La ligne de commande d'une entrée, sans les codes de champ (%f, %U…).
fn command(e: &Entry) -> String {
    let exec: String = e.exec.split_whitespace().filter(|w| !(w.len() == 2 && w.starts_with('%'))).collect::<Vec<_>>().join(" ");
    if e.terminal { format!("xdg-terminal-exec {exec}") } else { exec }
}

fn run(e: &Entry) {
    with(|s| *s.settings.launches.entry(e.id.clone()).or_insert(0) += 1);
    save_settings();
    spawn(&["setsid", "-f", "sh", "-c", &command(e)]);
}

pub fn launch_id(id: &str) {
    let id = if id.ends_with(".desktop") { id.to_string() } else { format!("{id}.desktop") };
    let find = || ENTRIES.with(|es| es.borrow().iter().find(|e| e.id == id).cloned());
    let e = find().or_else(|| {
        ENTRIES.with(|e| *e.borrow_mut() = scan()); // pas connue : installée depuis le dernier relevé
        find()
    });
    if let Some(e) = e {
        run(&e);
    }
}

pub fn wire(ui: &Ui) {
    ui.on_search(|q| search(&q));
    ui.on_launch(|i| {
        if let Some(e) = SHOWN.with(|s| s.borrow().get(i as usize).cloned()) {
            close();
            run(&e);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scores_and_exec() {
        let e = parse("foot.desktop".into(), "[Desktop Entry]\nType=Application\nName=Foot Terminal\nExec=foot %U\nKeywords=shell;\n").unwrap();
        assert_eq!(score(&e, "foo"), 100);
        assert_eq!(score(&e, "term"), 80);
        assert_eq!(score(&e, "shell"), 30);
        assert_eq!(score(&e, "ftl"), 10);
        assert_eq!(command(&e), "foot");
        assert!(parse("x".into(), "[Desktop Entry]\nType=Application\nNoDisplay=true\nExec=x\n").is_none());
    }
}
