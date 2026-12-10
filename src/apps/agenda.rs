//! L'agenda : la copie de l'agenda du téléphone (dot-drop écrit agenda.json), en lecture seule :
//! rien ne repart vers le téléphone. Le mois d'abord, le jour choisi à côté.
use std::cell::RefCell;
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};

use crate::svc::agenda::{civil, days_from_civil, hhmm, path};
use crate::svc::time::{LONG_DAYS, MONTHS, local};
use crate::{AgCell, AgDot, AgEvent, AgendaWindow};

#[derive(Deserialize, Default)]
#[serde(default)]
struct Ev {
    title: String,
    place: String,
    #[serde(rename = "allDay")]
    all_day: bool,
    first: String,
    last: String,
    begin: i64,
    end: i64,
    color: String,
}

/// "2026-12-10" → numéro de jour depuis 1970.
fn day_n(s: &str) -> Option<i64> {
    let mut p = s.splitn(3, '-').map(|x| x.parse::<i64>().ok());
    Some(days_from_civil(p.next()??, p.next()??, p.next()??))
}

/// Lundi = 0 (le 1970-01-01 était un jeudi).
fn weekday(n: i64) -> i64 {
    (n + 3).rem_euclid(7)
}

fn month_len(y: i64, m: i64) -> i64 {
    days_from_civil(y + m / 12, m % 12 + 1, 1) - days_from_civil(y, m, 1)
}

/// La grille du mois du jour `n` : le lundi de la première semaine, et le nombre de semaines.
fn grid(n: i64) -> (i64, i64) {
    let (y, m, _) = civil(n);
    let first = days_from_civil(y, m, 1);
    let start = first - weekday(first);
    (start, (first + month_len(y, m) - 1 - start) / 7 + 1)
}

/// Le même jour `k` mois plus loin, ramené au dernier jour si le mois est plus court.
fn add_months(n: i64, k: i64) -> i64 {
    let (y, m, d) = civil(n);
    let t = y * 12 + m - 1 + k;
    let (y, m) = (t.div_euclid(12), t.rem_euclid(12) + 1);
    days_from_civil(y, m, d.min(month_len(y, m)))
}

/// Les événements du jour `n` (ceux sur plusieurs jours aussi), la journée entière d'abord.
fn on(events: &[Ev], n: i64) -> Vec<&Ev> {
    let mut v: Vec<&Ev> = events
        .iter()
        .filter(|e| {
            let Some(a) = day_n(&e.first) else { return false };
            a <= n && n <= day_n(&e.last).unwrap_or(a)
        })
        .collect();
    v.sort_by_key(|e| (!e.all_day, e.begin));
    v
}

fn color(e: &Ev) -> Option<slint::Color> {
    let c = u32::from_str_radix(e.color.strip_prefix('#')?, 16).ok()?;
    Some(slint::Color::from_argb_encoded(0xff00_0000 | c))
}

struct St {
    ui: Weak<AgendaWindow>,
    events: Vec<Ev>,
    day: i64,
    today: i64,
    stamp: Option<SystemTime>,
    poll: Timer,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

fn today() -> i64 {
    let (y, m, d, ..) = local();
    days_from_civil(y as i64, m as i64, d as i64)
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn load(s: &mut St) {
    let p = path();
    s.stamp = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
    s.events = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
}

fn show(s: &St, ui: &AgendaWindow) {
    let (y, m, d) = civil(s.day);
    let (start, rows) = grid(s.day);
    let now = now_ms();
    let cells: Vec<AgCell> = (start..start + rows * 7)
        .map(|n| {
            let (_, cm, cd) = civil(n);
            let dots: Vec<AgDot> = on(&s.events, n)
                .into_iter()
                .map(|e| AgDot {
                    title: e.title.as_str().into(),
                    color: color(e).unwrap_or_default(),
                    has_color: color(e).is_some(),
                    past: n < s.today || cm != m,
                })
                .collect();
            AgCell { n: cd as i32, inside: cm == m, today: n == s.today, sel: n == s.day, dots: ModelRc::new(VecModel::from(dots)) }
        })
        .collect();
    let events: Vec<AgEvent> = on(&s.events, s.day)
        .into_iter()
        .map(|e| {
            // Sur plusieurs jours : « ··· » pour le bout qui n'est pas ce jour-là.
            let multi = e.first != e.last;
            let when = if e.all_day {
                "ALL DAY".to_string()
            } else {
                let a = if multi && day_n(&e.first) != Some(s.day) { "···".into() } else { hhmm(e.begin) };
                let b = if multi && day_n(&e.last) != Some(s.day) { "···".into() } else { hhmm(e.end) };
                format!("{a} – {b}")
            };
            AgEvent {
                title: e.title.as_str().into(),
                when: when.into(),
                place: e.place.lines().next().unwrap_or("").into(),
                color: color(e).unwrap_or_default(),
                has_color: color(e).is_some(),
                past: if e.all_day { day_n(&e.last).or(day_n(&e.first)).unwrap_or(0) < s.today } else { e.end <= now },
            }
        })
        .collect();
    let caption = match s.stamp {
        Some(t) => {
            let ms = t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
            let ago = (s.today - days_from_civil(1970, 1, 1 + ms.div_euclid(86_400_000))).max(0);
            let when = if ago == 0 { hhmm(ms) } else { format!("{ago}D AGO") };
            format!("READ-ONLY · FROM THE PHONE {when}")
        }
        None => "NO COPY FROM THE PHONE YET".into(),
    };
    ui.set_day_text(format!("{d:02}").into());
    let wd = LONG_DAYS[((s.day + 4).rem_euclid(7)) as usize];
    ui.set_weekday((wd[..1].to_string() + &wd[1..].to_lowercase()).into());
    ui.set_month_year(format!("{} {y}", MONTHS[m as usize - 1]).into());
    ui.set_is_today(s.day == s.today);
    ui.set_rows(rows as i32);
    ui.set_cells(ModelRc::new(VecModel::from(cells)));
    ui.set_events(ModelRc::new(VecModel::from(events)));
    ui.set_caption(caption.into());
}

/// Change le jour choisi, puis redessine.
fn move_to(f: impl FnOnce(&St) -> i64) {
    ST.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            s.day = f(s);
            if let Some(ui) = s.ui.upgrade() {
                show(s, &ui);
            }
        }
    });
}

pub fn open() -> AgendaWindow {
    let ui = super::toplevel("agenda", (760, 520), || AgendaWindow::new().unwrap());
    let t = today();
    let mut s = St { ui: ui.as_weak(), events: vec![], day: t, today: t, stamp: None, poll: Timer::default() };
    load(&mut s);
    show(&s, &ui);
    // Le téléphone renvoie sa copie quand il veut : on regarde la date du fichier, et minuit.
    s.poll.start(TimerMode::Repeated, Duration::from_secs(3), || {
        ST.with(|s| {
            let mut b = s.borrow_mut();
            let Some(s) = b.as_mut() else { return };
            let Some(ui) = s.ui.upgrade() else { return s.poll.stop() };
            let stamp = std::fs::metadata(path()).and_then(|m| m.modified()).ok();
            let t = today();
            if stamp != s.stamp || t != s.today {
                if t != s.today && s.day == s.today {
                    s.day = t;
                }
                s.today = t;
                load(s);
                show(s, &ui);
            }
        });
    });
    ST.with(|c| *c.borrow_mut() = Some(s));

    ui.on_go(|k| move_to(|s| s.day + k as i64));
    ui.on_month(|k| move_to(|s| add_months(s.day, k as i64)));
    ui.on_today(|| move_to(|s| s.today));
    ui.on_pick(|i| move_to(|s| grid(s.day).0 + i as i64));
    ui.on_quit(|| {
        // Pas depuis le rappel lui-même : la fenêtre serait détruite sous nos pieds.
        Timer::single_shot(Duration::ZERO, || {
            if let Some(ui) = ST.with(|s| s.borrow().as_ref().and_then(|s| s.ui.upgrade())) {
                let _ = ui.hide();
            }
            super::closed("agenda");
        });
    });
    ui
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(first: &str, last: &str, all_day: bool, begin: i64) -> Ev {
        Ev { title: first.into(), first: first.into(), last: last.into(), all_day, begin, ..Default::default() }
    }

    #[test]
    fn month_grid_and_days() {
        let n = |y, m, d| days_from_civil(y, m, d);
        // Décembre 2026 : commence un mardi → grille du lundi 30 novembre, 5 semaines.
        assert_eq!(grid(n(2026, 12, 10)), (n(2026, 11, 30), 5));
        // Février 2027 commence un lundi, 4 semaines pile ; mars 2026 en déborde sur 6.
        assert_eq!(grid(n(2027, 2, 14)), (n(2027, 2, 1), 4));
        assert_eq!(grid(n(2026, 3, 1)), (n(2026, 2, 23), 6));
        assert_eq!(weekday(n(2026, 12, 10)), 3); // jeudi
        assert_eq!(add_months(n(2027, 1, 31), 1), n(2027, 2, 28));
        assert_eq!(add_months(n(2026, 12, 10), 1), n(2027, 1, 10));
        assert_eq!(add_months(n(2026, 1, 10), -1), n(2025, 12, 10));

        let evs = vec![ev("2026-12-12", "2026-12-13", true, 0), ev("2026-12-13", "2026-12-13", false, 5), ev("2026-12-13", "", true, 9)];
        let titles = |d| on(&evs, d).iter().map(|e| e.begin).collect::<Vec<_>>();
        assert_eq!(titles(n(2026, 12, 12)), [0]);
        assert_eq!(titles(n(2026, 12, 13)), [0, 9, 5]); // la journée entière d'abord
        assert!(titles(n(2026, 12, 14)).is_empty());
    }
}
