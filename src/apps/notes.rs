//! Les notes : portage de Notes.qml. Le disque passe par backends/notes.py (list, search, create…),
//! la page ouverte est lue et écrite ici. Vim est dans vim.rs ; le TextInput reste la vérité du texte.
use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use slint::platform::Key;
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use super::vim::{Mode, Vim};
use crate::{NoteBlock, NoteGone, NoteIcon, NotePage, NotesWindow};

/// Les icônes de Nexus Notes, sous les mêmes noms : une page garde la sienne.
const ICONS: [(&str, &str); 20] = [
    ("page", "description"), ("note", "edit_note"), ("star", "star"), ("pin", "push_pin"), ("bookmark", "bookmark"),
    ("important", "priority_high"), ("done", "check_circle"), ("folder", "folder"), ("home", "home"), ("people", "group"),
    ("calendar", "calendar_month"), ("time", "schedule"), ("mail", "mail"), ("science", "science"), ("tools", "build"),
    ("idea", "lightbulb"), ("photo", "photo_camera"), ("music", "music_note"), ("games", "sports_esports"), ("sun", "sunny"),
];

/// La liste « / » : libellé, glyphe, ce qui commence la ligne, ce qui la finit.
const BLOCKS: [(&str, &str, &str, &str); 11] = [
    ("Heading 1", "format_h1", "# ", ""),
    ("Heading 2", "format_h2", "## ", ""),
    ("Heading 3", "format_h3", "### ", ""),
    ("Bulleted list", "format_list_bulleted", "- ", ""),
    ("Numbered list", "format_list_numbered", "1. ", ""),
    ("To-do", "check_box", "- [ ] ", ""),
    ("Quote", "format_quote", "> ", ""),
    ("Callout", "lightbulb", "> [!NOTE]\n> ", ""),
    ("Code block", "code", "```\n", "\n```"),
    ("Divider", "horizontal_rule", "---\n", ""),
    ("Table", "table", "| | |\n|---|---|\n| ", " | |"),
];

fn glyph(key: &str) -> &'static str {
    ICONS.iter().find(|(k, _)| *k == key).map_or("", |(_, g)| g)
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    vim: bool,
    last: String,
}
impl Default for Saved {
    fn default() -> Self {
        Saved { vim: true, last: String::new() }
    }
}

#[derive(Deserialize, Clone)]
struct Page {
    rel: String,
    title: String,
    icon: String,
    depth: i32,
}
#[derive(Deserialize)]
struct Hit {
    rel: String,
    line: String,
}
#[derive(Deserialize)]
struct Gone {
    file: String,
    title: String,
    when: f64,
}

struct Notes {
    ui: Weak<NotesWindow>,
    dir: PathBuf,
    pages: Vec<Page>,
    hits: Option<Vec<Hit>>, // résultats dans le texte, None sans recherche
    rel: String,
    front: String, // l'en-tête (---…---) de la page, gardé tel quel
    saved: Saved,
    ed: Vim,
    slash: Option<usize>, // où est le « / », None sans menu
    pick: usize,
    was: usize, // la longueur d'avant : seul ce qu'on tape ouvre le menu
    save: Timer,
    look: Timer,
    poll: Timer,
    stamp: Option<SystemTime>, // la date de la page sur le disque, et du dossier
    dir_stamp: Option<SystemTime>,
}

thread_local! {
    static N: RefCell<Option<Notes>> = const { RefCell::new(None) };
}

/// L'état et la fenêtre ; rien si elle est fermée ou si on y est déjà (rappel pendant un appel).
fn with<R>(f: impl FnOnce(&mut Notes, &NotesWindow) -> R) -> Option<R> {
    N.with(|n| {
        let mut n = n.try_borrow_mut().ok()?;
        let n = n.as_mut()?;
        let ui = n.ui.upgrade()?;
        Some(f(n, &ui))
    })
}

/// notes.py dans un fil ; `done` revient dans la boucle avec le JSON.
fn call(args: Vec<String>, done: impl FnOnce(&mut Notes, &NotesWindow, Value) + Send + 'static) {
    std::thread::spawn(move || {
        let out = std::process::Command::new("python3").arg(super::backend("notes.py")).args(&args).output();
        let v = out.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or(Value::Null);
        let _ = slint::invoke_from_event_loop(move || {
            with(|n, ui| done(n, ui, v));
        });
    });
}

fn state_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    base.join("dot/notes.json")
}

fn mtime(p: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn byte(t: &[char], i: usize) -> i32 {
    t[..i.min(t.len())].iter().map(|c| c.len_utf8()).sum::<usize>() as i32
}

fn chars_before(s: &str, b: i32) -> usize {
    s.char_indices().take_while(|(i, _)| (*i as i32) < b).count()
}

fn last_part(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or("")
}

/// L'en-tête d'une page : `---\n…\n---\n` suivi d'au plus une ligne vide (comme la regex de Notes.qml).
fn split_front(raw: &str) -> usize {
    if !raw.starts_with("---\n") {
        return 0;
    }
    match raw[4..].find("\n---\n") {
        Some(i) => {
            let e = 4 + i + 5;
            if raw[e..].starts_with('\n') { e + 1 } else { e }
        }
        None => 0,
    }
}

/// Le texte d'une ligne sans sa marque de bloc (titre, liste, tâche, citation).
fn strip_block(l: &str) -> &str {
    let h = l.bytes().take_while(|&c| c == b'#').count();
    if (1..=6).contains(&h) && l[h..].starts_with(' ') {
        return &l[h + 1..];
    }
    for p in ["- [ ] ", "- [x] ", "- [X] ", "* [ ] ", "* [x] ", "* [X] ", "- ", "* "] {
        if let Some(r) = l.strip_prefix(p) {
            return r;
        }
    }
    let d = l.bytes().take_while(u8::is_ascii_digit).count();
    if d > 0 && l[d..].starts_with(". ") {
        return &l[d + 2..];
    }
    l.strip_prefix("> ").unwrap_or(l)
}

fn ago(ms: f64) -> String {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64);
    let s = (now - ms) / 1000.0;
    if s < 3600.0 {
        format!("{} MIN AGO", (s / 60.0).round().max(1.0))
    } else if s < 86400.0 {
        format!("{} H AGO", (s / 3600.0).round())
    } else {
        format!("{} D AGO", (s / 86400.0).round())
    }
}

impl Notes {
    fn path(&self) -> Option<PathBuf> {
        (!self.rel.is_empty() && !self.dir.as_os_str().is_empty()).then(|| self.dir.join(format!("{}.md", self.rel)))
    }

    fn store(&self) {
        let p = state_path();
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let _ = std::fs::write(p, serde_json::to_string(&self.saved).unwrap_or_default());
    }

    fn compose(&self, ui: &NotesWindow) -> String {
        self.front.clone() + &ui.get_body_text()
    }

    /// Écrit la page d'un coup (fichier temporaire caché puis renommé : le téléphone ne voit jamais une demi-page).
    fn write(&mut self, ui: &NotesWindow) {
        let Some(p) = self.path() else { return };
        let tmp = p.with_file_name(format!(".{}.tmp", last_part(&self.rel)));
        if std::fs::write(&tmp, self.compose(ui)).and_then(|_| std::fs::rename(&tmp, &p)).is_ok() {
            self.stamp = mtime(&p);
        }
    }

    fn flush(&mut self, ui: &NotesWindow) {
        if self.save.running() {
            self.save.stop();
            self.write(ui);
        }
    }

    fn schedule_save(&self) {
        if !self.rel.is_empty() {
            self.save.start(TimerMode::SingleShot, Duration::from_millis(400), || {
                with(|n, ui| n.write(ui));
            });
        }
    }

    /// Relit la page ouverte.
    fn load(&mut self, ui: &NotesWindow) {
        let raw = self.path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        self.stamp = self.path().and_then(|p| mtime(&p));
        let f = split_front(&raw);
        self.front = raw[..f].to_string();
        let vim = self.saved.vim;
        self.ed.load(&raw[f..], vim);
        self.was = self.ed.t.len();
        self.slash = None;
        ui.set_body_text(raw[f..].into());
        ui.invoke_select(0, 0);
        self.show_mode(ui);
        self.show_slash(ui);
        let i = self.icon();
        ui.set_icon_key(i.clone().into());
        ui.set_icon_glyph(glyph(&i).into());
    }

    fn icon(&self) -> String {
        let Some(l) = self.front.lines().find(|l| l.starts_with("icon:")) else { return String::new() };
        let v = l["icon:".len()..].trim();
        if v.contains(char::is_whitespace) { String::new() } else { v.to_string() }
    }

    fn open(&mut self, ui: &NotesWindow, r: &str, focus: bool) {
        self.flush(ui);
        self.rel = r.to_string();
        ui.set_rel(r.into());
        ui.set_page_title(last_part(r).into());
        ui.set_title_text(last_part(r).into());
        ui.set_picking(false);
        self.load(ui);
        if focus {
            ui.invoke_focus_body();
        }
        self.saved.last = r.to_string();
        self.store();
    }

    fn refresh(&self, ui: &NotesWindow) {
        call(vec!["list".into()], |n, ui, out| {
            let Ok(pages) = serde_json::from_value::<Vec<Page>>(out) else { return };
            n.pages = pages;
            if n.rel.is_empty() || !n.pages.iter().any(|p| p.rel == n.rel) {
                let first = n.pages.first().map(|p| p.rel.clone()).unwrap_or_default();
                n.open(ui, &first, false);
            }
            n.show(ui);
        });
        if ui.get_in_trash() {
            call(vec!["trashed".into()], |_, ui, out| {
                let gone: Vec<Gone> = serde_json::from_value(out).unwrap_or_default();
                let rows: Vec<NoteGone> = gone
                    .into_iter()
                    .map(|g| NoteGone { file: g.file.into(), title: g.title.into(), ago: ago(g.when).into() })
                    .collect();
                ui.set_trashed(ModelRc::new(VecModel::from(rows)));
            });
        }
    }

    /// La liste montrée : toutes les pages, ou celles qui correspondent à la recherche.
    fn show(&self, ui: &NotesWindow) {
        let q = ui.get_query().trim().to_lowercase();
        let row = |p: &Page, line: &str, depth| NotePage {
            rel: p.rel.as_str().into(),
            title: p.title.as_str().into(),
            glyph: match glyph(&p.icon) {
                "" => "description",
                g => g,
            }
            .into(),
            depth,
            line: line.into(),
        };
        let rows: Vec<NotePage> = if q.is_empty() {
            self.pages.iter().map(|p| row(p, "", p.depth)).collect()
        } else {
            let hits = self.hits.as_deref().unwrap_or_default();
            self.pages
                .iter()
                .filter_map(|p| {
                    let hit = hits.iter().find(|h| h.rel == p.rel);
                    (p.title.to_lowercase().contains(&q) || hit.is_some()).then(|| row(p, hit.map_or("", |h| &h.line), 0))
                })
                .collect()
        };
        ui.set_pages(ModelRc::new(VecModel::from(rows)));
    }

    fn create(&self) {
        call(vec!["create".into()], |n, ui, out| {
            let Some(r) = out.as_str() else { return };
            n.open(ui, r, false);
            n.refresh(ui);
            let len = ui.get_title_text().len() as i32;
            ui.invoke_focus_title(true, len);
        });
    }

    fn trash(&mut self, ui: &NotesWindow, r: &str) {
        if r == self.rel {
            self.flush(ui);
            self.rel.clear();
        }
        call(vec!["trash".into(), r.into()], |n, ui, _| n.refresh(ui));
    }

    fn rename(&mut self, ui: &NotesWindow) {
        let want = ui.get_title_text().trim().to_string();
        if self.rel.is_empty() || want.is_empty() || want == last_part(&self.rel) {
            ui.set_title_text(last_part(&self.rel).into());
            return;
        }
        self.flush(ui);
        call(vec!["rename".into(), self.rel.clone(), want], |n, ui, out| {
            if let Some(r) = out.as_str() {
                n.rel = r.to_string();
                n.saved.last = r.to_string();
                n.store();
                ui.set_rel(r.into());
                ui.set_page_title(last_part(r).into());
                ui.set_title_text(last_part(r).into());
                n.stamp = n.path().and_then(|p| mtime(&p));
            }
            n.refresh(ui);
        });
    }

    fn set_icon(&mut self, ui: &NotesWindow, key: &str) {
        let mut f = if self.front.is_empty() { "---\n---\n\n".to_string() } else { self.front.clone() };
        // La première ligne « icon: » s'en va…
        let mut start = 0;
        for l in f.split_inclusive('\n') {
            if l.starts_with("icon:") && l.ends_with('\n') {
                f.replace_range(start..start + l.len(), "");
                break;
            }
            start += l.len();
        }
        // …et la nouvelle se met juste avant la fin de l'en-tête.
        if !key.is_empty() {
            f = f.replacen("\n---\n", &format!("\nicon: {key}\n---\n"), 1);
            if let Some(r) = f.strip_prefix("---\n\n") {
                f = format!("---\n{r}");
            }
        }
        self.front = f;
        ui.set_picking(false);
        ui.set_icon_key(key.into());
        ui.set_icon_glyph(glyph(key).into());
        self.save.stop();
        self.write(ui);
        self.refresh(ui);
    }

    fn show_mode(&self, ui: &NotesWindow) {
        ui.set_mode(self.ed.mode.label().into());
        ui.set_pending(self.ed.pending.as_str().into());
    }

    // ── « / » ───────────────────────────────────────────────────────────────
    fn found(&self, t: &[char], p: usize) -> Vec<usize> {
        let Some(s) = self.slash else { return vec![] };
        let q: String = t[(s + 1).min(p)..p.min(t.len())].iter().collect::<String>().to_lowercase();
        (0..BLOCKS.len()).filter(|&i| BLOCKS[i].0.to_lowercase().contains(&q)).collect()
    }

    fn show_slash(&self, ui: &NotesWindow) {
        let found = if self.slash.is_some() {
            let s = ui.get_body_text();
            let t: Vec<char> = s.chars().collect();
            self.found(&t, chars_before(&s, ui.get_body_cursor()))
        } else {
            vec![]
        };
        let rows: Vec<NoteBlock> =
            found.iter().map(|&i| NoteBlock { label: BLOCKS[i].0.into(), glyph: BLOCKS[i].1.into() }).collect();
        ui.set_slash_items(ModelRc::new(VecModel::from(rows)));
        ui.set_slash_pick(self.pick as i32);
    }

    /// Le menu se met sous le « / », dès que le curseur est juste derrière.
    fn place(&self, ui: &NotesWindow, p: usize) {
        if self.slash.map(|s| s + 1) == Some(p) {
            ui.set_slash_x(ui.get_cx() - 9.0);
            ui.set_slash_y(ui.get_cy());
        }
    }

    /// Le texte vient d'être modifié au clavier (insertion, ou sans Vim).
    fn edited(&mut self, ui: &NotesWindow) {
        self.schedule_save();
        let s = ui.get_body_text();
        let t: Vec<char> = s.chars().collect();
        let p = chars_before(&s, ui.get_body_cursor());
        let typed = t.len() == self.was + 1;
        self.was = t.len();
        match self.slash {
            None => {
                let insert = !self.saved.vim || self.ed.mode == Mode::Insert;
                if typed && p >= 1 && t[p - 1] == '/' && (p == 1 || t[p - 2].is_whitespace()) && insert {
                    self.slash = Some(p - 1);
                    self.pick = 0;
                    self.place(ui, p);
                }
            }
            Some(sl) => {
                let q = &t[(sl + 1).min(p)..p];
                if t.get(sl) != Some(&'/') || p <= sl || q.iter().any(|c| c.is_whitespace()) || self.found(&t, p).is_empty() {
                    self.slash = None;
                }
            }
        }
        self.show_slash(ui);
    }

    fn moved(&mut self, ui: &NotesWindow) {
        let Some(sl) = self.slash else { return };
        let s = ui.get_body_text();
        let t: Vec<char> = s.chars().collect();
        let p = chars_before(&s, ui.get_body_cursor());
        if p <= sl || p > sl + 1 + 24 || t[sl + 1..p.min(t.len())].contains(&'\n') {
            self.slash = None;
        }
        self.place(ui, p);
        self.show_slash(ui);
    }

    /// Remplace le « /texte » par le bloc : une ligne vide devient le bloc, sinon son texte y entre.
    fn choose(&mut self, ui: &NotesWindow, b: usize) {
        let Some(sl) = self.slash.take() else { return };
        let (_, _, line, after) = BLOCKS[b];
        let s = ui.get_body_text();
        let p = chars_before(&s, ui.get_body_cursor());
        let mut t: Vec<char> = s.chars().collect();
        t.drain(sl..p.max(sl));
        let a = t[..sl].iter().rposition(|&c| c == '\n').map_or(0, |i| i + 1);
        let e = t[a..].iter().position(|&c| c == '\n').map_or(t.len(), |i| a + i);
        let cur_line: String = t[a..e].iter().collect();
        let old = strip_block(&cur_line);
        let new: Vec<char> = format!("{line}{old}{after}").chars().collect();
        let cur = a + line.chars().count() + old.chars().count();
        t.splice(a..e, new);
        self.was = t.len();
        ui.set_body_text(t.iter().collect::<String>().into());
        ui.invoke_select(byte(&t, cur), byte(&t, cur));
        self.show_slash(ui);
        self.schedule_save();
    }

    /// Une touche dans la page. Vrai : elle est prise ici, le TextInput ne la voit pas.
    fn key(&mut self, ui: &NotesWindow, k: &str, ctrl: bool, shift: bool) -> bool {
        let named = |key: Key| k == SharedString::from(key).as_str();
        if self.slash.is_some() {
            let s = ui.get_body_text();
            let found = self.found(&s.chars().collect::<Vec<_>>(), chars_before(&s, ui.get_body_cursor()));
            if !found.is_empty() {
                let down = named(Key::DownArrow) || (ctrl && k == "n") || (named(Key::Tab) && !shift);
                let up = named(Key::UpArrow) || (ctrl && k == "p") || named(Key::Backtab);
                if down || up {
                    self.pick = (self.pick + if down { 1 } else { found.len() - 1 }) % found.len();
                    self.show_slash(ui);
                    return true;
                }
                if named(Key::Return) {
                    self.choose(ui, found[self.pick.min(found.len() - 1)]);
                    return true;
                }
                if named(Key::Escape) || (ctrl && k == "c") {
                    self.slash = None; // ferme la liste, on reste à écrire
                    self.show_slash(ui);
                    return true;
                }
            }
        }
        let vim = self.saved.vim;
        let insert = self.ed.mode == Mode::Insert;
        // Monter depuis la première ligne : vers le titre.
        if named(Key::UpArrow) && !ctrl && !shift && (!vim || insert) && ui.get_cy() < 5.0 {
            self.above(ui);
            return true;
        }
        if !vim {
            return false;
        }
        // Ctrl+C fait comme Échap : retour au mode normal, ce qui attendait est annulé.
        if named(Key::Escape) || (ctrl && k == "c") {
            self.vim(ui, "Escape");
            return true;
        }
        if insert {
            return false;
        }
        // Ctrl+A… restent ceux du texte ; Ctrl+V et Ctrl+X n'écrivent pas en mode normal.
        if ctrl {
            if k == "r" {
                self.vim(ui, "C-r");
                return true;
            }
            return k == "v" || k == "x";
        }
        let name = [
            (Key::LeftArrow, "Left"),
            (Key::RightArrow, "Right"),
            (Key::UpArrow, "Up"),
            (Key::DownArrow, "Down"),
            (Key::Home, "Home"),
            (Key::End, "End"),
            (Key::Backspace, "Backspace"),
            (Key::Return, "Return"),
        ]
        .into_iter()
        .find(|(key, _)| named(key.clone()))
        .map_or(k, |(_, n)| n);
        // Les touches de modification seules (Maj, Ctrl…) ne comptent pas : 5G passe par Maj.
        if k.chars().next().is_some_and(|c| ('\u{10}'..='\u{18}').contains(&c)) || k.is_empty() {
            return false;
        }
        self.vim(ui, name);
        true
    }

    fn vim(&mut self, ui: &NotesWindow, k: &str) {
        let s = ui.get_body_text();
        self.ed.t = s.chars().collect();
        if !matches!(self.ed.mode, Mode::Visual | Mode::VLine) {
            self.ed.cur = chars_before(&s, ui.get_body_cursor());
        }
        let was = self.ed.mode;
        let up = self.ed.key(k);
        let new: String = self.ed.t.iter().collect();
        if new != s.as_str() {
            self.was = self.ed.t.len();
            ui.set_body_text(new.into());
            self.schedule_save();
        }
        let (a, f) = self.ed.sel.unwrap_or((self.ed.cur, self.ed.cur));
        ui.invoke_select(byte(&self.ed.t, a), byte(&self.ed.t, f));
        if self.ed.mode != was {
            self.slash = None;
            self.show_slash(ui);
        }
        self.show_mode(ui);
        if up {
            self.above(ui);
        }
    }

    fn above(&self, ui: &NotesWindow) {
        let len = ui.get_title_text().len() as i32;
        ui.invoke_focus_title(false, len);
    }

    /// Toutes les secondes : la page a-t-elle changé ailleurs (le téléphone), le dossier aussi ?
    fn tick(&mut self, ui: &NotesWindow) {
        if let Some(p) = self.path() {
            let m = mtime(&p);
            if m != self.stamp {
                self.stamp = m;
                let raw = std::fs::read_to_string(&p).unwrap_or_default();
                if !self.save.running() && raw != self.compose(ui) {
                    self.load(ui);
                    self.refresh(ui); // son icône a pu changer
                }
            }
        }
        let d = mtime(&self.dir);
        if d != self.dir_stamp {
            self.dir_stamp = d;
            self.refresh(ui);
        }
    }
}

pub fn open() -> NotesWindow {
    let ui = super::toplevel("notes", (640, 420), || NotesWindow::new().unwrap());
    let saved: Saved =
        std::fs::read_to_string(state_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    ui.set_vim(saved.vim);
    ui.set_icons(ModelRc::new(VecModel::from(
        ICONS.iter().map(|(k, g)| NoteIcon { key: (*k).into(), glyph: (*g).into() }).collect::<Vec<_>>(),
    )));
    let n = Notes {
        ui: ui.as_weak(),
        dir: PathBuf::new(),
        pages: vec![],
        hits: None,
        rel: String::new(),
        front: String::new(),
        ed: Vim::new(saved.vim),
        saved,
        slash: None,
        pick: 0,
        was: 0,
        save: Timer::default(),
        look: Timer::default(),
        poll: Timer::default(),
        stamp: None,
        dir_stamp: None,
    };
    n.store();
    n.show_mode(&ui);
    N.with(|s| *s.borrow_mut() = Some(n));

    ui.on_create(|| {
        with(|n, _| n.create());
    });
    ui.on_open(|r, focus| {
        with(|n, ui| n.open(ui, &r, focus));
    });
    ui.on_trash(|r| {
        with(|n, ui| n.trash(ui, &r));
    });
    ui.on_restore(|f| {
        call(vec!["restore".into(), f.into()], |n, ui, out| {
            ui.set_in_trash(false);
            n.refresh(ui);
            if let Some(r) = out.as_str() {
                n.open(ui, r, true);
            }
        });
    });
    ui.on_forget(|f| call(vec!["forget".into(), f.into()], |n, ui, _| n.refresh(ui)));
    ui.on_rename(|| {
        with(|n, ui| n.rename(ui));
    });
    ui.on_set_icon(|k| {
        with(|n, ui| n.set_icon(ui, &k));
    });
    ui.on_toggle_vim(|| {
        with(|n, ui| {
            n.saved.vim = !n.saved.vim;
            n.store();
            n.ed.reset(n.saved.vim);
            ui.set_vim(n.saved.vim);
            n.show_mode(ui);
        });
    });
    ui.on_toggle_trash(|| {
        with(|n, ui| {
            ui.set_in_trash(!ui.get_in_trash());
            if ui.get_in_trash() {
                n.refresh(ui);
            }
        });
    });
    ui.on_quit(|| {
        with(|n, ui| {
            n.flush(ui);
            let _ = ui.hide();
        });
        super::closed("notes");
    });
    ui.on_query_changed(|| {
        with(|n, ui| {
            n.hits = None;
            n.show(ui);
            if !ui.get_query().trim().is_empty() {
                n.look.start(TimerMode::SingleShot, Duration::from_millis(180), || {
                    with(|_, ui| {
                        call(vec!["search".into(), ui.get_query().trim().into()], |n, ui, out| {
                            n.hits = Some(serde_json::from_value(out).unwrap_or_default());
                            n.show(ui);
                        })
                    });
                });
            }
        });
    });
    ui.on_body_key(|t, ctrl, shift| with(|n, ui| n.key(ui, &t, ctrl, shift)).unwrap_or(false));
    ui.on_body_edited(|| {
        with(|n, ui| n.edited(ui));
    });
    ui.on_body_moved(|| {
        with(|n, ui| n.moved(ui));
    });
    ui.on_body_blur(|| {
        with(|n, ui| {
            n.ed.pending.clear();
            n.slash = None;
            n.show_slash(ui);
            n.show_mode(ui);
        });
    });

    call(vec!["root".into()], |n, ui, out| {
        n.dir = PathBuf::from(out.as_str().unwrap_or_default());
        n.dir_stamp = mtime(&n.dir);
        let last = n.saved.last.clone();
        n.open(ui, &last, true);
        n.refresh(ui);
        n.poll.start(TimerMode::Repeated, Duration::from_secs(1), || {
            if with(|n, ui| n.tick(ui)).is_none() {
                // Fenêtre fermée : plus rien à surveiller.
                N.with(|s| s.try_borrow().map(|s| s.as_ref().map(|n| n.poll.stop())).ok());
            }
        });
    });
    ui
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_and_blocks() {
        assert_eq!(split_front("---\ncreated: x\n---\n\nHello"), 20);
        assert_eq!(split_front("---\n---\n"), 0);
        assert_eq!(split_front("Hello"), 0);
        assert_eq!(strip_block("## Title"), "Title");
        assert_eq!(strip_block("- [x] done"), "done");
        assert_eq!(strip_block("12. item"), "item");
        assert_eq!(strip_block("plain"), "plain");
    }
}
