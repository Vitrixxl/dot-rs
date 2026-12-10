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
            let recent: Vec<String> = recent.into_iter().take(6).map(|r| r.1).collect();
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
    clips();
}

/// Les quatre derniers éléments du presse-papiers.
fn clips() {
    background(|| crate::svc::output(&["cliphist", "list"]).unwrap_or_default(), |text| {
        let clips: Vec<crate::Clip> = text.lines().filter_map(|l| {
            let (id, body) = l.split_once('\t')?;
            let img = body.strip_prefix("[[ binary data ").and_then(|b| b.strip_suffix(" ]]"));
            Some(crate::Clip { id: id.into(), text: img.unwrap_or(body).split_whitespace().collect::<Vec<_>>().join(" ").into(), image: img.is_some() })
        }).take(4).collect();
        each(|u| u.set_home_clips(crate::shell::model(clips.clone())));
    });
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
    // L'identifiant vient de cliphist : des chiffres seulement, il passe dans une ligne de commande.
    ui.on_home_clip(|id| {
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
            crate::svc::sh(&format!("cliphist decode {id} | wl-copy"));
        }
    });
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
