//! Les icônes du thème (applis, notifications, zone de notification), en pixels prêts pour Slint.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use slint::{Rgba8Pixel, SharedPixelBuffer};

pub type Pixels = SharedPixelBuffer<Rgba8Pixel>;

fn roots() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let mut r = vec![home.join(".local/share/icons"), home.join(".icons")];
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    r.extend(dirs.split(':').map(|d| Path::new(d).join("icons")));
    r
}

/// Le fichier d'une icône par son nom (ou son chemin), en préférant le 48 px puis le vectoriel.
pub fn find(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if name.starts_with('/') {
        return Path::new(name).exists().then(|| name.into());
    }
    static CACHE: OnceLock<Mutex<HashMap<String, Option<PathBuf>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(p) = cache.lock().unwrap().get(name) {
        return p.clone();
    }
    let themes = ["hicolor", "Adwaita", "breeze", "breeze-dark", "AdwaitaLegacy"];
    let sizes = ["48x48", "scalable", "64x64", "128x128", "256x256", "32x32", "512x512", "24x24", "16x16"];
    let mut found = None;
    'outer: for root in roots() {
        for t in themes {
            for s in sizes {
                for cat in ["apps", "status", "devices", "places", "mimetypes", "actions", "categories", "panel"] {
                    for ext in ["png", "svg"] {
                        let p = root.join(t).join(s).join(cat).join(format!("{name}.{ext}"));
                        if p.exists() {
                            found = Some(p);
                            break 'outer;
                        }
                    }
                }
            }
        }
    }
    if found.is_none() {
        for ext in ["png", "svg", "xpm"] {
            let p = Path::new("/usr/share/pixmaps").join(format!("{name}.{ext}"));
            if p.exists() {
                found = Some(p);
                break;
            }
        }
    }
    cache.lock().unwrap().insert(name.to_string(), found.clone());
    found
}

/// L'image d'un fichier, au carré de `size` pixels.
pub fn load(path: &Path, size: u32) -> Option<Pixels> {
    let rgba = if path.extension().is_some_and(|e| e == "svg") {
        let data = std::fs::read(path).ok()?;
        let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default()).ok()?;
        let mut pix = resvg::tiny_skia::Pixmap::new(size, size)?;
        let s = tree.size();
        let k = size as f32 / s.width().max(s.height());
        resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(k, k), &mut pix.as_mut());
        // tiny-skia est prémultiplié ; Slint veut du RGBA droit.
        let mut px = pix.take();
        for c in px.chunks_exact_mut(4) {
            let a = c[3] as u32;
            if a > 0 && a < 255 {
                for v in &mut c[..3] {
                    *v = ((*v as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        image::RgbaImage::from_raw(size, size, px)?
    } else {
        image::open(path).ok()?.resize(size, size, image::imageops::FilterType::Triangle).to_rgba8()
    };
    Some(SharedPixelBuffer::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height()))
}

/// La même, en niveaux de gris (le lanceur : en couleur seulement l'appli choisie).
pub fn gray(p: &Pixels) -> Pixels {
    let mut out = p.clone();
    for px in out.make_mut_slice() {
        let l = (px.r as u32 * 30 + px.g as u32 * 59 + px.b as u32 * 11) / 100;
        let l = (l * 9 / 10) as u8;
        px.r = l;
        px.g = l;
        px.b = l;
    }
    out
}
