//! L'heure de la barre, et la date du centre de contrôle.
use std::cell::RefCell;

use crate::clock::morph;
use crate::shell::{each, model, with};


/// L'heure locale : (année, mois 1-12, jour, jour de semaine 0=dimanche, heure, minute, seconde).
pub fn local() -> (i32, u32, u32, u32, u32, u32, u32) {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        (tm.tm_year + 1900, tm.tm_mon as u32 + 1, tm.tm_mday as u32, tm.tm_wday as u32, tm.tm_hour as u32, tm.tm_min as u32, tm.tm_sec as u32)
    }
}

pub const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
pub const LONG_DAYS: [&str; 7] = ["SUNDAY", "MONDAY", "TUESDAY", "WEDNESDAY", "THURSDAY", "FRIDAY", "SATURDAY"];
pub const MONTHS: [&str; 12] = ["JANUARY", "FEBRUARY", "MARCH", "APRIL", "MAY", "JUNE", "JULY", "AUGUST", "SEPTEMBER", "OCTOBER", "NOVEMBER", "DECEMBER"];

thread_local! {
    static TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

pub fn start() {
    tick();
}

fn tick() {
    let (_, mo, d, wd, h, mi, s) = local();
    let digits = [h / 10, h % 10, mi / 10, mi % 10];
    with(|sh| {
        for (i, n) in digits.iter().enumerate() {
            sh.digits[i] = morph(&sh.digits[i], *n as usize);
        }
    });
    let date = format!("{} {:02} {}", DAYS[wd as usize], d, MONTHS[mo as usize - 1]);
    let long = format!("{} {:02} {}", LONG_DAYS[wd as usize], d, MONTHS[mo as usize - 1]);
    with(|sh| { sh.date = date; sh.long_date = long; });
    push();
    crate::svc::agenda::push();
    // Le prochain changement de minute.
    let t = slint::Timer::default();
    t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis((60 - s as u64) * 1000 + 20), tick);
    TIMER.with(|c| *c.borrow_mut() = Some(t));
}

pub fn push() {
    let (d, date, long) = with(|s| (s.digits.clone(), s.date.clone(), s.long_date.clone()));
    each(|u| {
        u.set_d0(model(d[0].clone()));
        u.set_d1(model(d[1].clone()));
        u.set_d2(model(d[2].clone()));
        u.set_d3(model(d[3].clone()));
        u.set_date(date.as_str().into());
        u.set_long_date(long.as_str().into());
    });
}

