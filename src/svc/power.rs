//! Batterie, luminosité, ne pas déranger, lumière nocturne, mode d'alimentation, et l'OSD.
use std::cell::RefCell;

use crate::shell::{each, save_settings, with};
use crate::svc::{background, output, spawn};
use crate::Ui;

#[derive(Clone, Default)]
struct Power {
    laptop: bool,
    level: f32,
    on_battery: bool,
    brightness: f32,
    profile: String,
}

thread_local! {
    static P: RefCell<Power> = RefCell::new(Power { brightness: 0.5, profile: "balanced".into(), ..Default::default() });
    static TIMERS: RefCell<Vec<slint::Timer>> = const { RefCell::new(Vec::new()) };
    static NIGHT: RefCell<Option<std::process::Child>> = const { RefCell::new(None) };
    static OSD: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

fn battery() -> (bool, f32, bool) {
    let mut laptop = false;
    let (mut now, mut full) = (0.0, 0.0);
    let mut ac = false;
    if let Ok(d) = std::fs::read_dir("/sys/class/power_supply") {
        for e in d.flatten() {
            let p = e.path();
            let read = |f: &str| std::fs::read_to_string(p.join(f)).map(|s| s.trim().to_string()).unwrap_or_default();
            match read("type").as_str() {
                "Battery" if read("scope") != "Device" => {
                    laptop = true;
                    let (n, f) = (read("energy_now"), read("energy_full"));
                    let (n, f) = if n.is_empty() { (read("charge_now"), read("charge_full")) } else { (n, f) };
                    now += n.parse::<f64>().unwrap_or(0.0);
                    full += f.parse::<f64>().unwrap_or(0.0);
                }
                "Mains" if read("online") == "1" => ac = true,
                _ => {}
            }
        }
    }
    (laptop, if full > 0.0 { (now / full) as f32 } else { 0.0 }, laptop && !ac)
}

pub fn start() {
    let poll = || {
        background(|| (battery(), output(&["powerprofilesctl", "get"]).map(|s| s.trim().to_string())), |((laptop, level, on_battery), prof)| {
            P.with(|p| {
                let mut p = p.borrow_mut();
                p.laptop = laptop;
                p.level = level;
                p.on_battery = on_battery;
                if let Some(prof) = prof {
                    p.profile = prof;
                }
            });
            push();
        });
    };
    poll();
    let t = slint::Timer::default();
    t.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(20), poll);
    TIMERS.with(|ts| ts.borrow_mut().push(t));
    background(|| output(&["brightnessctl", "-m", "--class=backlight"]), |o| {
        if let Some(v) = o.and_then(|o| o.trim().split(',').nth(3).map(|s| s.trim_end_matches('%').parse::<f32>().unwrap_or(50.0) / 100.0)) {
            P.with(|p| p.borrow_mut().brightness = v);
            push();
        }
    });
    if with(|s| s.settings.night_light) {
        night(true);
    }
}

pub fn push() {
    let p = P.with(|p| p.borrow().clone());
    let (dnd, night) = with(|s| (s.settings.dnd, s.settings.night_light));
    each(|u| {
        u.set_laptop(p.laptop);
        u.set_battery(p.level);
        u.set_on_battery(p.on_battery);
        u.set_brightness(p.brightness);
        u.set_profile(p.profile.as_str().into());
        u.set_dnd(dnd);
        u.set_night(night);
    });
}

pub fn set_profile(name: &str) {
    spawn(&["powerprofilesctl", "set", name]);
    P.with(|p| p.borrow_mut().profile = name.to_string());
    push();
}

pub fn wire(ui: &Ui) {
    ui.on_set_brightness(set_brightness);
    ui.on_toggle_dnd(toggle_dnd);
    ui.on_toggle_night(|| {
        let on = with(|s| {
            s.settings.night_light = !s.settings.night_light;
            s.settings.night_light
        });
        save_settings();
        night(on);
        push();
    });
    ui.on_cycle_profile(|| {
        let has_perf = output(&["powerprofilesctl", "list"]).is_some_and(|l| l.contains("performance"));
        let order: &[&str] = if has_perf { &["power-saver", "balanced", "performance"] } else { &["power-saver", "balanced"] };
        let next = P.with(|p| {
            let i = order.iter().position(|o| *o == p.borrow().profile).unwrap_or(1);
            order[(i + 1) % order.len()].to_string()
        });
        set_profile(&next);
    });
    ui.on_power(|a| {
        match a.as_str() {
            "lock" => crate::lock::lock(),
            "sleep" => spawn(&["systemctl", "suspend"]),
            "logout" => crate::hypr::dispatch("hl.dsp.exit()"),
            "restart" => spawn(&["systemctl", "reboot"]),
            "shutdown" => spawn(&["systemctl", "poweroff"]),
            _ => {}
        }
    });
}

/// La lumière nocturne vit tant que hyprsunset tourne.
fn night(on: bool) {
    NIGHT.with(|n| {
        let mut n = n.borrow_mut();
        if let Some(mut c) = n.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if on {
            *n = crate::svc::tied(&mut std::process::Command::new("hyprsunset")).args(["-t", "4200"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().ok();
        }
    });
}

pub fn toggle_dnd() {
    with(|s| s.settings.dnd = !s.settings.dnd);
    save_settings();
    push();
}

pub fn set_brightness(v: f32) {
    let v = v.clamp(0.01, 1.0);
    P.with(|p| p.borrow_mut().brightness = v);
    spawn(&["brightnessctl", "-q", "--class=backlight", "set", &format!("{}%", (v * 100.0).round())]);
    push();
}

pub fn step_brightness(d: f32) {
    let v = P.with(|p| p.borrow().brightness) + d;
    set_brightness(v);
    osd("brightness", v.clamp(0.01, 1.0), false);
}

/// L'OSD : 1,5 s sur l'écran qui a le focus.
pub fn osd(kind: &str, value: f32, muted: bool) {
    each(|u| {
        u.set_osd_kind(kind.into());
        u.set_osd_value(value);
        u.set_osd_muted(muted);
        u.set_osd_shown(true);
    });
    let t = slint::Timer::default();
    t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(1500), || each(|u| u.set_osd_shown(false)));
    OSD.with(|o| *o.borrow_mut() = Some(t));
}
