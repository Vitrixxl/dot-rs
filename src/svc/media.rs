//! Ce qui joue (MPRIS par playerctl) : titre, artiste, pochette, lecture.
use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use crate::shell::each;
use crate::svc::{main_thread, spawn};
use crate::Ui;

#[derive(Clone, Default)]
struct Media {
    has: bool,
    playing: bool,
    title: String,
    artist: String,
    art: Option<String>,
}

thread_local! {
    static M: RefCell<Media> = RefCell::new(Media::default());
    static ART: RefCell<(String, Option<slint::Image>)> = RefCell::new((String::new(), None));
}

pub fn start() {
    std::thread::spawn(|| loop {
        let fmt = "{{status}}\t{{playerName}}\t{{title}}\t{{artist}}\t{{mpris:artUrl}}";
        let Ok(mut child) = crate::svc::tied(&mut Command::new("playerctl")).args(["-F", "metadata", "--format", fmt]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return };
        let out = child.stdout.take().unwrap();
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let f: Vec<&str> = line.split('\t').collect();
            let m = if f.len() < 5 || f[0].is_empty() {
                Media::default()
            } else {
                Media {
                    has: true,
                    playing: f[0] == "Playing",
                    title: if f[2].is_empty() { f[1].to_string() } else { f[2].to_string() },
                    artist: if f[3].is_empty() { f[1].to_uppercase() } else { f[3].to_uppercase() },
                    art: f[4].strip_prefix("file://").map(|p| percent_decode(p)),
                }
            };
            main_thread(move || {
                M.with(|c| *c.borrow_mut() = m);
                push();
            });
        }
        let _ = child.wait();
        main_thread(|| { M.with(|c| *c.borrow_mut() = Media::default()); push(); });
        std::thread::sleep(std::time::Duration::from_secs(3));
    });
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn push() {
    let m = M.with(|m| m.borrow().clone());
    // La pochette, chargée une fois par chemin.
    let art = m.art.as_ref().and_then(|p| {
        ART.with(|a| {
            let mut a = a.borrow_mut();
            if a.0 != *p {
                *a = (p.clone(), crate::icons::load(std::path::Path::new(p), 120).map(slint::Image::from_rgba8));
            }
            a.1.clone()
        })
    });
    crate::svc::spectrum::playing(m.playing);
    each(|u| {
        u.set_has_player(m.has);
        u.set_playing(m.playing);
        u.set_track(m.title.as_str().into());
        u.set_artist(m.artist.as_str().into());
        u.set_has_art(art.is_some());
        if let Some(a) = &art {
            u.set_art(a.clone());
        }
    });
}

pub fn wire(ui: &Ui) {
    ui.on_media(|a| match a.as_str() {
        "previous" => spawn(&["playerctl", "previous"]),
        "next" => spawn(&["playerctl", "next"]),
        _ => spawn(&["playerctl", "play-pause"]),
    });
}
