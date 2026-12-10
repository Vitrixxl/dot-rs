//! Packages : yay en fenêtre (backends/packages.py). L'état et le mot de passe vivent ici, hors de la
//! fenêtre, comme le singleton Yay.qml : ils survivent à sa fermeture. Le mot de passe reste un quart
//! d'heure en mémoire, nulle part ailleurs, et s'oublie au verrouillage.
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::{LogLine, PackagesWindow, Pkg};

#[derive(Default)]
struct Yay {
    win: Weak<PackagesWindow>,
    updates: Vec<Pkg>,
    installed: Vec<Pkg>,
    found: Vec<Pkg>,
    wanted: String, // la recherche demandée ; found y répond peut-être déjà
    query: String,
    installed_view: bool,
    error: String,
    checked: String, // HH:MM, vide tant qu'on n'a pas regardé
    checking: bool,
    listing: bool,
    looking: u32,
    wait: Timer,
    // Ce qui tourne : la dernière chose lancée.
    what: String,
    target: String,
    running: bool,
    code: i32,
    step: i32,
    steps: i32,
    log: Rc<VecModel<LogLine>>,
    job: bool, // un `run` ou un `follow` est en vie
    password: String,
    forget: Timer,
}

thread_local! {
    static Y: RefCell<Yay> = RefCell::new(Yay::default());
}

fn with<R>(f: impl FnOnce(&mut Yay) -> R) -> R {
    Y.with(|y| f(&mut y.borrow_mut()))
}

fn win() -> Option<PackagesWindow> {
    Y.with(|y| y.borrow().win.upgrade())
}

pub fn open() -> PackagesWindow {
    let w = super::toplevel("packages", (560, 420), || PackagesWindow::new().unwrap());
    w.on_refresh(refresh);
    w.on_query_changed(|text, installed| {
        let q = text.trim();
        let changed = with(|y| {
            let changed = y.query != q || y.installed_view != installed;
            y.query = q.into();
            y.installed_view = installed;
            changed
        });
        search(if installed { "" } else { q });
        set_rows();
        sync();
        changed
    });
    w.on_removal(|name| {
        let name = name.to_string();
        ask(&["removal", &name.clone()], move |v| {
            let Some(v) = v else { return };
            let others: Vec<&str> = v["rows"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            if let Some(w) = win() {
                w.invoke_costed(name.into(), others.join(", ").into(), v["refused"].as_str().unwrap_or("").into());
            }
        });
    });
    w.on_run(|what, target, typed| run(&what, &target, &typed));
    w.on_stop(|| detach(script().arg("stop")));
    w.on_dismiss(|| {
        with(|y| y.what.clear());
        sync();
    });
    w.on_pkgbuild(|name| detach(Command::new("xdg-open").arg(format!("https://aur.archlinux.org/cgit/aur.git/tree/PKGBUILD?h={name}"))));
    w.on_quit(|| {
        // Pas pendant le rappel : fermer détruit la fenêtre qui l'exécute.
        Timer::single_shot(Duration::ZERO, || {
            if let Some(w) = win() {
                let _ = w.hide();
            }
            super::closed("packages");
        })
    });
    let log = with(|y| {
        y.win = w.as_weak();
        y.query.clear();
        y.installed_view = false;
        y.log.clone()
    });
    w.set_log(ModelRc::from(log));
    search("");
    set_rows();
    refresh();
    w
}

/// Le verrouillage de la session : oublier le mot de passe.
pub fn forget_password() {
    with(|y| {
        y.password.clear();
        y.forget.stop();
    });
    sync();
}

fn script() -> Command {
    let mut c = Command::new("python3");
    c.arg(super::backend("packages.py"));
    c
}

/// Lance sans attendre la réponse (le fil ramasse le processus).
fn detach(c: &mut Command) {
    let c = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    std::thread::spawn(move || c.map(|mut c| c.wait()));
}

/// Une question à packages.py : sa réponse JSON (None si illisible) revient dans la boucle.
fn ask(args: &[&str], then: impl FnOnce(Option<Value>) + Send + 'static) {
    let mut c = script();
    c.args(args).stdin(Stdio::null()).stderr(Stdio::null());
    std::thread::spawn(move || {
        let v = c.output().ok().and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok());
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(e) = v.as_ref().and_then(|v| v["error"].as_str()).filter(|e| !e.is_empty()) {
                with(|y| y.error = e.into());
            }
            then(v);
            sync();
        });
    });
}

fn rows(v: &Option<Value>) -> Option<Vec<Pkg>> {
    let rows = v.as_ref()?["rows"].as_array()?;
    Some(
        rows.iter()
            .map(|r| {
                let s = |k: &str| SharedString::from(r[k].as_str().unwrap_or(""));
                let size = r["size"].as_f64().unwrap_or(0.0);
                Pkg {
                    name: s("name"),
                    desc: s("desc"),
                    repo: s("repo"),
                    aur: r["aur"].as_bool().unwrap_or(false),
                    here: r["here"].as_bool().unwrap_or(false),
                    upd: r.get("new").is_some(),
                    from: s("old"),
                    to: s("new"),
                    info: if size > 0.0 { size_text(size).into() } else { s("version") },
                }
            })
            .collect(),
    )
}

fn refresh() {
    with(|y| y.error.clear());
    check();
    list();
    // Reprendre ce qui tournait avant un redémarrage de Dot.
    if with(|y| !y.running && !y.job) {
        job(vec!["follow".into()], None);
    }
    sync();
}

fn check() {
    if with(|y| std::mem::replace(&mut y.checking, true)) {
        return;
    }
    ask(&["updates"], |v| {
        with(|y| {
            y.checking = false;
            if let Some(r) = rows(&v) {
                y.updates = r;
                y.checked = now_hm();
            }
        });
        set_rows();
    });
}

fn list() {
    if with(|y| std::mem::replace(&mut y.listing, true)) {
        return;
    }
    ask(&["installed"], |v| {
        with(|y| {
            y.listing = false;
            if let Some(r) = rows(&v) {
                y.installed = r;
            }
        });
        set_rows();
    });
}

fn search(q: &str) {
    with(|y| {
        y.wanted = q.into();
        if q.chars().count() < 2 {
            y.wait.stop();
            y.found.clear();
        } else {
            y.wait.start(TimerMode::SingleShot, Duration::from_millis(350), look);
        }
    });
}

fn look() {
    let q = with(|y| {
        y.looking += 1;
        y.wanted.clone()
    });
    ask(&["search", &q.clone()], move |v| {
        with(|y| {
            y.looking -= 1;
            if q == y.wanted {
                if let Some(r) = rows(&v) {
                    y.found = r;
                }
            }
        });
        set_rows();
    });
    sync();
}

/// Les lignes montrées : la recherche, ou la liste filtrée.
fn set_rows() {
    let Some(w) = win() else { return };
    let (rows, finding, query) = with(|y| {
        let q = y.query.to_lowercase();
        let finding = !y.installed_view && y.query.chars().count() > 1;
        let rows: Vec<Pkg> = if finding {
            y.found.clone()
        } else {
            let list = if y.installed_view { &y.installed } else { &y.updates };
            list.iter().filter(|r| r.name.contains(q.as_str()) || r.desc.to_lowercase().contains(&q)).cloned().collect()
        };
        (rows, finding, y.query.clone())
    });
    w.set_rows(ModelRc::new(VecModel::from(rows)));
    w.set_finding(finding);
    w.set_query(query.into());
}

/// Tout le reste de l'état vers la fenêtre.
fn sync() {
    let Some(w) = win() else { return };
    Y.with(|y| {
        let y = y.borrow();
        let aur = y.updates.iter().filter(|u| u.aur).count();
        let status = if !y.error.is_empty() {
            y.error.clone()
        } else if y.checking {
            "Checking".into()
        } else if y.checked.is_empty() {
            String::new()
        } else if aur > 0 {
            format!("{aur} from the AUR · checked {}", y.checked)
        } else {
            format!("checked {}", y.checked)
        };
        let failed = !y.running && !y.what.is_empty() && y.code != 0 && y.code != 101;
        // En cours : la dernière ligne ; raté : la dernière erreur.
        let tail = if y.running || failed {
            let lines: Vec<SharedString> = y.log.iter().map(|l| l.text).collect();
            lines.iter().rev().find(|l| !failed || l.to_lowercase().contains("error")).or(lines.last()).cloned().unwrap_or("Starting".into())
        } else {
            SharedString::new()
        };
        w.set_updates(y.updates.len() as i32);
        w.set_checking(y.checking);
        w.set_never_checked(y.checked.is_empty());
        w.set_status(status.to_uppercase().into());
        w.set_error(!y.error.is_empty());
        w.set_searching(y.looking > 0 || y.wait.running());
        w.set_busy(y.running);
        w.set_what(y.what.as_str().into());
        w.set_target_name(y.target.rsplit('/').next().unwrap_or("").into());
        w.set_code(y.code);
        w.set_step(y.step);
        w.set_steps(y.steps);
        w.set_tail(tail);
        w.set_have_password(!y.password.is_empty());
    });
}

fn begin(y: &mut Yay, what: &str, target: &str) {
    y.what = what.into();
    y.target = target.into();
    y.code = -1;
    y.log.clear();
    y.step = 0;
    y.steps = 0;
    y.running = true;
}

fn run(what: &str, target: &str, typed: &str) {
    let password = with(|y| {
        if y.password.is_empty() && !typed.is_empty() {
            y.password = typed.into();
            // Un quart d'heure, prolongé tant que quelque chose tourne.
            y.forget.start(TimerMode::Repeated, Duration::from_secs(15 * 60), || {
                with(|y| {
                    if !y.running {
                        y.password.clear();
                        y.forget.stop();
                    }
                });
                sync();
            });
        }
        if y.running {
            return None;
        }
        begin(y, what, target);
        Some(y.password.clone())
    });
    let Some(password) = password else { return };
    let mut args = vec!["run".into(), what.into()];
    if !target.is_empty() {
        args.push(target.into());
    }
    job(args, Some(password));
    sync();
}

/// `run` ou `follow` : chaque ligne revient dans la boucle, puis la fin.
fn job(args: Vec<String>, password: Option<String>) {
    with(|y| y.job = true);
    let mut c = script();
    c.args(args)
        .stdin(if password.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    std::thread::spawn(move || {
        if let Ok(mut p) = c.spawn() {
            if let (Some(pw), Some(mut stdin)) = (password, p.stdin.take()) {
                let _ = writeln!(stdin, "{pw}");
            }
            if let Some(out) = p.stdout.take() {
                for line in BufReader::new(out).split(b'\n') {
                    let Ok(line) = line else { break };
                    let line = String::from_utf8_lossy(&line).into_owned();
                    let _ = slint::invoke_from_event_loop(move || line_in(line));
                }
            }
            let _ = p.wait();
        }
        let _ = slint::invoke_from_event_loop(job_over);
    });
}

fn line_in(line: String) {
    with(|y| {
        if line.starts_with('{') {
            let Ok(d) = serde_json::from_str::<Value>(&line) else { return };
            if let Some(what) = d.get("what") {
                if !y.running {
                    begin(y, what.as_str().unwrap_or(""), d["target"].as_str().unwrap_or(""));
                }
            } else if let Some(code) = d.get("done") {
                y.code = code.as_i64().unwrap_or(1) as i32;
            }
            return;
        }
        if let Some((a, b)) = progress(&line) {
            y.step = a;
            y.steps = b;
        }
        if y.log.row_count() >= 400 {
            y.log.remove(0);
        }
        y.log.push(LogLine { tone: tone(&line), text: line.into() });
    });
    sync();
}

fn job_over() {
    let ended = with(|y| {
        y.job = false;
        if !y.running {
            return false;
        }
        y.running = false;
        if y.code == 101 {
            y.password.clear();
        }
        true
    });
    if !ended {
        return;
    }
    // Tout relire : la liste a changé.
    check();
    list();
    with(|y| {
        if y.wanted.chars().count() >= 2 {
            y.wait.start(TimerMode::SingleShot, Duration::from_millis(350), look);
        }
    });
    sync();
    if let Some(w) = win() {
        w.invoke_finished();
    }
}

/// « ( 3/12) … » : l'étape de pacman.
fn progress(l: &str) -> Option<(i32, i32)> {
    let (a, rest) = l.strip_prefix('(')?.trim_start().split_once('/')?;
    let (b, _) = rest.split_once(')')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

fn tone(l: &str) -> i32 {
    let low = l.to_lowercase();
    if low.starts_with("error") || low.starts_with("==> error") || low.trim_start().starts_with("-> error") {
        2
    } else if l.starts_with("::") || l.starts_with("==>") {
        1
    } else {
        0
    }
}

fn size_text(mut b: f64) -> String {
    let u = ["B", "KB", "MB", "GB", "TB"];
    let mut i = 0;
    while b >= 1000.0 && i < 4 {
        b /= 1024.0;
        i += 1;
    }
    if b < 10.0 && i > 2 { format!("{b:.1} {}", u[i]) } else { format!("{} {}", b.round(), u[i]) }
}

fn now_hm() -> String {
    // SAFETY : localtime_r remplit tm, que l'on possède.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parsing() {
        assert_eq!(progress("( 3/12) upgrading foo"), Some((3, 12)));
        assert_eq!(progress("(3/12)"), Some((3, 12)));
        assert_eq!(progress("(a/12) x"), None);
        assert_eq!(tone("error: failed"), 2);
        assert_eq!(tone("  -> error making: foo"), 2);
        assert_eq!(tone(":: Synchronizing"), 1);
        assert_eq!(tone("downloading"), 0);
        assert_eq!(size_text(512.0), "512 B");
        assert_eq!(size_text(5.0 * 1024.0 * 1024.0), "5 MB");
        assert_eq!(size_text(2.5 * 1024.0 * 1024.0 * 1024.0), "2.5 GB");
    }
}
