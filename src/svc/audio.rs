//! Le son, par pactl (PipeWire) : volume et micro par défaut, sorties, entrées, applis.
use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::shell::{each, model};
use crate::svc::{background, main_thread, output, spawn};
use crate::{Node, Stream, Ui};

#[derive(Clone, Default)]
struct Audio {
    volume: f32,
    muted: bool,
    mic_muted: bool,
    sink: String,
    sinks: Vec<Node>,
    sources: Vec<Node>,
    streams: Vec<Stream>,
    names: Vec<(i32, String)>, // index → nom, pour choisir la sortie
}

thread_local! {
    static A: RefCell<Audio> = RefCell::new(Audio::default());
    static SETTLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static DETAILED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TIMERS: RefCell<Vec<slint::Timer>> = const { RefCell::new(Vec::new()) };
}

fn list(kind: &str) -> Vec<Value> {
    output(&["pactl", "-f", "json", "list", kind]).and_then(|s| serde_json::from_str(&s).ok()).and_then(|v: Value| v.as_array().cloned()).unwrap_or_default()
}

fn level(v: &Value) -> f32 {
    v["volume"].as_object().and_then(|m| m.values().next()).and_then(|c| c["value_percent"].as_str())
        .and_then(|p| p.trim_end_matches('%').parse::<f32>().ok()).unwrap_or(0.0) / 100.0
}

fn read(detailed: bool) -> Audio {
    let sink = output(&["pactl", "get-default-sink"]).unwrap_or_default().trim().to_string();
    let source = output(&["pactl", "get-default-source"]).unwrap_or_default().trim().to_string();
    let sinks = list("sinks");
    let sources: Vec<Value> = list("sources").into_iter().filter(|s| !s["name"].as_str().unwrap_or("").ends_with(".monitor")).collect();
    let mut a = Audio { sink: sink.clone(), ..Default::default() };
    for s in &sinks {
        let name = s["name"].as_str().unwrap_or("");
        let id = s["index"].as_i64().unwrap_or(0) as i32;
        a.names.push((id, name.to_string()));
        if name == sink {
            a.volume = level(s);
            a.muted = s["mute"].as_bool().unwrap_or(false);
        }
        let icon = if name.contains("bluez") { "headphones" } else if name.contains("hdmi") { "tv" } else { "speaker" };
        a.sinks.push(Node { id, label: s["description"].as_str().unwrap_or(name).into(), icon: icon.into(), current: name == sink });
    }
    for s in &sources {
        let name = s["name"].as_str().unwrap_or("");
        let id = s["index"].as_i64().unwrap_or(0) as i32;
        a.names.push((id, name.to_string()));
        if name == source {
            a.mic_muted = s["mute"].as_bool().unwrap_or(false);
        }
        a.sources.push(Node { id, label: s["description"].as_str().unwrap_or(name).into(), icon: "mic".into(), current: name == source });
    }
    if detailed {
        for s in list("sink-inputs") {
            let p = &s["properties"];
            let name = p["application.name"].as_str().or(p["media.name"].as_str()).unwrap_or("?");
            a.streams.push(Stream { id: s["index"].as_i64().unwrap_or(0) as i32, name: name.to_uppercase().into(), volume: level(&s), muted: s["mute"].as_bool().unwrap_or(false) });
        }
    }
    a
}

fn refresh() {
    let detailed = DETAILED.with(|d| d.get());
    background(move || read(detailed), |a: Audio| {
        let (old_v, old_m, old_sink) = A.with(|o| { let o = o.borrow(); (o.volume, o.muted, o.sink.clone()) });
        let osd = SETTLED.with(|s| s.get()) && a.sink == old_sink && ((a.volume - old_v).abs() > 0.004 || a.muted != old_m);
        if a.sink != old_sink {
            settle(); // pas d'OSD au changement de sortie
        }
        let (v, m) = (a.volume, a.muted);
        A.with(|o| *o.borrow_mut() = a);
        push();
        if osd {
            crate::svc::power::osd("volume", v, m);
        }
    });
}

fn settle() {
    SETTLED.with(|s| s.set(false));
    let t = slint::Timer::default();
    t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(800), || SETTLED.with(|s| s.set(true)));
    TIMERS.with(|ts| { let mut ts = ts.borrow_mut(); ts.clear(); ts.push(t); });
}

pub fn start() {
    settle();
    refresh();
    std::thread::spawn(|| loop {
        let Ok(mut child) = crate::svc::tied(&mut Command::new("pactl")).arg("subscribe").stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return };
        let out = child.stdout.take().unwrap();
        let pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if (line.contains("sink") || line.contains("source") || line.contains("server")) && !pending.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let p = pending.clone();
                // Une rafale d'événements : une seule relecture.
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                    p.store(false, std::sync::atomic::Ordering::SeqCst);
                    main_thread(refresh);
                });
            }
        }
        let _ = child.wait();
        std::thread::sleep(std::time::Duration::from_secs(2));
    });
}

pub fn push() {
    let a = A.with(|a| a.borrow().clone());
    each(|u| {
        u.set_volume(a.volume);
        u.set_muted(a.muted);
        u.set_mic_muted(a.mic_muted);
        u.set_sinks(model(a.sinks.clone()));
        u.set_sources(model(a.sources.clone()));
        u.set_streams(model(a.streams.clone()));
    });
}

pub fn detailed(on: bool) {
    if DETAILED.with(|d| d.replace(on)) != on && on {
        refresh();
    }
}

pub fn set_volume(v: f32) {
    let v = v.clamp(0.0, 1.0);
    A.with(|a| { let mut a = a.borrow_mut(); a.volume = v; a.muted = false; });
    spawn(&["sh", "-c", &format!("pactl set-sink-mute @DEFAULT_SINK@ 0; pactl set-sink-volume @DEFAULT_SINK@ {}%", (v * 100.0).round())]);
    push();
}

pub fn step(d: f32) {
    set_volume(A.with(|a| a.borrow().volume) + d);
}

pub fn toggle_mute() {
    spawn(&["pactl", "set-sink-mute", "@DEFAULT_SINK@", "toggle"]);
}

pub fn wire(ui: &Ui) {
    ui.on_set_volume(set_volume);
    ui.on_toggle_mute(toggle_mute);
    ui.on_toggle_mic(|| spawn(&["pactl", "set-source-mute", "@DEFAULT_SOURCE@", "toggle"]));
    let name = |id: i32| A.with(|a| a.borrow().names.iter().find(|n| n.0 == id).map(|n| n.1.clone()));
    ui.on_sink(move |id| if let Some(n) = name(id) { spawn(&["pactl", "set-default-sink", &n]) });
    ui.on_source(move |id| if let Some(n) = name(id) { spawn(&["pactl", "set-default-source", &n]) });
    ui.on_stream_volume(|id, v| spawn(&["sh", "-c", &format!("pactl set-sink-input-mute {id} 0; pactl set-sink-input-volume {id} {}%", (v * 100.0).round())]));
    ui.on_stream_mute(|id| spawn(&["pactl", "set-sink-input-mute", &id.to_string(), "toggle"]));
}
