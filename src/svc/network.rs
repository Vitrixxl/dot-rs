//! Le Wi-Fi par NetworkManager (nmcli) : état, réseaux, connexion, et le QR code de partage.
use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use crate::shell::{each, model};
use crate::svc::{background, main_thread, output};
use crate::{Net, QrDot, Ui};

#[derive(Clone, Default)]
struct Wifi {
    on: bool,
    device: bool,
    name: String,
    joining: String, // NetworkManager s'y connecte en ce moment, qu'on l'ait demandé ici ou non
    nets: Vec<Net>,
}

thread_local! {
    static W: RefCell<Wifi> = RefCell::new(Wifi::default());
    static BUSY: RefCell<Option<String>> = const { RefCell::new(None) }; // ce qu'on a demandé d'ici, pas encore fini
    static FAILED: RefCell<Option<String>> = const { RefCell::new(None) }; // la dernière connexion ratée, quelques secondes
    static SCAN: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
    static SHARE: RefCell<(Vec<QrDot>, i32, bool, String)> = RefCell::new((Vec::new(), 0, false, String::new()));
}

/// nmcli -t sépare par « : » et échappe les « : » du texte par « \: ».
fn fields(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut esc = false;
    for ch in line.chars() {
        match (esc, ch) {
            (true, c) => { out.last_mut().unwrap().push(c); esc = false; }
            (false, '\\') => esc = true,
            (false, ':') => out.push(String::new()),
            (false, c) => out.last_mut().unwrap().push(c),
        }
    }
    out
}

fn read(rescan: bool) -> Wifi {
    let on = output(&["nmcli", "-t", "radio", "wifi"]).is_some_and(|s| s.trim() == "enabled");
    let card = output(&["nmcli", "-t", "-f", "DEVICE,TYPE", "dev"]).unwrap_or_default().lines().map(fields).find(|f| f.get(1).is_some_and(|t| t == "wifi")).map(|f| f[0].clone());
    let device = card.is_some();
    // L'état de la carte, par son numéro (le texte suit la langue du système) : de 40 à 90, elle se connecte.
    let state = card.and_then(|c| output(&["nmcli", "-t", "-f", "GENERAL.STATE,GENERAL.CONNECTION", "dev", "show", &c])).unwrap_or_default();
    let field = |k: &str| state.lines().map(fields).find(|f| f[0] == k).and_then(|f| f.get(1).cloned()).unwrap_or_default();
    let code: u32 = field("GENERAL.STATE").split(' ').next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let joining = if (40..100).contains(&code) { field("GENERAL.CONNECTION") } else { String::new() };
    let known: Vec<String> = output(&["nmcli", "-t", "-f", "NAME,TYPE", "con", "show"]).unwrap_or_default().lines()
        .map(fields).filter(|f| f.get(1).is_some_and(|t| t == "802-11-wireless")).map(|f| f[0].clone()).collect();
    let mut nets: Vec<Net> = Vec::new();
    let list = output(&["nmcli", "-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY", "dev", "wifi", "list", "--rescan", if rescan { "auto" } else { "no" }]).unwrap_or_default();
    for l in list.lines() {
        let f = fields(l);
        if f.len() < 4 || f[1].is_empty() {
            continue;
        }
        // Un même réseau sur plusieurs bornes : une ligne, connectée si l'une l'est.
        if let Some(n) = nets.iter_mut().find(|n| n.name == f[1].as_str()) {
            n.connected |= f[0] == "*";
            n.strength = n.strength.max(f[2].parse::<f32>().unwrap_or(0.0) / 100.0);
            continue;
        }
        nets.push(Net {
            name: f[1].as_str().into(),
            strength: f[2].parse::<f32>().unwrap_or(0.0) / 100.0,
            connected: f[0] == "*",
            known: known.contains(&f[1]),
            secure: !f[3].is_empty() && f[3] != "--",
            busy: false,
            failed: false,
        });
    }
    nets.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.known.cmp(&a.known)).then(b.strength.total_cmp(&a.strength)));
    let name = nets.iter().find(|n| n.connected).map(|n| n.name.to_string()).unwrap_or_default();
    Wifi { on, device, name, joining, nets }
}

fn refresh(rescan: bool) {
    background(move || read(rescan), |w| {
        W.with(|c| *c.borrow_mut() = w);
        push();
    });
}

pub fn start() {
    refresh(false);
    std::thread::spawn(|| loop {
        let Ok(mut child) = crate::svc::tied(&mut Command::new("nmcli")).arg("monitor").stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return };
        let out = child.stdout.take().unwrap();
        for _ in BufReader::new(out).lines().map_while(Result::ok) {
            main_thread(|| refresh(false));
        }
        let _ = child.wait();
        std::thread::sleep(std::time::Duration::from_secs(3));
    });
}

pub fn push() {
    let w = W.with(|w| w.borrow().clone());
    let busy = BUSY.with(|b| b.borrow().clone());
    let lost = FAILED.with(|f| f.borrow().clone());
    let nets: Vec<Net> = w.nets.iter().cloned().map(|mut n| {
        n.busy = busy.as_deref() == Some(n.name.as_str()) || (!n.connected && w.joining == n.name.as_str());
        n.failed = lost.as_deref() == Some(n.name.as_str());
        n
    }).collect();
    // Pour la tuile : on rejoint un réseau (se déconnecter n'en est pas un).
    let joining = nets.iter().find(|n| n.busy && !n.connected).map(|n| n.name.to_string()).unwrap_or_else(|| w.joining.clone());
    let (dots, size, failed, name) = SHARE.with(|s| s.borrow().clone());
    each(|u| {
        u.set_wifi_joining(joining.as_str().into());
        u.set_wifi_on(w.on);
        u.set_wifi_device(w.device);
        u.set_wifi_name(w.name.as_str().into());
        u.set_networks(model(nets.clone()));
        u.set_qr(model(dots.clone()));
        u.set_qr_size(size);
        u.set_share_failed(failed);
        u.set_sharing(name.as_str().into());
    });
}

/// Le panneau Wi-Fi est ouvert : on cherche les réseaux toutes les 8 s.
pub fn scanning(on: bool) {
    SCAN.with(|s| {
        let mut s = s.borrow_mut();
        if on && s.is_none() {
            refresh(true);
            let t = slint::Timer::default();
            t.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(8), || refresh(true));
            *s = Some(t);
        } else if !on {
            *s = None;
        }
    });
}

fn connect(argv: Vec<String>, name: String) {
    BUSY.with(|b| *b.borrow_mut() = Some(name.clone()));
    FAILED.with(|f| *f.borrow_mut() = None);
    push();
    background(move || { let a: Vec<&str> = argv.iter().map(String::as_str).collect(); output(&a).is_some() }, move |ok| {
        BUSY.with(|b| *b.borrow_mut() = None);
        if !ok { // mauvais mot de passe, réseau parti… : on le dit cinq secondes sur sa ligne
            FAILED.with(|f| *f.borrow_mut() = Some(name.clone()));
            slint::Timer::single_shot(std::time::Duration::from_secs(5), move || {
                if FAILED.with(|f| f.borrow().as_deref() == Some(name.as_str())) {
                    FAILED.with(|f| *f.borrow_mut() = None);
                    push();
                }
            });
        }
        refresh(false);
    });
}

pub fn wire(ui: &Ui) {
    ui.on_toggle_wifi(|| {
        let on = W.with(|w| w.borrow().on);
        W.with(|w| w.borrow_mut().on = !on);
        push();
        background(move || output(&["nmcli", "radio", "wifi", if on { "off" } else { "on" }]), |_| refresh(false));
    });
    ui.on_wifi_click(|name| {
        let name = name.to_string();
        let n = W.with(|w| w.borrow().nets.iter().find(|n| n.name.as_str() == name).cloned());
        let Some(n) = n else { return };
        let argv: Vec<String> = if n.connected {
            vec!["nmcli".into(), "con".into(), "down".into(), "id".into(), name.clone()]
        } else if n.known {
            vec!["nmcli".into(), "con".into(), "up".into(), "id".into(), name.clone()]
        } else {
            vec!["nmcli".into(), "dev".into(), "wifi".into(), "connect".into(), name.clone()]
        };
        connect(argv, name);
    });
    ui.on_wifi_psk(|name, psk| {
        let name = name.to_string();
        connect(vec!["nmcli".into(), "dev".into(), "wifi".into(), "connect".into(), name.clone(), "password".into(), psk.to_string()], name);
    });
    ui.on_share(|name| share(name.to_string()));
}

/// Le QR code qui connecte un téléphone à ce réseau, comme celui d'Android.
fn share(name: String) {
    SHARE.with(|s| *s.borrow_mut() = (Vec::new(), 0, false, name.clone()));
    push();
    let n = name.clone();
    background(
        move || {
            let script = r#"for u in $(nmcli -t -f UUID,TYPE con show | sed -n 's/:802-11-wireless$//p'); do
                [ "$(nmcli -e no -g 802-11-wireless.ssid con show "$u")" = "$1" ] || continue
                nmcli -s -e no -g 802-11-wireless-security.key-mgmt,802-11-wireless.hidden,802-11-wireless-security.psk con show "$u"
                exit
            done"#;
            output(&["sh", "-c", script, "sh", &n])
        },
        move |out| {
            let lines: Vec<String> = out.unwrap_or_default().split('\n').map(str::to_string).collect();
            let (kind, hidden, psk) = (lines.first().cloned().unwrap_or_default(), lines.get(1).cloned(), lines.get(2).cloned().unwrap_or_default());
            let failed = hidden.is_none() || (!kind.is_empty() && psk.is_empty());
            let esc = |v: &str| v.chars().flat_map(|c| if "\\;,\":".contains(c) { vec!['\\', c] } else { vec![c] }).collect::<String>();
            let (dots, size) = if failed { (Vec::new(), 0) } else {
                let t = if kind.is_empty() { "nopass" } else if kind == "sae" { "SAE" } else { "WPA" };
                let mut code = format!("WIFI:T:{t};S:{};", esc(&name));
                if !kind.is_empty() { code += &format!("P:{};", esc(&psk)); }
                if hidden.as_deref() == Some("yes") { code += "H:true;"; }
                code += ";";
                qr(&code)
            };
            SHARE.with(|s| *s.borrow_mut() = (dots, size, failed, name));
            push();
        },
    );
}

fn qr(text: &str) -> (Vec<QrDot>, i32) {
    let Ok(code) = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M) else { return (Vec::new(), 0) };
    let n = code.width() as i32;
    let mut out = Vec::new();
    for y in 0..n {
        for x in 0..n {
            if code[(x as usize, y as usize)] == qrcode::Color::Dark {
                let eye = ((x < 7 || x >= n - 7) && y < 7) || (x < 7 && y >= n - 7);
                out.push(QrDot { x, y, eye });
            }
        }
    }
    (out, n)
}

#[cfg(test)]
mod tests {
    #[test]
    fn nmcli_fields_unescape() {
        assert_eq!(super::fields(r"*:Box\:5G:80:WPA2"), vec!["*", "Box:5G", "80", "WPA2"]);
        assert!(super::qr("WIFI:T:WPA;S:x;P:y;;").1 >= 21);
    }
}
