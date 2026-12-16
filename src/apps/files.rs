//! Files : le dossier, la recherche (fd), et ce qu'on fait des fichiers. Lister et chercher se font
//! ici, en fil (la relecture toutes les 3 s ne lance pas Python) ; files.py garde les endroits,
//! la corbeille, renommer, créer et coller.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use slint::platform::Key;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::{FileRow, Files, FilesWindow, MenuAction, Place};

#[derive(Clone, PartialEq)]
struct Entry {
    name: String,
    path: String,
    dir: bool,
    size: u64,
    mtime: i64,
    icon: &'static str,
    image: bool,
}

#[derive(Default)]
struct St {
    ui: slint::Weak<FilesWindow>,
    home: String,
    dir: String,
    items: Vec<Entry>,
    results: Vec<Entry>,
    back: Vec<String>,
    forward: Vec<String>,
    error: String,
    sel: HashSet<String>,
    cur: usize,
    anchor: usize,
    query: String,
    everywhere: bool,
    searching: bool,
    hidden: bool,
    grid: bool,
    clip_mode: &'static str,
    clip: Vec<String>,
    menu_row: Option<Entry>,
    model: Rc<VecModel<FileRow>>,
    thumbs: HashMap<String, slint::Image>,
    pending: HashSet<String>,
    /// La première case visible et combien le sont.
    view: (usize, usize),
    look: slint::Timer,
    hush: slint::Timer,
    /// Une case déjà choisie vient d'être pressée : le choix ne se réduit à elle qu'au relâchement,
    /// pour pouvoir glisser le tout.
    settle: Option<usize>,
    /// Fait défiler la liste quand un glisser en touche le bord.
    edge: slint::Timer,
    /// L'archive en train de sortir, dite dans le pied.
    extracting: String,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}
/// Change à chaque dossier ou recherche : les fils d'avant se taisent.
static GEN: AtomicU64 = AtomicU64::new(0);

fn with<R>(f: impl FnOnce(&mut St, &FilesWindow) -> R) -> Option<R> {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let ui = s.ui.upgrade()?;
        Some(f(&mut s, &ui))
    })
}

pub fn open() -> FilesWindow {
    let ui = super::toplevel("files", (640, 400), || FilesWindow::new().unwrap());
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    let (hidden, grid) = load_state();
    let model = Rc::new(VecModel::default());
    let f = ui.global::<Files>();
    f.set_rows(ModelRc::from(model.clone()));
    f.set_hidden(hidden);
    f.set_grid(grid);
    ST.with(|s| {
        *s.borrow_mut() = St { ui: ui.as_weak(), home: home.clone(), dir: home, hidden, grid, model, view: (0, 64), ..Default::default() }
    });
    wire(&f);
    py(vec!["places".into()], |v| {
        with(|_, ui| {
            let places: Vec<Place> = v.as_array().into_iter().flatten().map(|p| Place {
                name: js(p, "name").into(),
                path: js(p, "path").into(),
                icon: js(p, "icon").into(),
            }).collect();
            ui.global::<Files>().set_places(ModelRc::new(VecModel::from(places)));
        });
    });
    with(|s, ui| {
        bar(s, ui);
        load(s, None);
    });
    ui.invoke_focus_list();
    ui
}

fn wire(f: &Files) {
    f.on_go(|p| { with(|s, ui| go(s, ui, &p, false, None)); });
    f.on_go_back(|| { with(go_back); });
    f.on_go_forward(|| { with(go_forward); });
    f.on_up(|| { with(up); });
    f.on_refresh(|| { with(|s, _| refresh(s)); });
    f.on_click(|i, ctrl, shift| { with(|s, ui| click(s, ui, i, ctrl, shift)); });
    f.on_released(|| { with(|s, ui| if let Some(i) = s.settle { click(s, ui, i as i32, false, false) }); });
    f.on_activate(|i| { with(|s, ui| if let Some(r) = rows(s).get(i as usize).cloned() { open_entry(s, ui, &r) }); });
    f.on_key(|t, ctrl, shift, alt, cols, page| { with(|s, ui| key(s, ui, &t, ctrl, shift, alt, cols.max(1), page.max(1))).unwrap_or(0) });
    f.on_view(|first, n| {
        with(|s, _| {
            s.view = (first.max(0) as usize, n.max(1) as usize);
            want_thumbs(s);
        });
    });
    f.on_query_edited(|q| { with(|s, ui| query_changed(s, ui, &q)); });
    f.on_toggle_scope(|| {
        with(|s, ui| {
            s.everywhere = !s.everywhere;
            if !s.query.is_empty() {
                s.results.clear();
                s.searching = true;
                s.look.restart();
                rebuild(s, ui);
            }
            bar(s, ui);
        });
    });
    f.on_toggle_hidden(|| { with(toggle_hidden); });
    f.on_toggle_grid(|| {
        with(|s, ui| {
            s.grid = !s.grid;
            ui.global::<Files>().set_grid(s.grid);
            save_state(s);
        });
        later(|ui| ui.invoke_show_cur());
    });
    f.on_mkdir(|| { with(|s, _| mkdir(s)); });
    f.on_terminal(|| { with(|s, _| detach(&["foot", "--working-directory", &s.dir])); });
    f.on_quit(|| {
        // Pas depuis le rappel lui-même : la fenêtre serait détruite sous nos pieds.
        slint::Timer::single_shot(std::time::Duration::ZERO, || {
            if let Some(ui) = ST.with(|s| s.borrow().ui.upgrade()) {
                let _ = ui.hide();
            }
            super::closed("files");
        });
    });
    f.on_rename(|path, name| { with(|s, ui| rename(s, ui, &path, &name)); });
    f.on_open_menu(|i| { with(|s, ui| open_menu(s, ui, i)); });
    f.on_menu_run(|id| { with(|s, ui| menu_run(s, ui, &id)); });
    f.on_drag_data(|path| {
        let mut d = slint::DataTransfer::default();
        d.set_file_paths([PathBuf::from(path.as_str())]);
        d
    });
    f.on_drag_out(|path| {
        // Une case choisie qu'on glisse emporte tout le choix.
        let paths = with(|s, _| if s.sel.contains(path.as_str()) { picked(s).iter().map(|e| e.path.clone()).collect() } else { vec![path.to_string()] });
        crate::drag::start(paths.unwrap_or_default());
        with(|s, _| {
            s.settle = None;
            s.edge.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(16), edge);
        });
    });
    f.on_dropped(|dest, data| {
        let Ok(dragged) = data.file_paths() else { return };
        let dragged: Vec<String> = dragged.map(|p| p.to_string_lossy().into_owned()).collect();
        with(|s, _| {
            // Une case choisie qu'on glisse emporte tout le choix.
            let paths = if dragged.iter().any(|p| s.sel.contains(p)) { picked(s).iter().map(|e| e.path.clone()).collect() } else { dragged };
            let dest = if dest.is_empty() { s.dir.clone() } else { dest.to_string() };
            if paths.iter().all(|p| parent(p) == dest) {
                return; // déjà ici
            }
            put(s, "move", paths, Some(dest));
        });
    });
}

/// La molette se tait pendant un glisser : près du haut ou du bas de la liste, elle défile seule.
fn edge() {
    let Some(ui) = ST.with(|s| s.borrow().ui.upgrade()) else { return };
    let Some((x, y)) = crate::drag::at() else {
        with(|s, _| s.edge.stop());
        return;
    };
    if ui.invoke_drag_scroll(x, y) {
        // La liste a bougé sous une souris immobile : Slint doit revoir quel dossier est dessous.
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x, y) });
    }
}

// ── Disque ──────────────────────────────────────────────────────────────────

fn js<'a>(v: &'a serde_json::Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

/// files.py en fil ; la réponse (JSON) revient dans la boucle.
fn py(args: Vec<String>, done: impl FnOnce(serde_json::Value) + Send + 'static) {
    std::thread::spawn(move || {
        let out = Command::new("python3").arg(super::backend("files.py")).args(&args).output();
        let v = out.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or(serde_json::Value::Null);
        let _ = slint::invoke_from_event_loop(move || done(v));
    });
}

/// Lance sans attendre (xdg-open, foot…) ; le fil ramasse le processus.
fn detach(cmd: &[&str]) {
    if let Ok(mut c) = Command::new(cmd[0]).args(&cmd[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        std::thread::spawn(move || c.wait());
    }
}

fn pipe(cmd: &[&str], input: String) {
    if let Ok(mut c) = Command::new(cmd[0]).args(&cmd[1..]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        std::thread::spawn(move || {
            if let Some(mut i) = c.stdin.take() {
                let _ = i.write_all(input.as_bytes());
            }
            c.wait()
        });
    }
}

const KINDS: &[(&[&str], &str)] = &[
    (&["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "tif", "tiff", "ico", "heic", "heif", "avif", "jxl", "xcf", "psd"], "image"),
    (&["mp4", "mkv", "webm", "avi", "mov", "m4v", "wmv", "flv", "mpg", "mpeg", "ogv", "3gp"], "movie"),
    (&["mp3", "flac", "ogg", "oga", "wav", "m4a", "opus", "aac", "wma", "mid", "midi", "aiff"], "music_note"),
    (&["pdf"], "picture_as_pdf"),
    (&["zip", "tar", "gz", "xz", "zst", "7z", "rar", "bz2", "tgz"], "folder_zip"),
    (&["py", "js", "ts", "tsx", "jsx", "rs", "go", "c", "h", "cpp", "java", "kt", "qml", "lua", "json", "toml", "yaml", "yml",
       "html", "css", "xml", "sql", "svelte", "vue", "slint"], "code"),
    (&["sh", "fish", "bash", "zsh"], "terminal"),
    (&["md", "txt", "log", "err", "csv", "org", "rst"], "description"),
    (&["apk", "appimage", "deb", "rpm", "exe", "msi"], "deployed_code"),
    (&["iso", "img"], "album"),
    (&["doc", "docx", "odt", "rtf"], "article"),
    (&["xls", "xlsx", "ods"], "table_chart"),
    (&["ppt", "pptx", "odp", "key"], "slideshow"),
    (&["ttf", "otf", "woff", "woff2"], "font_download"),
];
const FOLDERS: &[(&str, &str)] = &[
    ("Desktop", "desktop_windows"), ("Documents", "folder_open"), ("Downloads", "download"), ("Pictures", "photo_library"),
    ("Videos", "video_library"), ("Music", "library_music"), ("Public", "share"), ("Templates", "draft"), ("dev", "code"),
    ("Projects", "code"), ("dotfiles", "settings"),
];
const THUMBS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp"];
/// Ce que le crate image ne lit pas : vipsthumbnail (photos HEIF) ou ffmpegthumbnailer (vidéos), mis en cache.
const PHOTOS: &[&str] = &["heic", "heif", "avif"];
const VIDEOS: &[&str] = &["mov", "mp4", "m4v", "mkv", "webm", "avi", "3gp"];

fn ext_of(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 => name[i + 1..].to_lowercase(),
        _ => String::new(),
    }
}

/// Un fichier ; rien si on ne peut le lire (lien cassé…), comme files.py.
fn entry(p: &Path, home: &str) -> Option<Entry> {
    let md = std::fs::metadata(p).ok()?;
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
    let dir = md.is_dir();
    let ext = ext_of(&name);
    let icon = if dir {
        let at_home = p.parent().is_some_and(|d| d == Path::new(home));
        FOLDERS.iter().find(|(n, _)| at_home && *n == name).map_or("folder", |f| f.1)
    } else {
        KINDS.iter().find(|(e, _)| e.contains(&ext.as_str())).map_or("draft", |k| k.1)
    };
    let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
    Some(Entry {
        path: p.to_string_lossy().into_owned(),
        image: !dir && [THUMBS, PHOTOS, VIDEOS].iter().any(|l| l.contains(&ext.as_str())),
        size: if dir { 0 } else { md.len() },
        name,
        dir,
        mtime,
        icon,
    })
}

fn ordered(mut v: Vec<Entry>) -> Vec<Entry> {
    v.sort_by_cached_key(|e| (!e.dir, e.name.to_lowercase()));
    v
}

fn list(dir: &str, hidden: bool, home: &str) -> Result<Vec<Entry>, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| e.to_string().split(" (os error").next().unwrap_or_default().to_string())?;
    let v = rd
        .flatten()
        .filter(|e| hidden || !e.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|e| entry(&e.path(), home))
        .collect();
    Ok(ordered(v))
}

fn search(q: &str, root: &str, hidden: bool, home: &str) -> Vec<Entry> {
    let mut args = vec!["-i", "-F", "--absolute-path", "--max-results", "400", "--one-file-system"];
    if hidden {
        args.push("-H");
    }
    if root == "/" {
        // Tout le disque : les dossiers montés à part (/home) aussi.
        args.extend(["--exclude", "/proc", "--exclude", "/sys"]);
    }
    let fd = |at: &str| -> Vec<String> {
        Command::new("fd").args(&args).args(["--", q, at]).stderr(Stdio::null()).output()
            .map(|o| String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim_end_matches('/').to_string()).collect())
            .unwrap_or_default()
    };
    let mut found = fd(root);
    if root == "/" && !found.iter().any(|f| f.starts_with(home)) {
        found.extend(fd(home));
    }
    let mut seen = HashSet::new();
    found.retain(|f| seen.insert(f.clone()));
    let mut v: Vec<Entry> = found.iter().filter_map(|f| entry(Path::new(f), home)).collect();
    // Les fichiers de l'utilisateur avant ceux du système, puis les noms qui commencent par la recherche, puis les moins profonds.
    let ql = q.to_lowercase();
    let mine = format!("{home}/");
    v.sort_by_cached_key(|e| {
        let n = e.name.to_lowercase();
        (!e.path.starts_with(&mine), !n.starts_with(&ql), e.path.matches('/').count(), n)
    });
    v
}

/// Une vignette, recadrée pour remplir 192×144, comme la version QML (assez pour la grille comme pour la liste).
fn thumb(path: &str, key: &str) -> Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>> {
    let ext = ext_of(path);
    let img = if PHOTOS.contains(&ext.as_str()) || VIDEOS.contains(&ext.as_str()) {
        image::open(external(path, key, VIDEOS.contains(&ext.as_str()))?).ok()?
    } else {
        if std::fs::metadata(path).ok()?.len() > 60 << 20 {
            return None;
        }
        image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?
    };
    let t = img.resize_to_fill(192, 144, image::imageops::FilterType::Triangle).to_rgba8();
    Some(slint::SharedPixelBuffer::clone_from_slice(t.as_raw(), t.width(), t.height()))
}

/// Une vignette faite par un outil externe, gardée dans ~/.cache/dot/thumbs (la clé porte la date du fichier).
// ponytail: le cache ne se vide jamais ; le purger par date si sa taille gêne.
fn external(path: &str, key: &str, video: bool) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    let id = h.finish();
    let dir = std::env::var("XDG_CACHE_HOME").map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache")).join("dot/thumbs");
    let out = dir.join(format!("{id:016x}.png"));
    if out.exists() {
        return Some(out);
    }
    std::fs::create_dir_all(&dir).ok()?;
    let tmp = dir.join(format!("{id:016x}.tmp.png"));
    let mut cmd = Command::new(if video { "ffmpegthumbnailer" } else { "vipsthumbnail" });
    if video {
        cmd.args(["-s", "384", "-i", path, "-o"]);
    } else {
        cmd.args(["-s", "384", path, "-o"]);
    }
    let ok = cmd.arg(&tmp).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    (ok && std::fs::rename(&tmp, &out).is_ok()).then_some(out)
}

/// Les vignettes des cases en vue, et d'un demi-écran autour : un dossier de 2000 photos n'en décode
/// qu'une poignée. Passé 120, celles qui sont loin sont oubliées (modèle compris : c'est lui qui les tient).
fn want_thumbs(s: &mut St) {
    let (first, n) = s.view;
    let (lo, hi) = (first.saturating_sub(n / 2), (first + n + n / 2).min(rows(s).len()));
    let near: Vec<String> = rows(s).get(lo..hi).unwrap_or(&[]).iter().filter(|e| e.image).map(thumb_key).collect();
    if s.thumbs.len() > 120 {
        s.thumbs.retain(|k, _| near.contains(k));
        for i in 0..s.model.row_count() {
            let mut r = s.model.row_data(i).unwrap();
            if r.has_thumb && !(lo..hi).contains(&i) {
                r.has_thumb = false;
                r.thumb = Default::default();
                s.model.set_row_data(i, r);
            }
        }
    }
    let paths: Vec<String> = near.into_iter().filter(|k| !s.thumbs.contains_key(k) && !s.pending.contains(k)).collect();
    if paths.is_empty() {
        return;
    }
    s.pending.extend(paths.iter().cloned());
    let generation = GEN.load(Ordering::Relaxed);
    // Une image décodée (10 Mo pour une capture) doit retourner au système dès qu'elle est réduite :
    // sans seuil fixe, glibc le relève après le premier free et l'arène du fil gonfle de 30 Mo.
    unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, 1 << 20) };
    // Quatre à la fois : une vidéo sur un disque USB prend près de deux secondes.
    let queue = std::sync::Arc::new(std::sync::Mutex::new(paths.into_iter()));
    for _ in 0..4 {
        let queue = queue.clone();
        std::thread::spawn(move || {
            while let Some(k) = { let next = queue.lock().unwrap().next(); next } {
                if GEN.load(Ordering::Relaxed) != generation {
                    break;
                }
                let path = k.rsplit_once('\n').map_or(k.as_str(), |x| x.0).to_string();
                let buf = thumb(&path, &k);
                let _ = slint::invoke_from_event_loop(move || {
                    with(|s, _| {
                        s.pending.remove(&k);
                        let img = buf.map(slint::Image::from_rgba8).unwrap_or_default();
                        s.thumbs.insert(k, img.clone());
                        for i in 0..s.model.row_count() {
                            let mut r = s.model.row_data(i).unwrap();
                            if r.path == path {
                                r.has_thumb = img.size().width > 0;
                                r.thumb = img.clone();
                                s.model.set_row_data(i, r);
                            }
                        }
                    });
                });
            }
            // Les grandes images décodées laissent des arènes pleines de vide : les rendre au système.
            unsafe { libc::malloc_trim(0) };
        });
    }
}

/// Le chemin et la date : un fichier modifié refait sa vignette.
fn thumb_key(e: &Entry) -> String {
    format!("{}\n{}", e.path, e.mtime)
}

// ── Réglages ────────────────────────────────────────────────────────────────

fn state_path() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME").map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state"));
    base.join("dot/files.json")
}

fn load_state() -> (bool, bool) {
    let v: serde_json::Value = std::fs::read(state_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    (v["hidden"].as_bool().unwrap_or(false), v["grid"].as_bool().unwrap_or(true))
}

fn save_state(s: &St) {
    let p = state_path();
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let _ = std::fs::write(p, serde_json::json!({ "hidden": s.hidden, "grid": s.grid }).to_string());
}

// ── Le dossier ──────────────────────────────────────────────────────────────

fn in_search(s: &St) -> bool {
    !s.query.is_empty()
}

fn rows(s: &St) -> &Vec<Entry> {
    if in_search(s) { &s.results } else { &s.items }
}

fn picked(s: &St) -> Vec<Entry> {
    rows(s).iter().filter(|e| s.sel.contains(&e.path)).cloned().collect()
}

/// Le choix, sinon la case du clavier.
fn targets(s: &St) -> Vec<Entry> {
    let p = picked(s);
    if !p.is_empty() { p } else { rows(s).get(s.cur).cloned().into_iter().collect() }
}

fn parent(p: &str) -> String {
    match p.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => p[..i].into(),
    }
}

fn load(s: &mut St, keep: Option<String>) {
    let (dir, hidden, home) = (s.dir.clone(), s.hidden, s.home.clone());
    std::thread::spawn(move || {
        let out = list(&dir, hidden, &home);
        let _ = slint::invoke_from_event_loop(move || {
            with(|s, ui| loaded(s, ui, &dir, out, keep));
        });
    });
}

fn loaded(s: &mut St, ui: &FilesWindow, dir: &str, out: Result<Vec<Entry>, String>, keep: Option<String>) {
    if dir != s.dir {
        return;
    }
    let (items, error) = match out {
        Ok(v) => (v, String::new()),
        Err(e) => (Vec::new(), e),
    };
    // Rien n'a bougé : ne pas toucher au modèle (la relecture tourne toutes les 3 s).
    if keep.is_none() && items == s.items && error == s.error {
        return;
    }
    s.error = error;
    let before = rows(s).get(s.cur).map(|e| e.path.clone());
    s.items = items;
    if !in_search(s) {
        let want = keep.as_ref().or(before.as_ref());
        let i = want.and_then(|w| s.items.iter().position(|e| &e.path == w));
        s.cur = i.unwrap_or(s.cur).min(s.items.len().saturating_sub(1));
        if let Some(k) = keep {
            s.sel = HashSet::from([k]);
        }
        s.anchor = s.cur;
        rebuild(s, ui);
        later(|ui| ui.invoke_show_cur());
    }
}

fn refresh(s: &mut St) {
    if in_search(s) {
        s.look.restart();
    } else {
        load(s, None);
    }
}

fn go(s: &mut St, ui: &FilesWindow, path: &str, no_history: bool, select: Option<String>) {
    let mut path = path.trim().to_string();
    if path.is_empty() {
        return;
    }
    if path == "~" || path.starts_with("~/") {
        path = format!("{}{}", s.home, &path[1..]);
    }
    while path.len() > 1 && path.ends_with('/') {
        path.pop();
    }
    // Un fichier : son dossier, le fichier sélectionné.
    let mut select = select;
    if Path::new(&path).is_file() {
        if let Some(parent) = Path::new(&path).parent().map(|p| p.to_string_lossy().into_owned()) {
            select = Some(std::mem::replace(&mut path, if parent.is_empty() { "/".into() } else { parent }));
        }
    }
    if path != s.dir && !no_history {
        s.back.push(s.dir.clone());
        s.forward.clear();
    }
    GEN.fetch_add(1, Ordering::Relaxed);
    s.dir = path;
    s.query.clear();
    s.results.clear();
    s.searching = false;
    s.sel.clear();
    s.cur = 0;
    s.anchor = 0;
    s.items.clear();
    s.thumbs.clear();
    s.pending.clear();
    s.error.clear();
    let f = ui.global::<Files>();
    f.set_query("".into());
    f.set_renaming("".into());
    rebuild(s, ui);
    bar(s, ui);
    load(s, select);
    later(|ui| {
        ui.invoke_focus_list();
        ui.invoke_show_cur();
    });
}

fn go_back(s: &mut St, ui: &FilesWindow) {
    let Some(d) = s.back.pop() else { return };
    let from = s.dir.clone();
    s.forward.push(from.clone());
    go(s, ui, &d, true, Some(from));
}

fn go_forward(s: &mut St, ui: &FilesWindow) {
    let Some(d) = s.forward.pop() else { return };
    s.back.push(s.dir.clone());
    go(s, ui, &d, true, None);
}

fn up(s: &mut St, ui: &FilesWindow) {
    if s.dir != "/" {
        let from = s.dir.clone();
        go(s, ui, &parent(&from), false, Some(from));
    }
}

fn toggle_hidden(s: &mut St, ui: &FilesWindow) {
    s.hidden = !s.hidden;
    ui.global::<Files>().set_hidden(s.hidden);
    save_state(s);
    refresh(s);
}

fn open_entry(s: &mut St, ui: &FilesWindow, e: &Entry) {
    if e.dir {
        go(s, ui, &e.path, false, None);
    } else {
        detach(&["xdg-open", &e.path]);
    }
}

fn reveal(s: &mut St, ui: &FilesWindow, e: &Entry) {
    go(s, ui, &parent(&e.path), false, Some(e.path.clone()));
}

/// Un message en rouge dans le pied, qui s'en va seul.
fn say(s: &mut St, ui: &FilesWindow, msg: &str) {
    s.error = msg.to_string();
    if !msg.is_empty() {
        s.hush.start(slint::TimerMode::SingleShot, std::time::Duration::from_secs(4), || {
            with(|s, ui| {
                s.error.clear();
                status(s, ui);
            });
        });
    }
    status(s, ui);
}

fn trash(s: &mut St) {
    let ps: Vec<String> = targets(s).into_iter().map(|e| e.path).collect();
    if ps.is_empty() {
        return;
    }
    py([vec!["trash".into()], ps].concat(), |v| {
        with(|s, ui| {
            say(s, ui, js(&v, "error"));
            refresh(s);
        });
    });
}

fn uri(p: &str) -> String {
    // Comme encodeURIComponent, morceau par morceau.
    let mut out = String::from("file://");
    for b in p.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn unuri(u: &str) -> String {
    let b = u.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(x) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("-"), 16) {
                out.push(x);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn copy(s: &mut St, ui: &FilesWindow, cut: bool) {
    let ps: Vec<String> = targets(s).into_iter().map(|e| e.path).collect();
    if ps.is_empty() {
        return;
    }
    // Aussi pour les autres apps : un navigateur ou Thunar collent ces fichiers.
    pipe(&["wl-copy", "-t", "text/uri-list"], ps.iter().map(|p| uri(p) + "\r\n").collect());
    s.clip_mode = if cut { "move" } else { "copy" };
    s.clip = ps;
    flags(s, ui);
}

fn paste(_: &mut St) {
    std::thread::spawn(|| {
        let out = Command::new("wl-paste").args(["-n", "-t", "text/uri-list"]).stderr(Stdio::null()).output();
        let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let _ = slint::invoke_from_event_loop(move || {
            with(|s, ui| {
                let ps: Vec<String> = text.lines().map(str::trim).filter(|l| l.starts_with("file://")).map(|l| unuri(&l[7..])).collect();
                let paths = if ps.is_empty() { s.clip.clone() } else { ps };
                if paths.is_empty() {
                    return;
                }
                let same = s.clip_mode == "move" && paths == s.clip;
                if same {
                    s.clip_mode = "";
                    s.clip.clear();
                    flags(s, ui);
                }
                put(s, if same { "move" } else { "copy" }, paths, None);
            });
        });
    });
}

fn put(s: &mut St, mode: &str, paths: Vec<String>, dest: Option<String>) {
    let dest = dest.unwrap_or_else(|| s.dir.clone());
    py([vec!["paste".into(), mode.into(), dest], paths].concat(), |v| {
        with(|s, ui| {
            say(s, ui, js(&v, "error"));
            let last = v["paths"].as_array().and_then(|a| a.last()).and_then(|x| x.as_str()).map(String::from);
            match last {
                Some(p) if !in_search(s) => load(s, Some(p)),
                _ => refresh(s),
            }
        });
    });
}

fn is_archive(e: &Entry) -> bool {
    !e.dir && e.icon == "folder_zip"
}

/// Les archives choisies sortent à côté d'elles.
fn extract(s: &mut St, ui: &FilesWindow) {
    let ps: Vec<String> = targets(s).iter().filter(|e| is_archive(e)).map(|e| e.path.clone()).collect();
    if ps.is_empty() || !s.extracting.is_empty() {
        return;
    }
    s.extracting = if ps.len() == 1 { ps[0].rsplit('/').next().unwrap_or("").into() } else { format!("{} archives", ps.len()) };
    status(s, ui);
    let (dir, query) = (s.dir.clone(), s.query.clone());
    py([vec!["extract".into()], ps].concat(), move |v| {
        with(|s, ui| {
            s.extracting.clear();
            // Le résultat, sélectionné ; sauf si l'on est parti voir ailleurs entre-temps.
            let last = v["paths"].as_array().and_then(|a| a.last()).and_then(|x| x.as_str()).map(String::from);
            match last {
                Some(p) if s.dir == dir && s.query == query => {
                    if in_search(s) || parent(&p) != s.dir {
                        go(s, ui, &parent(&p), false, Some(p));
                    } else {
                        load(s, Some(p));
                    }
                }
                _ => refresh(s),
            }
            say(s, ui, if v.is_null() { "Extraction failed" } else { js(&v, "error") });
        });
    });
}

fn mkdir(s: &mut St) {
    py(vec!["mkdir".into(), s.dir.clone()], |v| {
        let Some(p) = v.as_str().map(String::from) else { return };
        with(|s, ui| {
            load(s, Some(p.clone()));
            set_renaming(s, ui, &p, true);
        });
    });
}

fn set_renaming(_: &mut St, ui: &FilesWindow, path: &str, dir: bool) {
    let name = path.rsplit('/').next().unwrap_or("");
    let end = if dir { name.len() } else { name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len()) };
    let f = ui.global::<Files>();
    f.set_rename_sel(end as i32);
    f.set_renaming(path.into());
}

fn rename(_: &mut St, ui: &FilesWindow, path: &str, name: &str) {
    ui.global::<Files>().set_renaming("".into());
    let name = name.trim();
    if name.is_empty() || name == path.rsplit('/').next().unwrap_or("") {
        return;
    }
    py(vec!["rename".into(), path.into(), name.into()], |v| {
        with(|s, ui| {
            say(s, ui, js(&v, "error"));
            load(s, Some(js(&v, "path").into()));
        });
    });
}

// ── Sélection ───────────────────────────────────────────────────────────────

fn mv(s: &mut St, ui: &FilesWindow, n: i64, extend: bool) {
    let len = rows(s).len();
    if len == 0 {
        return;
    }
    s.cur = (s.cur as i64 + n).clamp(0, len as i64 - 1) as usize;
    if extend {
        let (a, b) = (s.anchor.min(s.cur), s.anchor.max(s.cur));
        s.sel = rows(s)[a..=b].iter().map(|e| e.path.clone()).collect();
    } else {
        s.anchor = s.cur;
        s.sel.clear();
    }
    flags(s, ui);
}

fn click(s: &mut St, ui: &FilesWindow, i: i32, ctrl: bool, shift: bool) {
    if i < 0 {
        s.sel.clear();
        flags(s, ui);
        return;
    }
    let i = i as usize;
    let Some(p) = rows(s).get(i).map(|e| e.path.clone()) else { return };
    let again = s.settle.take() == Some(i);
    if !ctrl && !shift && !again && s.sel.len() > 1 && s.sel.contains(&p) {
        s.settle = Some(i);
    } else if ctrl {
        if !s.sel.remove(&p) {
            s.sel.insert(p);
        }
        s.anchor = i;
    } else if shift {
        s.cur = i;
        return mv(s, ui, 0, true);
    } else {
        s.sel = HashSet::from([p]);
        s.anchor = i;
    }
    s.cur = i;
    flags(s, ui);
}

#[allow(clippy::too_many_arguments)]
fn key(s: &mut St, ui: &FilesWindow, t: &str, ctrl: bool, shift: bool, alt: bool, cols: i32, page: i32) -> i32 {
    let k = |key: Key| t == SharedString::from(key).as_str();
    let blocks = s.grid && !in_search(s);
    let len = rows(s).len() as i64;
    let (cols, page) = (cols as i64, page as i64);
    if k(Key::DownArrow) {
        mv(s, ui, cols, shift);
    } else if k(Key::UpArrow) {
        mv(s, ui, -cols, shift);
    } else if k(Key::RightArrow) && blocks {
        mv(s, ui, 1, shift);
    } else if k(Key::LeftArrow) && blocks {
        mv(s, ui, -1, shift);
    } else if k(Key::PageDown) {
        mv(s, ui, page, shift);
    } else if k(Key::PageUp) {
        mv(s, ui, -page, shift);
    } else if k(Key::Home) {
        mv(s, ui, -len, shift);
    } else if k(Key::End) {
        mv(s, ui, len, shift);
    } else if k(Key::Return) {
        let t = targets(s);
        if t.len() == 1 {
            open_entry(s, ui, &t[0]);
        } else {
            t.iter().filter(|e| !e.dir).for_each(|e| detach(&["xdg-open", &e.path]));
        }
    } else if k(Key::Backspace) {
        if in_search(s) {
            let mut q = ui.global::<Files>().get_query().to_string();
            q.pop();
            ui.global::<Files>().set_query(q.as_str().into());
            query_changed(s, ui, &q);
        } else {
            up(s, ui);
        }
    } else if k(Key::Delete) {
        trash(s);
    } else if k(Key::F2) {
        let t = targets(s);
        if t.len() == 1 && !in_search(s) {
            set_renaming(s, ui, &t[0].path, t[0].dir);
        }
    } else if k(Key::Escape) {
        if in_search(s) {
            ui.global::<Files>().set_query("".into());
            query_changed(s, ui, "");
        } else {
            s.sel.clear();
            flags(s, ui);
        }
    } else if ctrl && t == "a" {
        s.sel = rows(s).iter().map(|e| e.path.clone()).collect();
        flags(s, ui);
    } else if ctrl && t == "c" {
        copy(s, ui, false);
    } else if ctrl && t == "x" {
        copy(s, ui, true);
    } else if ctrl && t == "v" {
        paste(s);
    } else {
        // Taper un nom le cherche ; les autres touches (flèches en liste, Tab…) passent.
        let mut ch = t.chars();
        let printable = matches!((ch.next(), ch.next()), (Some(c), None) if c > ' ' && c != '\x7f' && !('\u{f700}'..='\u{f8ff}').contains(&c));
        return if printable && !ctrl && !alt { 2 } else if t == " " { 1 } else { 0 };
    }
    1
}

fn query_changed(s: &mut St, ui: &FilesWindow, q: &str) {
    let q = q.trim().to_string();
    if q == s.query {
        return;
    }
    GEN.fetch_add(1, Ordering::Relaxed);
    s.query = q;
    s.results.clear();
    s.cur = 0;
    s.sel.clear();
    if in_search(s) {
        s.searching = true;
        s.look.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(220), look);
    } else {
        s.searching = false;
        s.look.stop();
    }
    rebuild(s, ui);
    bar(s, ui);
    later(|ui| ui.invoke_show_cur());
}

/// La recherche, un peu après la dernière touche.
fn look() {
    with(|s, ui| {
        let (q, at, hidden, home) = (s.query.clone(), place(s), s.hidden, s.home.clone());
        s.searching = true;
        bar(s, ui);
        std::thread::spawn(move || {
            let found = search(&q, &at, hidden, &home);
            let _ = slint::invoke_from_event_loop(move || {
                with(|s, ui| {
                    if q != s.query || at != place(s) {
                        return;
                    }
                    s.searching = false;
                    s.results = found;
                    s.cur = 0;
                    s.sel.clear();
                    rebuild(s, ui);
                    bar(s, ui);
                    later(|ui| ui.invoke_show_cur());
                });
            });
        });
    });
}

fn place(s: &St) -> String {
    if s.everywhere { "/".into() } else { s.dir.clone() }
}

// ── Ce que voit l'interface ────────────────────────────────────────────────

/// Après le tour en cours : l'interface a pris ses nouvelles tailles.
fn later(f: impl FnOnce(&FilesWindow) + 'static) {
    slint::Timer::single_shot(std::time::Duration::ZERO, move || {
        if let Some(ui) = ST.with(|s| s.borrow().ui.upgrade()) {
            f(&ui);
        }
    });
}

fn size(b: u64) -> String {
    let f = b as f64;
    if b < 1024 {
        format!("{b} B")
    } else if b < 1 << 20 {
        if b < 10240 { format!("{:.1} KB", f / 1024.0) } else { format!("{:.0} KB", f / 1024.0) }
    } else if b < 1 << 30 {
        format!("{:.1} MB", f / 1048576.0)
    } else {
        format!("{:.1} GB", f / 1073741824.0)
    }
}

fn local(secs: i64) -> libc::tm {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    tm
}

/// Aujourd'hui : l'heure ; cette année : jour et mois ; sinon l'année aussi.
fn when(ms: i64) -> String {
    const M: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (d, n) = (local(ms.div_euclid(1000)), local(now));
    if (d.tm_year, d.tm_yday) == (n.tm_year, n.tm_yday) {
        format!("{:02}:{:02}", d.tm_hour, d.tm_min)
    } else if d.tm_year == n.tm_year {
        format!("{:02} {}", d.tm_mday, M[d.tm_mon as usize])
    } else {
        format!("{:02} {} {}", d.tm_mday, M[d.tm_mon as usize], d.tm_year + 1900)
    }
}

fn folder_label(s: &St, path: &str) -> String {
    let folder = parent(path);
    if folder == s.dir {
        "In this folder".into()
    } else if !s.everywhere && folder.starts_with(&format!("{}/", s.dir)) {
        format!(".{}", &folder[s.dir.len()..])
    } else if let Some(rest) = folder.strip_prefix(&s.home) {
        format!("~{rest}")
    } else {
        folder
    }
}

fn row_of(s: &St, e: &Entry) -> FileRow {
    let ext = match e.name.rfind('.') {
        Some(i) if i > 0 && e.name.len() - i <= 6 => e.name[i + 1..].to_uppercase(),
        _ => String::new(),
    };
    let thumb = s.thumbs.get(&thumb_key(e)).cloned().unwrap_or_default();
    FileRow {
        name: e.name.as_str().into(),
        path: e.path.as_str().into(),
        dir: e.dir,
        icon: e.icon.into(),
        ext: ext.into(),
        size: if e.dir { SharedString::new() } else { size(e.size).into() },
        when: when(e.mtime).into(),
        folder: if in_search(s) { folder_label(s, &e.path).into() } else { SharedString::new() },
        dim: e.name.starts_with('.'),
        has_thumb: thumb.size().width > 0,
        thumb,
        picked: s.sel.contains(&e.path),
        cut: s.clip_mode == "move" && s.clip.contains(&e.path),
    }
}

/// Les rangées refaites (autre dossier, autre recherche).
fn rebuild(s: &mut St, ui: &FilesWindow) {
    let v: Vec<FileRow> = rows(s).iter().map(|e| row_of(s, e)).collect();
    s.model.set_vec(v);
    want_thumbs(s);
    status(s, ui);
}

/// Seulement ce qui a changé : choisi, coupé.
fn flags(s: &mut St, ui: &FilesWindow) {
    for i in 0..s.model.row_count() {
        let mut r = s.model.row_data(i).unwrap();
        let picked = s.sel.contains(r.path.as_str());
        let cut = s.clip_mode == "move" && s.clip.iter().any(|p| p == r.path.as_str());
        if r.picked != picked || r.cut != cut {
            r.picked = picked;
            r.cut = cut;
            s.model.set_row_data(i, r);
        }
    }
    status(s, ui);
}

fn status(s: &St, ui: &FilesWindow) {
    let f = ui.global::<Files>();
    f.set_cur(s.cur as i32);
    let p = picked(s);
    let n = rows(s).len();
    let err = !s.error.is_empty() && !s.items.is_empty();
    let text = if err {
        s.error.clone()
    } else if !s.extracting.is_empty() {
        format!("Extracting {}…", s.extracting)
    } else if p.len() > 1 {
        format!("{} selected · {}", p.len(), size(p.iter().map(|e| e.size).sum()))
    } else {
        format!("{n} {}", if n == 1 { "item" } else { "items" })
    };
    f.set_status(text.to_uppercase().into());
    f.set_status_error(err);
    f.set_clip_text(if s.clip.is_empty() {
        SharedString::new()
    } else {
        format!("{} {} · CTRL+V", if s.clip_mode == "move" { "CUT" } else { "COPIED" }, s.clip.len()).into()
    });
    let (icon, empty) = if in_search(s) {
        ("search_off", if s.searching { "" } else if s.everywhere { "Nothing on the disk" } else { "Nothing here · Tab searches everywhere" }.to_string())
    } else if !s.error.is_empty() {
        ("block", s.error.clone())
    } else {
        ("folder_open", "Empty folder".into())
    };
    f.set_empty_icon(icon.into());
    f.set_empty_text(empty.to_uppercase().into());
}

/// La barre : le chemin, l'historique, la recherche.
fn bar(s: &St, ui: &FilesWindow) {
    let f = ui.global::<Files>();
    f.set_dir(s.dir.as_str().into());
    f.set_can_back(!s.back.is_empty());
    f.set_can_forward(!s.forward.is_empty());
    f.set_at_root(s.dir == "/");
    f.set_in_search(in_search(s));
    f.set_everywhere(s.everywhere);
    f.set_searching(s.searching);
    let (mut acc, rel, first) = match s.dir.strip_prefix(&s.home).filter(|r| r.is_empty() || r.starts_with('/')) {
        Some(rel) => (s.home.clone(), rel.to_string(), Place { name: "Home".into(), path: s.home.as_str().into(), icon: "".into() }),
        None => (String::new(), s.dir.clone(), Place { name: "/".into(), path: "/".into(), icon: "".into() }),
    };
    let mut crumbs = vec![first];
    for part in rel.split('/').filter(|p| !p.is_empty()) {
        acc = format!("{acc}/{part}");
        crumbs.push(Place { name: part.into(), path: acc.as_str().into(), icon: "".into() });
    }
    f.set_crumbs(ModelRc::new(VecModel::from(crumbs)));
    let n = s.results.len();
    f.set_header(if in_search(s) {
        let count = if s.searching && n == 0 { "Searching ".into() } else { format!("{n}{} found ", if n >= 400 { "+" } else { "" }) };
        let at = if s.everywhere { "on the disk".into() } else { format!("in {}", s.dir.rsplit('/').next().unwrap_or("")) };
        (count + &at).to_uppercase().into()
    } else {
        "NAME".into()
    });
    status(s, ui);
}

// ── Clic droit ──────────────────────────────────────────────────────────────

fn open_menu(s: &mut St, ui: &FilesWindow, i: i32) {
    let a = |id: &str, label: &str, icon: &str, keys: &str| MenuAction {
        id: id.into(), label: label.into(), icon: icon.into(), keys: keys.into(), danger: id == "trash",
    };
    let row = if i >= 0 { rows(s).get(i as usize).cloned() } else { None };
    let actions = if let Some(r) = &row {
        if !s.sel.contains(&r.path) {
            click(s, ui, i, false, false);
        }
        let mut v = vec![a("open", "Open", "open_in_new", "")];
        if in_search(s) {
            v.push(a("reveal", "Show in folder", "folder_open", ""));
        }
        if targets(s).iter().all(is_archive) {
            v.push(a("extract", "Extract", "unarchive", "Ctrl+E"));
        }
        v.push(a("copy", "Copy", "content_copy", "Ctrl+C"));
        v.push(a("cut", "Cut", "content_cut", "Ctrl+X"));
        v.push(a("path", "Copy path", "link", ""));
        if !in_search(s) && targets(s).len() == 1 {
            v.push(a("rename", "Rename", "edit", "F2"));
        }
        v.push(a("trash", "Move to trash", "delete", "Del"));
        v
    } else {
        vec![
            a("mkdir", "New folder", "create_new_folder", "Ctrl+Shift+N"),
            a("paste", "Paste", "content_paste", "Ctrl+V"),
            a("terminal", "Terminal here", "terminal", "Ctrl+T"),
            a("hidden", if s.hidden { "Hide hidden files" } else { "Show hidden files" }, "visibility", "Ctrl+H"),
        ]
    };
    s.menu_row = row;
    let f = ui.global::<Files>();
    f.set_menu(ModelRc::new(VecModel::from(actions)));
    f.set_menu_open(true);
}

fn menu_run(s: &mut St, ui: &FilesWindow, id: &str) {
    let row = s.menu_row.take();
    match id {
        "open" => { if let Some(r) = row { open_entry(s, ui, &r) } }
        "reveal" => { if let Some(r) = row { reveal(s, ui, &r) } }
        "extract" => extract(s, ui),
        "copy" => copy(s, ui, false),
        "cut" => copy(s, ui, true),
        "path" => pipe(&["wl-copy"], targets(s).iter().map(|e| e.path.as_str()).collect::<Vec<_>>().join("\n")),
        "rename" => { if let Some(r) = row { set_renaming(s, ui, &r.path, r.dir) } }
        "trash" => trash(s),
        "mkdir" => mkdir(s),
        "paste" => paste(s),
        "terminal" => detach(&["foot", "--working-directory", &s.dir]),
        "hidden" => toggle_hidden(s, ui),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(parent("/a/b"), "/a");
        assert_eq!(parent("/a"), "/");
        assert_eq!(size(512), "512 B");
        assert_eq!(size(2048), "2.0 KB");
        assert_eq!(size(20480), "20 KB");
        assert_eq!(size(3 << 20), "3.0 MB");
        let p = "/home/x/a b/é#%.txt";
        assert_eq!(uri(p), "file:///home/x/a%20b/%C3%A9%23%25.txt");
        assert_eq!(unuri(&uri(p)[7..]), p);
        assert_eq!(ext_of(".bashrc"), "");
        assert_eq!(ext_of("a.TAR.GZ"), "gz");
    }

    #[test]
    fn listing() {
        let t = std::env::temp_dir().join(format!("dot-files-test-{}", std::process::id()));
        std::fs::create_dir_all(t.join("B")).unwrap();
        std::fs::write(t.join("a.txt"), "x").unwrap();
        std::fs::write(t.join(".h"), "").unwrap();
        let names = |h| list(t.to_str().unwrap(), h, "/nope").unwrap().into_iter().map(|e| e.name).collect::<Vec<_>>();
        assert_eq!(names(false), ["B", "a.txt"]);
        assert_eq!(names(true).len(), 3);
        let e = entry(&t.join("a.txt"), "/").unwrap();
        assert_eq!((e.icon, e.image, e.dir, e.size), ("description", false, false, 1));
        assert!(list(t.join("nope").to_str().unwrap(), false, "/").is_err());
        let found = search("a.t", t.to_str().unwrap(), false, "/nope");
        assert_eq!(found.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["a.txt"]);
        std::fs::remove_dir_all(t).unwrap();
    }
}
