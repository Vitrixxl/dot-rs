//! Le Bluetooth par bluetoothctl : allumé ou non, appareils, connexion.
use std::cell::RefCell;

use crate::shell::{each, model};
use crate::svc::{background, output, spawn};
use crate::{Dev, Ui};

#[derive(Clone, Default)]
struct Bt {
    present: bool,
    on: bool,
    devices: Vec<(String, Dev, bool)>, // adresse, ligne, appairé
}

thread_local! {
    static B: RefCell<Bt> = RefCell::new(Bt::default());
    static POLL: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
    static SCAN: RefCell<Option<std::process::Child>> = const { RefCell::new(None) };
    static BUSY: RefCell<Option<(String, &'static str)>> = const { RefCell::new(None) }; // adresse, ce qu'on y fait
    static FAILED: RefCell<Option<String>> = const { RefCell::new(None) }; // l'adresse du dernier échec, quelques secondes
}

fn read() -> Bt {
    let Some(show) = output(&["bluetoothctl", "show"]) else { return Bt::default() };
    let on = show.lines().any(|l| l.trim() == "Powered: yes");
    let mut devices = Vec::new();
    for l in output(&["bluetoothctl", "devices"]).unwrap_or_default().lines() {
        let mut p = l.splitn(3, ' ');
        let (Some("Device"), Some(addr), Some(name)) = (p.next(), p.next(), p.next()) else { continue };
        let info = output(&["bluetoothctl", "info", addr]).unwrap_or_default();
        let get = |k: &str| info.lines().find_map(|l| l.trim().strip_prefix(k).map(|v| v.trim().to_string())).unwrap_or_default();
        let (connected, paired) = (get("Connected:") == "yes", get("Paired:") == "yes");
        let icon = get("Icon:");
        let battery = get("Battery Percentage:").split('(').nth(1).map(|v| v.trim_end_matches(')').to_string());
        if !paired && name.replace('-', ":") == addr {
            continue; // pas de nom : rien à montrer
        }
        let sub = if connected {
            format!("CONNECTED{}", battery.map(|b| format!(" · {b}%")).unwrap_or_default())
        } else if paired { "PAIRED".into() } else { String::new() };
        devices.push((addr.to_string(), Dev {
            name: name.into(),
            icon: if icon.contains("audio") { "headphones" } else if icon.contains("input") { "keyboard" } else { "bluetooth" }.into(),
            sub: sub.into(),
            connected,
        }, paired));
    }
    devices.sort_by(|a, b| b.1.connected.cmp(&a.1.connected).then(b.2.cmp(&a.2)).then(a.1.name.cmp(&b.1.name)));
    Bt { present: true, on, devices }
}

fn refresh() {
    background(read, |b| {
        B.with(|c| *c.borrow_mut() = b);
        push();
    });
}

pub fn push() {
    let mut b = B.with(|b| b.borrow().clone());
    // Ce qu'on vient de demander s'écrit sur la ligne de l'appareil, le temps que ça se fasse.
    let busy = BUSY.with(|x| x.borrow().clone());
    let lost = FAILED.with(|f| f.borrow().clone());
    for d in &mut b.devices {
        if let Some((_, doing)) = busy.as_ref().filter(|x| x.0 == d.0) { d.1.sub = (*doing).into(); }
        else if lost.as_deref() == Some(d.0.as_str()) { d.1.sub = "FAILED".into(); }
    }
    let connected: Vec<&Dev> = b.devices.iter().map(|d| &d.1).filter(|d| d.connected).collect();
    let sub = match &busy {
        Some((_, doing)) if *doing != "DISCONNECTING…" => doing.to_string(),
        _ => connected.first().map(|d| d.name.to_uppercase()).unwrap_or_else(|| "ON".into()),
    };
    each(|u| {
        u.set_bt_present(b.present);
        u.set_bt_on(b.on);
        u.set_bt_sub(sub.as_str().into());
        u.set_devices(model(b.devices.iter().map(|d| d.1.clone()).collect()));
    });
}

/// Le centre est ouvert : relire souvent ; la page Bluetooth cherche aussi de nouveaux appareils.
pub fn scanning(open: bool, discover: bool) {
    POLL.with(|p| {
        let mut p = p.borrow_mut();
        if open && p.is_none() {
            refresh();
            let t = slint::Timer::default();
            t.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(3), refresh);
            *p = Some(t);
        } else if !open {
            *p = None;
        }
    });
    SCAN.with(|s| {
        let mut s = s.borrow_mut();
        if discover && s.is_none() && B.with(|b| b.borrow().on) {
            *s = crate::svc::tied(&mut std::process::Command::new("bluetoothctl")).args(["--timeout", "120", "scan", "on"])
                .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().ok();
        } else if !discover {
            if let Some(mut c) = s.take() {
                let _ = c.kill();
                let _ = c.wait();
                spawn(&["bluetoothctl", "scan", "off"]);
            }
        }
    });
}

pub fn wire(ui: &Ui) {
    ui.on_toggle_bt(|| {
        let on = B.with(|b| b.borrow().on);
        B.with(|b| b.borrow_mut().on = !on);
        push();
        background(move || output(&["bluetoothctl", "power", if on { "off" } else { "on" }]), |_| refresh());
    });
    ui.on_bt_click(|i| {
        let Some((addr, d, paired)) = B.with(|b| b.borrow().devices.get(i as usize).cloned()) else { return };
        let (verb, doing) = if d.connected { ("disconnect", "DISCONNECTING…") } else if paired { ("connect", "CONNECTING…") } else { ("pair", "PAIRING…") };
        BUSY.with(|b| *b.borrow_mut() = Some((addr.clone(), doing)));
        FAILED.with(|f| *f.borrow_mut() = None);
        push();
        let at = addr.clone();
        // --timeout : sans lui, bluetoothctl peut attendre sans fin un appareil qui ne répond pas. Et comme il
        // sort sans erreur même quand rien ne s'est fait, on relit l'appareil pour savoir si ça a marché.
        let want = if verb == "pair" { "Paired: yes" } else if verb == "connect" { "Connected: yes" } else { "Connected: no" };
        background(move || {
            output(&["bluetoothctl", "--timeout", "30", verb, &addr]);
            output(&["bluetoothctl", "info", &addr]).is_some_and(|i| i.lines().any(|l| l.trim() == want))
        }, move |ok| {
            BUSY.with(|b| *b.borrow_mut() = None);
            if !ok {
                FAILED.with(|f| *f.borrow_mut() = Some(at.clone()));
                slint::Timer::single_shot(std::time::Duration::from_secs(5), move || {
                    if FAILED.with(|f| f.borrow().as_deref() == Some(at.as_str())) {
                        FAILED.with(|f| *f.borrow_mut() = None);
                        push();
                    }
                });
            }
            refresh();
        });
    });
}

pub fn start() {
    refresh();
}
