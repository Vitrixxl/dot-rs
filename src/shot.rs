//! Captures : zone ou fenêtre sur l'écran figé, écran entier, fenêtre active, et enregistrement
//! d'une zone (wf-recorder). Toujours copiées ; gardées dans ~/Pictures/screenshots avec `save`.
use std::cell::RefCell;
use std::path::PathBuf;

use serde_json::Value;
use slint::ComponentHandle;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::hypr::request;
use crate::platform::{Role, with_role};
use crate::shell::{close, each, model, with};
use crate::svc::{background, sh};
use crate::{Shot, ShotRect};

struct Pick {
    win: Shot,
    image: Option<image::RgbaImage>,
    save: bool,
    record: bool,
    monitor: (i32, i32), // position logique de l'écran
}

thread_local! {
    static PICK: RefCell<Option<Pick>> = const { RefCell::new(None) };
    static RECORDER: RefCell<Option<(std::process::Child, String)>> = const { RefCell::new(None) };
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
}
fn runtime() -> PathBuf {
    PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into()))
}
fn stamp() -> String {
    let (y, mo, d, _, h, mi, s) = crate::svc::time::local();
    format!("{y}-{mo:02}-{d:02}_{h:02}-{mi:02}-{s:02}")
}
fn q(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
fn out(save: bool) -> String {
    let dir = home().join("Pictures/screenshots");
    let _ = std::fs::create_dir_all(&dir);
    if save { dir.join(format!("{}.png", stamp())) } else { runtime().join("dot-shot.png") }.to_string_lossy().into_owned()
}

/// Copie, et notifie avec l'aperçu.
fn finish(cmd: &str, file: &str, save: bool) {
    let label = if save { file.rsplit('/').next().unwrap_or(file).to_string() } else { "Clipboard".into() };
    sh(&format!("{cmd} && wl-copy -t image/png < {f} && notify-send -a Screenshot -h string:image-path:{f} 'Screenshot copied' {l}", f = q(file), l = q(&label)));
}

/// DOT_TIMING : le temps de chaque étape, sur la sortie d'erreur.
fn t(what: &str) {
    if std::env::var_os("DOT_TIMING").is_none() { return }
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() % 100_000_000).unwrap_or(0) as f64 / 1000.0;
    eprintln!("shot {ms:>10.1} ms  {what}");
}

/// Banc d'essai : choisit la zone sans souris (`dot ipc shot done x y w h`).
pub fn done_ipc(x: f32, y: f32, w: f32, h: f32) {
    done(x, y, w, h);
}

pub fn take(mode: &str, save: bool) {
    t("start");
    if cancel() {
        return; // une deuxième fois : annule
    }
    if mode == "record" && RECORDER.with(|r| r.borrow().is_some()) {
        stop_recording();
        return;
    }
    close();
    let screen = with(|s| s.focused.clone());
    match mode {
        "screen" => { let f = out(save); finish(&format!("grim -o {}", q(&screen)), &f, save); }
        "window" => {
            let Some(w) = request("j/activewindow").and_then(|s| serde_json::from_str::<Value>(&s).ok()) else { return };
            let (Some(x), Some(y), Some(ww), Some(hh)) = (w["at"][0].as_i64(), w["at"][1].as_i64(), w["size"][0].as_i64(), w["size"][1].as_i64()) else { return };
            let f = out(save);
            finish(&format!("grim -g {}", q(&format!("{x},{y} {ww}x{hh}"))), &f, save);
        }
        _ => {
            let record = mode == "record";
            let frozen = runtime().join("dot-frozen.ppm");
            background(
                move || {
                    // Brut (PPM) : 40 ms, contre 250 en PNG.
                    let img = if record { None } else {
                        t("grim");
                        std::process::Command::new("grim").args(["-t", "ppm", "-o", &screen]).arg(&frozen).status().ok()
                            .filter(|s| s.success()).and_then(|_| image::open(&frozen).ok()).map(|i| {
                                let i = i.to_rgba8();
                                // Le voile, calculé ici (dans le fil) : 45 % de luminosité.
                                let mut dim = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(i.as_raw(), i.width(), i.height());
                                for p in dim.make_mut_slice() {
                                    p.r = (p.r as u16 * 45 / 100) as u8;
                                    p.g = (p.g as u16 * 45 / 100) as u8;
                                    p.b = (p.b as u16 * 45 / 100) as u8;
                                }
                                (i, dim)
                            })
                    };
                    t("decoded");
                    let mons: Value = request("j/monitors").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
                    let clients: Value = request("j/clients").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
                    // L'arrondi des fenêtres, pour que le cadre épouse celle sous la souris.
                    let round = request("j/getoption decoration:rounding").and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|v| v["int"].as_f64()).unwrap_or(0.0);
                    (screen, img, mons, clients, round)
                },
                move |(screen, img, mons, clients, round)| show(screen, img, mons, clients, round as f32, save, record),
            );
        }
    }
}

fn show(screen: String, img: Option<(image::RgbaImage, slint::SharedPixelBuffer<slint::Rgba8Pixel>)>, mons: Value, clients: Value, round: f32, save: bool, record: bool) {
    if !record && img.is_none() {
        return;
    }
    let m = mons.as_array().into_iter().flatten().find(|m| m["name"].as_str() == Some(&screen)).cloned().unwrap_or(Value::Null);
    let (mx, my) = (m["x"].as_i64().unwrap_or(0) as i32, m["y"].as_i64().unwrap_or(0) as i32);
    let ws = m["activeWorkspace"]["id"].as_i64();
    let mut wins: Vec<&Value> = clients.as_array().into_iter().flatten().filter(|c| c["workspace"]["id"].as_i64() == ws && c["mapped"].as_bool() != Some(false)).collect();
    wins.sort_by_key(|c| c["focusHistoryID"].as_i64().unwrap_or(0));
    let rects: Vec<ShotRect> = wins.iter().map(|c| ShotRect {
        x: (c["at"][0].as_i64().unwrap_or(0) as i32 - mx) as f32,
        y: (c["at"][1].as_i64().unwrap_or(0) as i32 - my) as f32,
        w: c["size"][0].as_i64().unwrap_or(0) as f32,
        h: c["size"][1].as_i64().unwrap_or(0) as f32,
    }).collect();
    let win = with_role(
        Role::Layer {
            namespace: "dot-screenshot",
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            size: (0, 0),
            exclusive: -1,
            keyboard: if std::env::var_os("DOT_NO_GRAB").is_some() { KeyboardInteractivity::None } else { KeyboardInteractivity::Exclusive },
            output: Some(screen),
        },
        || Shot::new().unwrap(),
    );
    win.set_window_radius(round);
    win.set_live(record);
    win.set_record(record);
    if let Some((i, dim)) = &img {
        win.set_frozen(slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(i.as_raw(), i.width(), i.height())));
        win.set_frozen_dim(slint::Image::from_rgba8(dim.clone()));
    }
    let r2 = rects.clone();
    win.set_windows(model(rects));
    let weak = win.as_weak();
    win.on_pick(move |x, y| {
        let full = weak.upgrade().map(|w| { let s = w.window().size().to_logical(w.window().scale_factor()); ShotRect { x: 0.0, y: 0.0, w: s.width, h: s.height } });
        r2.iter().find(|r| x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h).cloned().or(full).unwrap_or_default()
    });
    win.on_cancel(|| { cancel(); });
    win.on_done(|x, y, w, h| done(x, y, w, h));
    t("window built");
    cancel(); // deux captures lancées coup sur coup : une seule à l'écran
    win.show().unwrap();
    PICK.with(|p| *p.borrow_mut() = Some(Pick { win, image: img.map(|i| i.0), save, record, monitor: (mx, my) }));
}

/// Ferme la capture en cours, s'il y en a une. La cacher est nécessaire : une fenêtre montrée reste
/// à l'écran (et garde le clavier) même quand plus rien ne la tient.
fn cancel() -> bool {
    let Some(p) = PICK.with(|p| p.borrow_mut().take()) else { return false };
    let _ = p.win.hide();
    true
}

fn done(x: f32, y: f32, w: f32, h: f32) {
    t("start");
    let Some(p) = PICK.with(|p| p.borrow_mut().take()) else { return };
    let _ = p.win.hide();
    if w < 4.0 || h < 4.0 {
        return;
    }
    if p.record {
        let g = format!("{},{} {}x{}", (p.monitor.0 as f32 + x).round(), (p.monitor.1 as f32 + y).round(), w.round(), h.round());
        let dir = home().join("Videos");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(format!("{}.mp4", stamp())).to_string_lossy().into_owned();
        if let Ok(c) = crate::svc::tied(&mut std::process::Command::new("wf-recorder")).args(["-g", &g, "-f", &file]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn() {
            RECORDER.with(|r| *r.borrow_mut() = Some((c, file)));
            each(|u| u.set_recording(true));
        }
        return;
    }
    let Some(img) = p.image else { return };
    let lw = p.win.window().size().to_logical(p.win.window().scale_factor()).width.max(1.0);
    let k = img.width() as f32 / lw;
    let (cx, cy) = ((x * k).round() as u32, (y * k).round() as u32);
    let (cw, ch) = (((w * k).round() as u32).min(img.width() - cx), ((h * k).round() as u32).min(img.height() - cy));
    let file = out(p.save);
    let save = p.save;
    background(
        move || { let r = image::imageops::crop_imm(&img, cx, cy, cw, ch).to_image().save(&file).ok().map(|_| file); t("png saved"); r },
        move |f| if let Some(f) = f { finish("true", &f, save) },
    );
}

fn stop_recording() {
    if let Some((c, file)) = RECORDER.with(|r| r.borrow_mut().take()) {
        unsafe { libc::kill(c.id() as i32, libc::SIGINT) };
        std::thread::spawn(move || { let mut c = c; let _ = c.wait(); });
        each(|u| u.set_recording(false));
        let name = file.rsplit('/').next().unwrap_or(&file).to_string();
        sh(&format!("notify-send -a Recorder 'Recording saved' {}", q(&name)));
    }
}

/// La sélection dans une fenêtre ordinaire, sur une image d'exemple, pour la regarder sans rien capturer.
pub fn preview() -> Shot {
    let w = crate::apps::toplevel("shot-preview", (640, 400), || Shot::new().unwrap());
    if let Some(i) = std::env::var("DOT_SHOT_SAMPLE").ok().and_then(|p| image::open(p).ok()).map(|i| i.to_rgba8()) {
        w.set_frozen(slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(i.as_raw(), i.width(), i.height())));
    }
    let rects = vec![ShotRect { x: 100.0, y: 80.0, w: 500.0, h: 320.0 }];
    w.set_windows(model(rects.clone()));
    w.on_pick(move |x, y| rects.iter().find(|r| x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h).cloned().unwrap_or(ShotRect { x: 0.0, y: 0.0, w: 1280.0, h: 720.0 }));
    w
}
