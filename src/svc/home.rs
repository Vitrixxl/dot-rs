//! Ce que montre l'accueil : processeur, mémoire, la dernière note, le dernier téléchargement.
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::shell::each;
use crate::svc::background;

thread_local! {
    static TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
    static LAST: RefCell<(u64, u64)> = const { RefCell::new((0, 0)) }; // occupé, total (jiffies)
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
}

/// Le fichier le plus récent d'un dossier (sans fichiers cachés), et son âge.
fn newest(dir: &Path, ext: Option<&str>) -> Option<(PathBuf, SystemTime)> {
    std::fs::read_dir(dir).ok()?.flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter(|e| ext.is_none_or(|x| e.path().extension().is_some_and(|y| y == x)))
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .max_by_key(|x| x.1)
}

fn ago(t: SystemTime) -> String {
    let s = SystemTime::now().duration_since(t).map(|d| d.as_secs()).unwrap_or(0);
    match s {
        0..60 => "JUST NOW".into(),
        60..3600 => format!("{} MIN AGO", s / 60),
        3600..86400 => format!("{} H AGO", s / 3600),
        _ => format!("{} D AGO", s / 86400),
    }
}

/// La dernière note et le dernier téléchargement : relus à chaque apparition de l'accueil.
pub fn refresh() {
    background(
        || {
            let notes = std::env::var("DOT_NOTES").map(PathBuf::from).unwrap_or(home().join("Documents/Notes"));
            let note = newest(&notes, Some("md")).map(|(p, _)| {
                let title = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let text = std::fs::read_to_string(&p).unwrap_or_default();
                // Sans l'en-tête --- … ---, les premières lignes non vides.
                let body = text.strip_prefix("---\n").and_then(|t| t.split_once("\n---\n").map(|x| x.1)).unwrap_or(&text);
                let lines: Vec<&str> = body.lines().map(str::trim).filter(|l| !l.is_empty()).take(4).collect();
                (title, lines.join("\n"))
            }).unwrap_or_default();
            let mut recent: Vec<(SystemTime, String)> = std::fs::read_dir(&notes).into_iter().flatten().flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
                .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path().file_stem()?.to_string_lossy().into_owned())))
                .collect();
            recent.sort_by(|a, b| b.0.cmp(&a.0));
            let recent: Vec<String> = recent.into_iter().take(14).map(|r| r.1).collect();
            let dl = newest(&home().join("Downloads"), None)
                .map(|(p, t)| (p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(), ago(t)))
                .unwrap_or_default();
            (note, dl, recent)
        },
        |((title, text), (name, when), recent)| each(|u| {
            u.set_recent_notes(crate::shell::model(recent.iter().map(|r| r.as_str().into()).collect()));
            u.set_note_title(title.as_str().into());
            u.set_note_text(text.as_str().into());
            u.set_download(name.as_str().into());
            u.set_download_when(when.as_str().into());
        }),
    );
    sample();
    push_day();
    crate::svc::launcher::home_apps();
}

thread_local! {
    static TIMER_END: std::cell::Cell<Option<(std::time::Instant, u64)>> = const { std::cell::Cell::new(None) }; // fin, durée (s)
    static TICKER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

fn timer_push() {
    let (on, left, p) = match TIMER_END.with(|t| t.get()) {
        Some((end, total)) => {
            let left = end.saturating_duration_since(std::time::Instant::now()).as_secs();
            (true, format!("{}:{:02}", left / 60, left % 60), 1.0 - left as f32 / total as f32)
        }
        None => (false, String::new(), 0.0),
    };
    each(|u| {
        u.set_timer_on(on);
        u.set_timer_left(left.as_str().into());
        u.set_timer_p(p);
    });
}

/// Le minuteur : `minutes` = 0 l'arrête. À la fin, une notification et une sonnerie.
pub fn timer(minutes: i32) {
    TICKER.with(|t| *t.borrow_mut() = None);
    if minutes <= 0 {
        TIMER_END.with(|t| t.set(None));
        return timer_push();
    }
    let total = minutes as u64 * 60;
    TIMER_END.with(|t| t.set(Some((std::time::Instant::now() + std::time::Duration::from_secs(total), total))));
    timer_push();
    let tick = slint::Timer::default();
    tick.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), move || {
        let done = TIMER_END.with(|t| t.get()).is_none_or(|(end, _)| std::time::Instant::now() >= end);
        if done {
            TIMER_END.with(|t| t.set(None));
            crate::svc::spawn(&["notify-send", "-a", "Timer", "-i", "alarm", "Time's up", &format!("{minutes} min timer finished")]);
            crate::svc::spawn(&["pw-play", "/usr/share/sounds/freedesktop/stereo/alarm-clock-elapsed.oga"]);
            TICKER.with(|t| *t.borrow_mut() = None);
        }
        timer_push();
    });
    TICKER.with(|t| *t.borrow_mut() = Some(tick));
}

fn sample() {
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let cpu: Vec<u64> = stat.lines().next().unwrap_or("").split_whitespace().skip(1).filter_map(|v| v.parse().ok()).collect();
    let total: u64 = cpu.iter().sum();
    let idle = cpu.get(3).copied().unwrap_or(0) + cpu.get(4).copied().unwrap_or(0);
    let busy = total - idle;
    let (pb, pt) = LAST.with(|l| l.replace((busy, total)));
    let usage = if total > pt { (busy - pb) as f32 / (total - pt) as f32 } else { 0.0 };
    let mi = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let kb = |k: &str| mi.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    let mem = if kb("MemTotal:") > 0.0 { (1.0 - kb("MemAvailable:") / kb("MemTotal:")) as f32 } else { 0.0 };
    each(|u| { u.set_cpu(usage.clamp(0.0, 1.0)); u.set_mem(mem); });
}

/// Processeur et mémoire toutes les 2 s, seulement tant qu'un accueil est visible.
pub fn sampling(on: bool) {
    TIMER.with(|t| {
        let mut t = t.borrow_mut();
        if on && t.is_none() {
            let timer = slint::Timer::default();
            timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(2), sample);
            *t = Some(timer);
        } else if !on {
            *t = None;
        }
    });
}

thread_local! {
    static DAY: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

fn notes_dir() -> PathBuf {
    std::env::var("DOT_NOTES").map(PathBuf::from).unwrap_or(home().join("Documents/Notes"))
}

/// Le jour montré par l'agenda de l'accueil.
fn push_day() {
    let (label, rows) = crate::svc::agenda::day(DAY.with(|d| d.get()));
    each(|u| {
        u.set_home_day_label(label.as_str().into());
        u.set_home_events(crate::shell::model(rows.clone()));
    });
}

pub fn wire(ui: &crate::Ui) {
    ui.on_home_timer(timer);
    ui.on_home_shot(|mode| crate::shot::take(&mode, false));
    ui.on_home_profile(|p| crate::svc::power::set_profile(&p));
    ui.on_home_bt_scan(crate::svc::home_discover);
    ui.on_home_day_shift(|d| {
        DAY.with(|c| c.set((c.get() + d as i64).clamp(-30, 365)));
        push_day();
    });
    // Une note écrite depuis l'accueil : son titre, ce qu'on a tapé (40 caractères au plus).
    ui.on_home_note_add(|text| {
        let text = text.trim().to_string();
        background(
            move || {
                let dir = notes_dir();
                let _ = std::fs::create_dir_all(&dir);
                let base: String = text.chars().filter(|c| !"/\\\n".contains(*c)).take(40).collect::<String>().trim().trim_start_matches('.').to_string();
                let base = if base.is_empty() { "Untitled".to_string() } else { base };
                let mut name = base.clone();
                let mut n = 1;
                while dir.join(format!("{name}.md")).exists() {
                    n += 1;
                    name = format!("{base} {n}");
                }
                let (y, mo, d, ..) = crate::svc::time::local();
                std::fs::write(dir.join(format!("{name}.md")), format!("---\ncreated: {y}-{mo:02}-{d:02}\n---\n\n{text}\n")).ok()
            },
            |_| refresh(),
        );
    });
    ui.on_home_note_open(|title| {
        // Notes rouvre sa dernière page : on la désigne avant de l'ouvrir.
        let state = crate::shell::state_dir().join("notes.json");
        let mut v: serde_json::Value = std::fs::read(&state).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(serde_json::json!({ "vim": true }));
        v["last"] = serde_json::Value::String(title.to_string());
        let _ = std::fs::write(&state, serde_json::to_vec(&v).unwrap_or_default());
        crate::apps::open("notes");
    });
}

// ── La grille : quelles cartes, où, de quelle taille ─────────────────────────

/// Une sorte de widget : nom, étiquette, icône, taille minimale, puis sa place par défaut (x, y, l, h)
/// dans un bloc de 9 × 4 centré.
pub const KINDS: &[(&str, &str, &str, (i32, i32), (i32, i32, i32, i32))] = &[
    ("clock", "CLOCK", "schedule", (2, 1), (0, 0, 2, 1)),
    ("battery", "BATTERY", "battery_full", (1, 1), (2, 0, 1, 1)),
    ("system", "SYSTEM", "memory", (1, 1), (3, 0, 1, 1)),
    ("wifi", "WI-FI", "wifi", (2, 2), (4, 0, 2, 2)),
    ("capture", "CAPTURE", "crop", (1, 1), (6, 0, 1, 1)),
    ("quick", "QUICK", "toggle_on", (2, 1), (0, 1, 2, 1)),
    ("music", "MUSIC", "music_note", (2, 1), (2, 1, 2, 1)),
    ("session", "SESSION", "power_settings_new", (1, 1), (6, 1, 1, 1)),
    ("agenda", "AGENDA", "event", (2, 1), (0, 2, 2, 2)),
    ("notes", "NOTES", "edit_note", (2, 1), (2, 2, 2, 2)),
    ("bluetooth", "BLUETOOTH", "bluetooth", (2, 2), (4, 2, 2, 2)),
    ("sound", "SOUND", "volume_up", (1, 2), (6, 2, 1, 2)),
    ("apps", "APPS", "apps", (1, 1), (7, 0, 2, 4)),
];

/// Une carte dans la grille (en cases) ; `on` : posée.
#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Slot {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub on: bool,
}

thread_local! {
    static LAYOUT: RefCell<Vec<Slot>> = const { RefCell::new(Vec::new()) }; // une par sorte, dans l'ordre de KINDS
    static GRID: std::cell::Cell<(i32, i32)> = const { std::cell::Cell::new((0, 0)) }; // le plus grand écran
    static ITEMS: std::rc::Rc<slint::VecModel<crate::HomeItem>> = Default::default(); // le même modèle pour tous les écrans
}

fn layout_file() -> PathBuf {
    crate::shell::state_dir().join("home.json")
}

/// La disposition de départ, centrée ; ce qui ne tient pas dans la grille n'est pas posé.
fn default_layout(cols: i32, rows: i32) -> Vec<Slot> {
    let (dx, dy) = (((cols - 9) / 2).max(0), ((rows - 4) / 2).max(0));
    KINDS.iter().map(|k| {
        let (x, y, w, h) = k.4;
        Slot { x: x + dx, y: y + dy, w, h, on: x + dx + w <= cols && y + dy + h <= rows }
    }).collect()
}

fn overlaps(a: &Slot, x: i32, y: i32, w: i32, h: i32) -> bool {
    a.on && x < a.x + a.w && a.x < x + w && y < a.y + a.h && a.y < y + h
}

/// La carte `i` tient-elle là, sans en chevaucher une autre ? (Le bord de l'écran, c'est Slint qui le sait.)
fn fits(layout: &[Slot], i: usize, x: i32, y: i32, w: i32, h: i32) -> bool {
    x >= 0 && y >= 0 && w >= 1 && h >= 1 && layout.iter().enumerate().all(|(j, s)| j == i || !overlaps(s, x, y, w, h))
}

/// La première place libre pour une carte de cette taille, rangée par rangée.
fn free_spot(layout: &[Slot], i: usize, w: i32, h: i32, (cols, rows): (i32, i32)) -> Option<(i32, i32)> {
    (0..=rows - h).flat_map(|y| (0..=cols - w).map(move |x| (x, y))).find(|&(x, y)| fits(layout, i, x, y, w, h))
}

/// Envoie la disposition aux écrans et au fond, et l'enregistre.
fn push_layout(save: bool) {
    let layout = LAYOUT.with(|l| l.borrow().clone());
    ITEMS.with(|m| {
        use slint::Model;
        for (i, (s, k)) in layout.iter().zip(KINDS).enumerate() {
            let item = crate::HomeItem { kind: k.0.into(), x: s.x, y: s.y, w: s.w, h: s.h, min_w: k.3.0, min_h: k.3.1, on: s.on };
            if i >= m.row_count() {
                m.push(item);
            } else if m.row_data(i).as_ref() != Some(&item) {
                m.set_row_data(i, item); // en place : la carte glisse au lieu de renaître
            }
        }
    });
    let palette: Vec<crate::Node> = layout.iter().zip(KINDS).enumerate().filter(|(_, (s, _))| !s.on)
        .map(|(i, (_, k))| crate::Node { id: i as i32, label: k.1.into(), icon: k.2.into(), current: false }).collect();
    each(|u| u.set_home_palette(crate::shell::model(palette.clone())));
    crate::wallpaper::layout(layout.iter().map(|s| (s.x, s.y, s.w, s.h, s.on)).collect());
    if save {
        let map: serde_json::Map<String, serde_json::Value> =
            layout.iter().zip(KINDS).map(|(s, k)| (k.0.to_string(), serde_json::to_value(s).unwrap_or_default())).collect();
        let _ = std::fs::write(layout_file(), serde_json::to_vec_pretty(&map).unwrap_or_default());
    }
}

/// Un écran annonce sa grille : au premier, on charge la disposition (ou celle de départ).
fn grid(cols: i32, rows: i32) {
    if cols < 1 || rows < 1 {
        return;
    }
    let g = GRID.with(|g| g.get());
    GRID.with(|c| c.set((g.0.max(cols), g.1.max(rows))));
    if LAYOUT.with(|l| !l.borrow().is_empty()) || cols < 4 {
        return; // déjà chargée, ou fenêtre pas encore à sa taille
    }
    let saved: Option<serde_json::Map<String, serde_json::Value>> = std::fs::read(layout_file()).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let base = default_layout(cols, rows);
    let layout = match saved {
        // Une sorte ajoutée depuis l'enregistrement n'est pas posée : on la trouve dans la palette.
        Some(m) => KINDS.iter().zip(&base).map(|(k, d)| m.get(k.0).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or(Slot { on: false, ..*d })).collect(),
        None => base,
    };
    LAYOUT.with(|l| *l.borrow_mut() = layout);
    push_layout(false);
}

fn place(i: usize, x: i32, y: i32, w: i32, h: i32) {
    let ok = LAYOUT.with(|l| {
        let mut l = l.borrow_mut();
        let Some(k) = KINDS.get(i) else { return false };
        if i >= l.len() || w < k.3.0 || h < k.3.1 || !fits(&l, i, x, y, w, h) {
            return false;
        }
        l[i] = Slot { x, y, w, h, on: true };
        true
    });
    if ok {
        push_layout(true);
    }
}

fn toggle(i: usize, on: bool) {
    let ok = LAYOUT.with(|l| {
        let mut l = l.borrow_mut();
        let Some(s) = l.get(i).copied() else { return false };
        if !on {
            l[i].on = false;
            return true;
        }
        // À sa taille d'avant si elle tient encore quelque part, sinon à sa taille minimale.
        let grid = GRID.with(|g| g.get());
        let min = KINDS[i].3;
        let spot = free_spot(&l, i, s.w, s.h, grid).map(|p| (p, (s.w, s.h))).or_else(|| free_spot(&l, i, min.0, min.1, grid).map(|p| (p, min)));
        let Some(((x, y), (w, h))) = spot else { return false };
        l[i] = Slot { x, y, w, h, on: true };
        true
    });
    if ok {
        push_layout(true);
    }
}

fn reset() {
    let (cols, rows) = GRID.with(|g| g.get());
    LAYOUT.with(|l| *l.borrow_mut() = default_layout(cols, rows));
    push_layout(true);
}

/// Le widget Applis montre `cols` × `rows` icônes entières ; on s'en souvient.
fn apps_grid(cols: i32, rows: i32) {
    let g = (cols.clamp(2, 16), rows.clamp(1, 10));
    crate::shell::with(|s| s.settings.apps_grid = g);
    crate::shell::save_settings();
    each(|u| { u.set_home_apps_cols(g.0); u.set_home_apps_rows(g.1); });
}

/// Banc d'essai et scripts : `dot ipc call home place clock 0 0 2 1`, `home add apps`, `home remove apps`, `home reset`.
pub fn command(args: &[&str]) -> bool {
    let index = |k: &str| KINDS.iter().position(|x| x.0 == k);
    let n = |s: &str| s.parse::<i32>().unwrap_or(-1);
    match args {
        ["place", k, x, y, w, h] => index(k).map(|i| place(i, n(x), n(y), n(w), n(h))).is_some(),
        ["add", k] => index(k).map(|i| toggle(i, true)).is_some(),
        ["remove", k] => index(k).map(|i| toggle(i, false)).is_some(),
        ["reset"] => { reset(); true }
        ["apps", c, r] => { apps_grid(n(c), n(r)); true } // `home apps 9 4`
        ["edit", on] => { each(|u| u.set_home_edit(*on == "true")); true }
        _ => false,
    }
}

pub fn wire_grid(ui: &crate::Ui) {
    ui.set_home_items(ITEMS.with(|m| m.clone()).into());
    ui.on_home_grid(grid);
    ui.on_home_fits(|i, x, y, w, h| LAYOUT.with(|l| fits(&l.borrow(), i as usize, x, y, w, h)));
    ui.on_home_place(|i, x, y, w, h| place(i as usize, x, y, w, h));
    ui.on_home_toggle(|i, on| toggle(i as usize, on));
    ui.on_home_reset(reset);
    ui.on_home_launch(crate::svc::launcher::home_launch);
    ui.on_home_apps_grid(apps_grid);
    let g = crate::shell::with(|s| s.settings.apps_grid);
    if g.0 > 0 { ui.set_home_apps_cols(g.0); ui.set_home_apps_rows(g.1); } // sinon ceux de l'interface, 9 × 4
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grid_places_without_overlap() {
        let l = default_layout(12, 7);
        assert!(l.iter().all(|s| s.on));
        // Aucune carte de départ n'en chevauche une autre.
        for (i, s) in l.iter().enumerate() {
            assert!(fits(&l, i, s.x, s.y, s.w, s.h), "{}", KINDS[i].0);
        }
        // Sur l'horloge : refusé ; une case libre : trouvée.
        assert!(!fits(&l, 1, l[0].x, l[0].y, 1, 1));
        let spot = free_spot(&l, 0, 2, 1, (12, 7)).unwrap();
        assert!(fits(&l, 0, spot.0, spot.1, 2, 1));
        // Écran étroit : les applis (colonnes 7-8) ne tiennent pas, le reste si.
        let small = default_layout(7, 4);
        assert!(!small[12].on && small[..12].iter().all(|s| s.on));
    }
}
