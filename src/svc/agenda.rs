//! Les prochains événements d'aujourd'hui et de demain, recopiés du téléphone (dot-drop).
use serde_json::Value;

use crate::shell::{each, model};
use crate::svc::time::{DAYS, local};
use crate::Event;

pub fn start() {
    push();
}

pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

/// (année, mois, jour) d'un numéro de jour depuis le 1970-01-01.
pub(crate) fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

pub(crate) fn ymd(days: i64) -> String {
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}")
}

pub(crate) fn hhmm(ms: i64) -> String {
    let t = ms / 1000;
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&(t as libc::time_t), &mut tm);
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
}

/// La copie du téléphone ; DOT_AGENDA pour tester sur un fichier jetable.
pub(crate) fn path() -> std::path::PathBuf {
    std::env::var_os("DOT_AGENDA").map(Into::into).unwrap_or_else(|| {
        std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share/dot-drop/agenda.json")
    })
}

pub fn push() {
    let events: Vec<Value> = std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let (y, mo, d, wd, _, _, _) = local();
    let today_n = days_from_civil(y as i64, mo as i64, d as i64);
    let (today, tomorrow) = (ymd(today_n), ymd(today_n + 1));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    let end_ms = now + 2 * 86_400_000; // large : on borne surtout par les dates
    let mut next: Vec<&Value> = events.iter().filter(|e| {
        if e["allDay"].as_bool().unwrap_or(false) {
            e["last"].as_str().unwrap_or("") >= today.as_str() && e["first"].as_str().unwrap_or("") <= tomorrow.as_str()
        } else {
            e["end"].as_i64().unwrap_or(0) > now && e["begin"].as_i64().unwrap_or(0) < end_ms && e["first"].as_str().unwrap_or("") <= tomorrow.as_str()
        }
    }).collect();
    next.sort_by(|a, b| a["first"].as_str().cmp(&b["first"].as_str())
        .then(b["allDay"].as_bool().cmp(&a["allDay"].as_bool()))
        .then(a["begin"].as_i64().cmp(&b["begin"].as_i64())));
    next.truncate(4);
    let rows: Vec<Event> = next.iter().map(|e| {
        let all = e["allDay"].as_bool().unwrap_or(false);
        let first = e["first"].as_str().unwrap_or("");
        let day = if first > today.as_str() { format!("{} ", DAYS[((wd + 1) % 7) as usize]) } else { String::new() };
        let when = day + &if all { "ALL DAY".into() } else { hhmm(e["begin"].as_i64().unwrap_or(0)) };
        let color = e["color"].as_str().and_then(|c| u32::from_str_radix(c.trim_start_matches('#'), 16).ok());
        Event {
            when: when.into(),
            title: e["title"].as_str().unwrap_or("").into(),
            place: e["place"].as_str().unwrap_or("").split(['\n', ',']).next().unwrap_or("").to_uppercase().into(),
            has_color: color.is_some(),
            color: slint::Color::from_argb_encoded(0xff00_0000 | color.unwrap_or(0)),
            current: !all && e["begin"].as_i64().unwrap_or(i64::MAX) <= now,
        }
    }).collect();
    each(|u| u.set_agenda(model(rows.clone())));
}

/// Les événements d'un jour (`offset` jours après aujourd'hui) et son nom : « TODAY », « TOMORROW », « SAT 12 DEC ».
pub fn day(offset: i64) -> (String, Vec<Event>) {
    let path = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share/dot-drop/agenda.json");
    let events: Vec<Value> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let (y, mo, d, _, _, _, _) = local();
    let n = days_from_civil(y as i64, mo as i64, d as i64) + offset;
    let date = ymd(n);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    let mut list: Vec<&Value> = events.iter().filter(|e| {
        let (f, l) = (e["first"].as_str().unwrap_or(""), e["last"].as_str().unwrap_or(""));
        f <= date.as_str() && date.as_str() <= if l.is_empty() { f } else { l }
    }).collect();
    list.sort_by(|a, b| b["allDay"].as_bool().cmp(&a["allDay"].as_bool()).then(a["begin"].as_i64().cmp(&b["begin"].as_i64())));
    let rows = list.iter().map(|e| {
        let all = e["allDay"].as_bool().unwrap_or(false);
        let color = e["color"].as_str().and_then(|c| u32::from_str_radix(c.trim_start_matches('#'), 16).ok());
        let (b, en) = (e["begin"].as_i64().unwrap_or(0), e["end"].as_i64().unwrap_or(0));
        Event {
            when: if all { "ALL DAY".into() } else { format!("{}–{}", hhmm(b), hhmm(en)).into() },
            title: e["title"].as_str().unwrap_or("").into(),
            place: e["place"].as_str().unwrap_or("").split(['\n', ',']).next().unwrap_or("").to_uppercase().into(),
            has_color: color.is_some(),
            color: slint::Color::from_argb_encoded(0xff00_0000 | color.unwrap_or(0)),
            current: !all && b <= now && now < en,
        }
    }).collect();
    let wd = (n + 4).rem_euclid(7) as usize; // le 1er janvier 1970 était un jeudi
    let (_, m, dd) = { let s = ymd(n); (0, s[5..7].parse::<usize>().unwrap_or(1), s[8..10].to_string()) };
    let months = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];
    let label = match offset {
        0 => "TODAY".to_string(),
        1 => "TOMORROW".to_string(),
        -1 => "YESTERDAY".to_string(),
        _ => format!("{} {} {}", DAYS[wd], dd, months[m - 1]),
    };
    (label, rows)
}

#[cfg(test)]
mod tests {
    #[test]
    fn dates() {
        let n = super::days_from_civil(2026, 12, 31);
        assert_eq!(super::ymd(n), "2026-12-31");
        assert_eq!(super::ymd(n + 1), "2027-01-01");
    }
}
