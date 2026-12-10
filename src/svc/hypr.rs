//! Hyprland : les espaces de chaque écran, l'écran qui a le focus, les fenêtres urgentes.
use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;

use serde_json::Value;

use crate::hypr::request;
use crate::shell::{model, with};
use crate::svc::{background, main_thread};
use crate::Ws;
use slint::ComponentHandle;

#[derive(Default, Clone)]
struct Snapshot {
    monitors: Vec<(String, i64, bool)>, // nom, espace actif, focus
    workspaces: Vec<(i64, String, i64)>, // id, écran, fenêtres
}

thread_local! {
    static SNAP: RefCell<Snapshot> = RefCell::new(Snapshot::default());
    static URGENT: RefCell<HashSet<i64>> = RefCell::new(HashSet::new());
}

pub fn start() {
    refresh();
    std::thread::spawn(|| {
        let Some(path) = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok().map(|sig| {
            std::path::PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap_or_default()).join("hypr").join(sig).join(".socket2.sock")
        }) else { return };
        loop {
            if let Ok(s) = UnixStream::connect(&path) {
                for line in BufReader::new(s).lines().map_while(Result::ok) {
                    let (ev, arg) = line.split_once(">>").unwrap_or((&line, ""));
                    match ev {
                        "urgent" => {
                            let addr = arg.to_string();
                            main_thread(move || urgent(addr));
                        }
                        "workspace" | "workspacev2" | "focusedmon" | "focusedmonv2" | "createworkspace" | "createworkspacev2"
                        | "destroyworkspace" | "destroyworkspacev2" | "moveworkspace" | "moveworkspacev2" | "monitoradded"
                        | "monitoraddedv2" | "monitorremoved" | "monitorremovedv2" | "renameworkspace" | "openwindow" | "closewindow"
                        | "movewindow" | "movewindowv2" => main_thread(refresh),
                        _ => {}
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    });
}

fn refresh() {
    background(
        || {
            let parse = |s: Option<String>| s.and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
            let mons = parse(request("j/monitors"));
            let wss = parse(request("j/workspaces"));
            let monitors = mons.as_array().into_iter().flatten().map(|m| {
                (m["name"].as_str().unwrap_or("").to_string(), m["activeWorkspace"]["id"].as_i64().unwrap_or(0), m["focused"].as_bool().unwrap_or(false))
            }).collect();
            let workspaces = wss.as_array().into_iter().flatten().map(|w| (w["id"].as_i64().unwrap_or(0), w["monitor"].as_str().unwrap_or("").to_string(), w["windows"].as_i64().unwrap_or(0))).collect();
            Snapshot { monitors, workspaces }
        },
        |snap: Snapshot| {
            let mut focused = snap.monitors.iter().find(|m| m.2).map(|m| m.0.clone()).unwrap_or_default();
            // Banc d'essai (DOT_OUTPUTS) : l'écran caché fait comme s'il avait le focus.
            if let Ok(only) = std::env::var("DOT_OUTPUTS") {
                if !only.split(',').any(|n| n == focused) {
                    focused = only.split(',').next().unwrap_or_default().to_string();
                }
            }
            // Un espace qu'on regarde n'est plus urgent.
            URGENT.with(|u| u.borrow_mut().retain(|id| !snap.monitors.iter().any(|m| m.1 == *id)));
            SNAP.with(|s| *s.borrow_mut() = snap);
            let changed = with(|s| {
                let c = s.focused != focused;
                s.focused = focused;
                c
            });
            push();
            if changed {
                crate::shell::apply();
            }
        },
    );
}

fn urgent(addr: String) {
    background(
        move || {
            let clients: Value = request("j/clients").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
            clients.as_array().into_iter().flatten().find(|c| c["address"].as_str() == Some(&format!("0x{addr}")))
                .and_then(|c| c["workspace"]["id"].as_i64())
        },
        |id| {
            if let Some(id) = id {
                URGENT.with(|u| u.borrow_mut().insert(id));
                push();
            }
        },
    );
}

pub fn push() {
    let snap = SNAP.with(|s| s.borrow().clone());
    let urgent = URGENT.with(|u| u.borrow().clone());
    let screens: Vec<(String, crate::Island)> = with(|s| s.screens.iter().map(|s| (s.name.clone(), s.island.clone_strong())).collect());
    for (name, island) in screens {
        let active = snap.monitors.iter().find(|m| m.0 == name).map_or(0, |m| m.1);
        let mut ws: Vec<Ws> = snap.workspaces.iter().filter(|w| w.0 > 0 && w.1 == name)
            .map(|w| Ws { id: w.0 as i32, active: w.0 == active, urgent: urgent.contains(&w.0) }).collect();
        ws.sort_by_key(|w| w.id);
        island.global::<crate::Ui>().set_workspaces(model(ws));
        // L'accueil : seulement sur un bureau sans fenêtre.
        let empty = snap.workspaces.iter().find(|w| w.0 == active).is_none_or(|w| w.2 == 0);
        crate::shell::home(&name, empty && active > 0);
    }
}
