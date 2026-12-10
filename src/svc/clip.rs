//! L'historique du presse-papiers (cliphist) : taper filtre, Entrée recopie, Suppr efface.
use std::cell::RefCell;

use crate::shell::{close, each, model};
use crate::svc::{background, output, sh};
use crate::{Clip, Ui};

thread_local! {
    static ALL: RefCell<Vec<Clip>> = const { RefCell::new(Vec::new()) };
    static SHOWN: RefCell<Vec<Clip>> = const { RefCell::new(Vec::new()) };
}

pub fn load() {
    each(|u| { u.set_clips_loading(true); u.set_clips(model(Vec::new())); });
    background(|| output(&["cliphist", "list"]).unwrap_or_default(), |text| {
        let all: Vec<Clip> = text.lines().filter(|l| !l.is_empty()).take(200).filter_map(|l| {
            let (id, body) = l.split_once('\t')?;
            let img = body.strip_prefix("[[ binary data ").and_then(|b| b.strip_suffix(" ]]"));
            Some(Clip { id: id.into(), text: img.unwrap_or(body).split_whitespace().collect::<Vec<_>>().join(" ").into(), image: img.is_some() })
        }).collect();
        ALL.with(|a| *a.borrow_mut() = all);
        each(|u| u.set_clips_loading(false));
        filter("");
    });
}

fn filter(q: &str) {
    let q = q.to_lowercase();
    let shown: Vec<Clip> = ALL.with(|a| a.borrow().iter().filter(|c| q.is_empty() || c.text.to_lowercase().contains(&q)).cloned().collect());
    SHOWN.with(|s| *s.borrow_mut() = shown.clone());
    each(|u| u.set_clips(model(shown.clone())));
}

pub fn wire(ui: &Ui) {
    ui.on_clip_search(|q| filter(&q));
    ui.on_clip_pick(|i| {
        if let Some(c) = SHOWN.with(|s| s.borrow().get(i as usize).cloned()) {
            sh(&format!("cliphist decode {} | wl-copy", c.id));
            close();
        }
    });
    ui.on_clip_delete(|i| {
        if let Some(c) = SHOWN.with(|s| s.borrow().get(i as usize).cloned()) {
            sh(&format!("printf '%s\\t' '{}' | cliphist delete", c.id));
            ALL.with(|a| a.borrow_mut().retain(|x| x.id != c.id));
            filter("");
        }
    });
}
