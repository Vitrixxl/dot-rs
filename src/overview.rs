//! Vue d'ensemble : les bureaux de l'écran, une image de l'écran actuel, les fenêtres à leur place.
use std::cell::RefCell;

use serde_json::Value;
use slint::ComponentHandle;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::hypr::{dispatch, request};
use crate::icons::{self, Pixels};
use crate::platform::{Role, with_role};
use crate::shell::{close, model, with};
use crate::svc::background;
use crate::{OvWin, OvWs, Overview};

thread_local! {
    static OPEN: RefCell<Option<(Overview, Vec<i64>)>> = const { RefCell::new(None) };
    static TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

struct Data {
    screen: String,
    spaces: Vec<(i64, String, bool, Vec<(f32, f32, f32, f32, String, String, bool)>)>,
    shot: Option<Pixels>,
    icons: Vec<(String, Option<Pixels>)>,
}

pub fn toggle() {
    if OPEN.with(|o| o.borrow().is_some()) { hide(-1) } else { show() }
}

pub fn show() {
    if OPEN.with(|o| o.borrow().is_some()) {
        return;
    }
    close();
    let screen = with(|s| s.focused.clone());
    background(move || gather(screen), open);
}

fn gather(screen: String) -> Data {
    let parse = |s: Option<String>| s.and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
    let mons = parse(request("j/monitors"));
    let wss = parse(request("j/workspaces"));
    let clients = parse(request("j/clients"));
    let m = mons.as_array().into_iter().flatten().find(|m| m["name"].as_str() == Some(&screen)).cloned().unwrap_or(Value::Null);
    let (mx, my) = (m["x"].as_f64().unwrap_or(0.0), m["y"].as_f64().unwrap_or(0.0));
    let scale = m["scale"].as_f64().unwrap_or(1.0);
    let (mw, mh) = (m["width"].as_f64().unwrap_or(1.0) / scale, m["height"].as_f64().unwrap_or(1.0) / scale);
    let active = m["activeWorkspace"]["id"].as_i64().unwrap_or(0);
    let mut ids: Vec<(i64, String)> = wss.as_array().into_iter().flatten()
        .filter(|w| w["id"].as_i64().unwrap_or(0) > 0 && w["monitor"].as_str() == Some(&screen))
        .map(|w| (w["id"].as_i64().unwrap_or(0), w["name"].as_str().unwrap_or("").to_string())).collect();
    ids.sort();
    let mut classes = Vec::new();
    let spaces = ids.into_iter().map(|(id, name)| {
        let wins = clients.as_array().into_iter().flatten().filter(|c| c["workspace"]["id"].as_i64() == Some(id) && c["mapped"].as_bool() != Some(false)).map(|c| {
            let class = c["class"].as_str().unwrap_or("").to_string();
            classes.push(class.clone());
            (((c["at"][0].as_f64().unwrap_or(0.0) - mx) / mw) as f32, ((c["at"][1].as_f64().unwrap_or(0.0) - my) / mh) as f32,
             (c["size"][0].as_f64().unwrap_or(0.0) / mw) as f32, (c["size"][1].as_f64().unwrap_or(0.0) / mh) as f32,
             c["address"].as_str().unwrap_or("").to_string(), class, c["floating"].as_bool().unwrap_or(false))
        }).collect();
        (id, name.to_uppercase(), id == active, wins)
    }).collect();
    // L'écran actuel, en petit : brut puis réduit, pour la carte et l'arrivée en plein écran.
    let file = std::path::PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap_or("/tmp".into())).join("dot-overview.ppm");
    let shot = std::process::Command::new("grim").args(["-t", "ppm", "-s", "0.5", "-o", &screen]).arg(&file).status().ok()
        .filter(|s| s.success()).and_then(|_| image::open(&file).ok()).map(|i| {
            let i = i.to_rgba8();
            Pixels::clone_from_slice(i.as_raw(), i.width(), i.height())
        });
    classes.sort();
    classes.dedup();
    let icons = classes.into_iter().map(|c| { let p = icons::find(&c).or_else(|| icons::find(&c.to_lowercase())).and_then(|f| icons::load(&f, 96)); (c, p) }).collect();
    Data { screen, spaces, shot, icons }
}

fn open(d: Data) {
    let icon = |class: &str| d.icons.iter().find(|i| i.0 == class).and_then(|i| i.1.clone());
    let mut ids: Vec<i64> = Vec::new();
    let mut spaces: Vec<OvWs> = d.spaces.iter().map(|(id, name, current, wins)| {
        ids.push(*id);
        OvWs {
            id: *id as i32,
            name: name.as_str().into(),
            current: *current,
            has_shot: *current && d.shot.is_some(),
            shot: if *current { d.shot.clone().map(slint::Image::from_rgba8).unwrap_or_default() } else { Default::default() },
            wins: model(wins.iter().map(|w| {
                let ic = icon(&w.5);
                OvWin { x: w.0, y: w.1, w: w.2, h: w.3, has_icon: ic.is_some(), icon: ic.map(slint::Image::from_rgba8).unwrap_or_default(), address: w.4.as_str().into(), floating: w.6 }
            }).collect()),
        }
    }).collect();
    spaces.push(OvWs { id: 0, name: "NEW".into(), ..Default::default() });
    ids.push(0);
    let ov = with_role(
        Role::Layer {
            namespace: "dot-overview",
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            size: (0, 0),
            exclusive: -1,
            // DOT_NO_GRAB : banc d'essai sur un écran caché, sans prendre le clavier de l'utilisateur.
            keyboard: if std::env::var_os("DOT_NO_GRAB").is_some() { KeyboardInteractivity::None } else { KeyboardInteractivity::Exclusive },
            output: Some(d.screen.clone()),
        },
        || Overview::new().unwrap(),
    );
    ov.set_spaces(model(spaces));
    ov.on_leave(|| hide(-1));
    ov.on_go(|i| hide(i));
    ov.on_digit(|t| if let Some(n) = t.chars().next().and_then(|c| c.to_digit(10)).filter(|n| *n >= 1) {
        let len = OPEN.with(|o| o.borrow().as_ref().map_or(0, |o| o.1.len() - 1));
        if (n as usize) <= len { hide(n as i32 - 1) }
    });
    ov.on_focus_window(|a| {
        dispatch(&format!("hl.dsp.focus({{ window = \"address:{a}\" }})"));
        hide(-2);
    });
    ov.on_close_window(|a| dispatch(&format!("hl.dsp.window.close({{ window = \"address:{a}\" }})")));
    ov.show().unwrap();
    // Montré au tour suivant : l'animation part du plein écran.
    let weak = ov.as_weak();
    let t = slint::Timer::default();
    t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(16), move || if let Some(o) = weak.upgrade() { o.set_shown(true) });
    TIMER.with(|c| *c.borrow_mut() = Some(t));
    OPEN.with(|o| *o.borrow_mut() = Some((ov, ids)));
}

/// Ferme : `i` est le bureau choisi (il grandit, puis on y va), -1 aucun, -2 une fenêtre choisie.
pub fn hide(i: i32) {
    let Some((ov, ids)) = OPEN.with(|o| o.borrow().as_ref().map(|o| (o.0.clone_strong(), o.1.clone()))) else { return };
    if i >= 0 {
        let id = ids.get(i as usize).copied().unwrap_or(0);
        dispatch(&if id == 0 { "hl.dsp.focus({ workspace = \"emptynm\" })".to_string() } else { format!("hl.dsp.focus({{ workspace = {id} }})") });
        ov.set_chosen(i);
    }
    ov.set_shown(false);
    let t = slint::Timer::default();
    t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(470), || {
        if let Some((o, _)) = OPEN.with(|o| o.borrow_mut().take()) {
            let _ = o.hide();
        }
    });
    TIMER.with(|c| *c.borrow_mut() = Some(t));
}
