//! L'écran de connexion pour greetd (`dot greeter`, lancé par cage) : il parle le protocole de greetd
//! sur $GREETD_SOCK (longueur sur 4 octets + JSON). Sans greetd (essai), le mot de passe est « dot ».
use std::cell::RefCell;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde_json::{Value, json};
use slint::ComponentHandle;

use crate::lock::zeroize_lite::Secret;
use crate::{DotSlot, Greeter, Ui};

struct User {
    name: String,
    full: String,
}
struct Session {
    name: String,
    exec: String,
}

#[derive(Default)]
struct St {
    users: Vec<User>,
    sessions: Vec<Session>,
    user: usize,
    session: usize,
    buffer: Secret,
    busy: bool,
    digits: [Vec<DotSlot>; 4],
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    static WIN: RefCell<Option<Greeter>> = const { RefCell::new(None) };
    static TIMERS: RefCell<[slint::Timer; 2]> = RefCell::new(Default::default()); // horloge, secousse/départ
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}
fn win() -> Greeter {
    WIN.with(|w| w.borrow().as_ref().unwrap().clone_strong())
}

/// Les vrais utilisateurs : uid 1000 à 59999, avec un vrai shell.
fn users() -> Vec<User> {
    let path = std::env::var("DOT_PASSWD").unwrap_or_else(|_| "/etc/passwd".into());
    std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| {
        let p: Vec<&str> = l.split(':').collect();
        let uid: u32 = p.get(2)?.parse().ok()?;
        let ok = p.len() > 6 && (1000..60000).contains(&uid) && !p[6].ends_with("nologin") && !p[6].ends_with("false");
        let full = p.get(4)?.split(',').next().filter(|f| !f.is_empty()).unwrap_or(p[0]);
        ok.then(|| User { name: p[0].into(), full: full.into() })
    }).collect()
}

fn sessions() -> Vec<Session> {
    let mut files: Vec<_> = std::fs::read_dir("/usr/share/wayland-sessions").into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "desktop")).collect();
    files.sort();
    files.iter().filter_map(|f| {
        let text = std::fs::read_to_string(f).ok()?;
        let key = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).map(str::to_string);
        Some(Session { name: key("Name=")?, exec: key("Exec=")? })
    }).collect()
}

/// Dernier utilisateur et dernière session, retenus d'une fois sur l'autre.
fn last_path() -> std::path::PathBuf {
    crate::shell::state_dir().join("greeter.json")
}

pub fn open() -> Greeter {
    let g = crate::apps::toplevel("greeter", (640, 400), || Greeter::new().unwrap());
    let last: Value = std::fs::read(last_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    with(|s| {
        s.users = users();
        s.sessions = sessions();
        s.user = s.users.iter().position(|u| u.name == last["user"].as_str().unwrap_or("")).unwrap_or(0);
        s.session = s.sessions.iter().position(|x| x.name == last["session"].as_str().unwrap_or(""))
            .or_else(|| s.sessions.iter().position(|x| x.name == "Hyprland")).unwrap_or(0);
    });
    g.global::<Ui>().set_grid_tile(crate::lock::tile());
    g.on_key(key);
    g.on_power(|what| {
        let _ = std::process::Command::new("loginctl").arg(what.as_str()).spawn();
    });
    WIN.with(|w| *w.borrow_mut() = Some(g.clone_strong()));
    push();
    tick();
    g
}

/// Pousse l'utilisateur, la session et le nombre de points dans l'écran.
fn push() {
    let g = win();
    with(|s| {
        let full = s.users.get(s.user).map_or("", |u| u.full.as_str());
        g.set_user_name(full.into());
        g.set_initial(full.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into());
        g.set_many_users(s.users.len() > 1);
        g.set_session(s.sessions.get(s.session).map_or("Hyprland", |x| x.name.as_str()).into());
        g.set_count(s.buffer.0.chars().count() as i32);
        g.set_busy(s.busy);
    });
}

/// L'heure, à chaque changement de minute.
fn tick() {
    let (_, mo, d, wd, h, mi, sec) = crate::svc::time::local();
    let digits = with(|s| {
        for (i, n) in [h / 10, h % 10, mi / 10, mi % 10].iter().enumerate() {
            s.digits[i] = crate::clock::morph(&s.digits[i], *n as usize);
        }
        s.digits.clone()
    });
    let g = win();
    let ui = g.global::<Ui>();
    let [a, b, c, e] = digits.map(crate::shell::model);
    ui.set_d0(a);
    ui.set_d1(b);
    ui.set_d2(c);
    ui.set_d3(e);
    ui.set_long_date(format!("{} {:02} {}", crate::svc::time::LONG_DAYS[wd as usize], d, crate::svc::time::MONTHS[mo as usize - 1]).into());
    TIMERS.with(|t| t.borrow()[0].start(slint::TimerMode::SingleShot, Duration::from_millis((60 - sec as u64) * 1000 + 20), tick));
}

fn key(text: slint::SharedString, ctrl: bool) {
    use slint::platform::Key;
    let is = |k: Key| text == slint::SharedString::from(k);
    let g = win();
    if is(Key::Return) {
        return submit();
    }
    if with(|s| s.busy) {
        return;
    }
    let t = text.as_str();
    with(|s| {
        let (n, m) = (s.users.len(), s.sessions.len());
        if is(Key::Backspace) {
            if ctrl { s.buffer.clear() } else { s.buffer.0.pop(); }
        } else if is(Key::Escape) {
            s.buffer.clear();
        } else if is(Key::UpArrow) && n > 0 {
            s.user = (s.user + n - 1) % n;
            s.buffer.clear();
        } else if is(Key::DownArrow) && n > 0 {
            s.user = (s.user + 1) % n;
            s.buffer.clear();
        } else if is(Key::Tab) && m > 0 {
            s.session = (s.session + 1) % m;
        } else if !ctrl && !t.is_empty() && t.chars().all(|c| !c.is_control() && !('\u{f700}'..='\u{f8ff}').contains(&c)) {
            s.buffer.0.push_str(t);
            g.set_failed(false);
            g.set_message("".into());
        }
    });
    push();
}

fn submit() {
    let Some((user, pass)) = with(|s| {
        let u = s.users.get(s.user)?;
        (!s.busy && !s.buffer.0.is_empty()).then(|| (u.name.clone(), Secret(s.buffer.0.clone())))
    }) else { return };
    with(|s| s.busy = true);
    let g = win();
    g.set_failed(false);
    g.set_message("".into());
    push();
    crate::svc::background(move || auth(&user, pass), |r| match r {
        Ok(conn) => launch(conn),
        Err(e) => fail(&e),
    });
}

fn fail(msg: &str) {
    with(|s| { s.busy = false; s.buffer.clear(); });
    let g = win();
    g.set_failed(true);
    g.set_message(msg.into());
    g.set_leaving(false);
    push();
    shake(0);
}

/// Le champ tremble : -14, 12, -6, 0.
fn shake(step: usize) {
    const X: [f32; 4] = [-14.0, 12.0, -6.0, 0.0];
    let Some(&x) = X.get(step) else { return };
    win().set_shake(x);
    TIMERS.with(|t| t.borrow()[1].start(slint::TimerMode::SingleShot, Duration::from_millis(60), move || shake(step + 1)));
}

/// Authentifié : on retient le choix, on s'efface, puis greetd lance la session et on quitte.
fn launch(conn: Option<UnixStream>) {
    let (user, session, cmd) = with(|s| {
        let x = s.sessions.get(s.session);
        let cmd: Vec<String> = x.map_or_else(|| vec!["start-hyprland".into()], |x| x.exec.split_whitespace().map(str::to_string).collect());
        (s.users[s.user].name.clone(), x.map_or(String::new(), |x| x.name.clone()), cmd)
    });
    let _ = std::fs::write(last_path(), json!({ "user": user, "session": session }).to_string());
    win().set_leaving(true);
    slint::Timer::single_shot(Duration::from_millis(460), move || {
        let Some(mut c) = conn else { let _ = slint::quit_event_loop(); return };
        match request(&mut c, &json!({ "type": "start_session", "cmd": cmd, "env": [] })) {
            Ok(r) if r["type"] == "success" => { let _ = slint::quit_event_loop(); }
            Ok(r) => fail(r["description"].as_str().unwrap_or("Could not start session")),
            Err(e) => fail(&e.to_string()),
        }
    });
}

/// Un aller-retour avec greetd.
fn request(c: &mut UnixStream, msg: &Value) -> std::io::Result<Value> {
    let b = msg.to_string();
    c.write_all(&(b.len() as u32).to_ne_bytes())?;
    c.write_all(b.as_bytes())?;
    let mut n = [0u8; 4];
    c.read_exact(&mut n)?;
    let mut buf = vec![0; u32::from_ne_bytes(n) as usize];
    c.read_exact(&mut buf)?;
    serde_json::from_slice(&buf).map_err(std::io::Error::other)
}

/// Crée la session et répond aux questions de PAM. La connexion reste ouverte : la fermer annulerait tout.
fn auth(user: &str, pass: Secret) -> Result<Option<UnixStream>, String> {
    let Ok(sock) = std::env::var("GREETD_SOCK") else {
        std::thread::sleep(Duration::from_millis(400));
        return if pass.0 == "dot" { Ok(None) } else { Err("Wrong password".into()) };
    };
    let mut c = UnixStream::connect(sock).map_err(|e| e.to_string())?;
    let mut r = request(&mut c, &json!({ "type": "create_session", "username": user })).map_err(|e| e.to_string())?;
    loop {
        match r["type"].as_str() {
            Some("success") => return Ok(Some(c)),
            Some("auth_message") => {
                // Une question (secret ou visible) : le mot de passe ; une info ou une erreur : rien.
                let answer = matches!(r["auth_message_type"].as_str(), Some("secret" | "visible")).then(|| pass.0.as_str());
                r = request(&mut c, &json!({ "type": "post_auth_message_response", "response": answer })).map_err(|e| e.to_string())?;
            }
            _ => {
                let _ = request(&mut c, &json!({ "type": "cancel_session" }));
                return Err(if r["error_type"] == "auth_error" { "Wrong password".into() } else { r["description"].as_str().unwrap_or("Error").into() });
            }
        }
    }
}
