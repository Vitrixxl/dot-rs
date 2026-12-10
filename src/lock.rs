//! Le verrouillage : ext-session-lock (le compositeur garde l'écran noir si Dot plante), un écran
//! Slint par sortie, et le mot de passe vérifié par PAM dans un fil.
use std::cell::{Cell, RefCell};

use slint::ComponentHandle;
use wayland_client::QueueHandle;
use zeroize_lite::Secret;

use crate::platform::{Role, with_role};
use crate::shell::each;
use crate::wl::State;
use crate::{Lock, Ui};

thread_local! {
    static WANT: Cell<Option<bool>> = const { Cell::new(None) }; // verrouiller / déverrouiller au prochain tour
    static SCREENS: RefCell<Vec<Lock>> = const { RefCell::new(Vec::new()) };
    static BUFFER: RefCell<Secret> = RefCell::new(Secret::default());
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

/// Un petit coffre : la mémoire du mot de passe est effacée quand on le vide.
pub mod zeroize_lite {
    #[derive(Default)]
    pub struct Secret(pub String);
    impl Secret {
        pub fn clear(&mut self) {
            unsafe { self.0.as_bytes_mut().fill(0) };
            self.0.clear();
        }
    }
    impl Drop for Secret {
        fn drop(&mut self) {
            self.clear();
        }
    }
}

pub fn lock() {
    WANT.with(|w| w.set(Some(true)));
    crate::platform::wake();
}

pub fn locked() -> bool {
    SCREENS.with(|s| !s.borrow().is_empty())
}

/// À chaque tour de boucle : verrouiller ou déverrouiller si on l'a demandé.
/// Tant qu'on est verrouillé, ce fichier existe : si dotsh meurt ou redémarre pendant ce temps, le
/// suivant reverrouille aussitôt, au lieu de laisser l'écran « lockscreen app died » de Hyprland.
fn marker() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap_or("/tmp".into())).join(format!("dot-locked-{}", std::env::var("WAYLAND_DISPLAY").unwrap_or_default()))
}

/// Au démarrage : on reprend le verrou laissé par l'instance d'avant.
pub fn resume() {
    if marker().exists() {
        lock();
    }
}

pub fn poll(st: &mut State, qh: &QueueHandle<State>) {
    match WANT.with(|w| w.take()) {
        Some(true) if !locked() && st.lock.is_none() => {
            st.start_lock(qh);
            // Les écrans tout de suite : Hyprland n'annonce « verrouillé » qu'après les avoir affichés.
            if st.lock.is_some() {
                let _ = std::fs::write(marker(), b"");
                screens(st);
            }
        }
        Some(false) => {
            let _ = std::fs::remove_file(marker());
            st.end_lock();
            SCREENS.with(|s| s.borrow_mut().clear());
            BUFFER.with(|b| b.borrow_mut().clear());
            each(|u| { u.set_lock_count(0); u.set_lock_failed(false); u.set_lock_leaving(false); u.set_lock_busy(false); });
        }
        _ => {}
    }
}

/// Le compositeur a verrouillé : les écrans sont déjà là.
pub fn session_locked(_: &State) {}

/// Le compositeur a refusé ou levé le verrou : plus d'écrans.
pub fn session_finished() {
    SCREENS.with(|s| s.borrow_mut().clear());
    BUFFER.with(|b| b.borrow_mut().clear());
}

/// Un écran de verrouillage par sortie.
fn screens(st: &State) {
    crate::apps::packages::forget_password();
    crate::shell::close();
    for (name, _, _) in st.outputs() {
        let l = with_role(Role::Lock { output: name }, || Lock::new().unwrap());
        if let Some(a) = crate::platform::adapter(l.window()) {
            let w = l.as_weak();
            *a.on_scale.borrow_mut() = Some(Box::new(move |k| if let Some(l) = w.upgrade() { l.global::<Ui>().set_dpr(k) }));
        }
        wire(&l.global::<Ui>());
        l.show().unwrap();
        SCREENS.with(|s| s.borrow_mut().push(l));
    }
    crate::svc::refresh_all();
}

pub fn each_lock(f: &dyn Fn(&Ui)) {
    let locks: Vec<Lock> = SCREENS.with(|s| s.borrow().iter().map(|l| l.clone_strong()).collect());
    for l in locks {
        f(&l.global::<Ui>());
    }
}

/// Un carreau du motif : un point gris (#1c1c1e) au milieu de 26 × 26 points, dessiné en double.
pub fn tile() -> slint::Image {
    let n = 52u32;
    let mut px = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(n, n);
    for (i, p) in px.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((i as u32 % n) as f32 + 0.5, (i as u32 / n) as f32 + 0.5);
        let d = ((x - 26.0).powi(2) + (y - 26.0).powi(2)).sqrt();
        let a = (2.6 + 0.5 - d).clamp(0.0, 1.0);
        *p = slint::Rgba8Pixel { r: 0x1c, g: 0x1c, b: 0x1e, a: (a * 255.0) as u8 };
    }
    slint::Image::from_rgba8(px)
}

fn wire(ui: &Ui) {
    ui.set_grid_tile(tile());
    ui.on_lock_key(|text, ctrl| {
        if BUSY.with(|b| b.get()) {
            return;
        }
        let t = text.as_str();
        let return_key: slint::SharedString = slint::platform::Key::Return.into();
        let backspace: slint::SharedString = slint::platform::Key::Backspace.into();
        let escape: slint::SharedString = slint::platform::Key::Escape.into();
        if text == return_key {
            submit();
        } else if text == backspace {
            BUFFER.with(|b| { let mut b = b.borrow_mut(); if ctrl { b.clear() } else { b.0.pop(); } });
        } else if text == escape {
            BUFFER.with(|b| b.borrow_mut().clear());
        } else if !ctrl && t.chars().all(|c| !c.is_control()) && !t.is_empty() && !t.chars().any(|c| ('\u{f700}'..='\u{f8ff}').contains(&c)) {
            BUFFER.with(|b| b.borrow_mut().0.push_str(t));
            each(|u| u.set_lock_failed(false));
        }
        let n = BUFFER.with(|b| b.borrow().0.chars().count()) as i32;
        each(|u| u.set_lock_count(n));
    });
}

fn submit() {
    let pass = BUFFER.with(|b| b.borrow().0.clone());
    if pass.is_empty() {
        return;
    }
    BUSY.with(|b| b.set(true));
    each(|u| u.set_lock_busy(true));
    crate::svc::background(move || { let mut p = Secret(pass); let ok = crate::pam::check(&p.0); p.clear(); ok }, |ok| {
        BUSY.with(|b| b.set(false));
        each(|u| u.set_lock_busy(false));
        if ok {
            each(|u| u.set_lock_leaving(true));
            let t = slint::Timer::default();
            t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(260), || {
                WANT.with(|w| w.set(Some(false)));
                crate::platform::wake();
            });
            TIMER.with(|c| *c.borrow_mut() = Some(t));
        } else {
            BUFFER.with(|b| b.borrow_mut().clear());
            each(|u| { u.set_lock_count(0); u.set_lock_failed(true); });
            shake(0);
        }
    });
}

/// Le champ tremble : -14, 12, -6, 0.
fn shake(step: usize) {
    const X: [f32; 4] = [-14.0, 12.0, -6.0, 0.0];
    if step >= X.len() {
        return;
    }
    each(|u| u.set_lock_shake(X[step]));
    let t = slint::Timer::default();
    t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(60), move || shake(step + 1));
    TIMER.with(|c| *c.borrow_mut() = Some(t));
}

/// L'écran de verrouillage dans une fenêtre ordinaire, pour le regarder sans rien verrouiller.
pub fn preview() -> Lock {
    let l = crate::apps::toplevel("lock-preview", (800, 500), || Lock::new().unwrap());
    let ui = l.global::<Ui>();
    wire(&ui);
    let (_, mo, d, wd, h, mi, _) = crate::svc::time::local();
    let digits = [h / 10, h % 10, mi / 10, mi % 10].map(|n| crate::shell::model(crate::clock::morph(&[], n as usize)));
    ui.set_d0(digits[0].clone());
    ui.set_d1(digits[1].clone());
    ui.set_d2(digits[2].clone());
    ui.set_d3(digits[3].clone());
    ui.set_long_date(format!("{} {:02} {}", crate::svc::time::LONG_DAYS[wd as usize], d, crate::svc::time::MONTHS[mo as usize - 1]).into());
    ui.set_laptop(true);
    ui.set_battery(0.8);
    SCREENS.with(|s| s.borrow_mut().push(l.clone_strong())); // pour qu'il suive la frappe
    l
}
