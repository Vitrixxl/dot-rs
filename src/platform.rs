//! Slint sur nos surfaces Wayland : chaque fenêtre Slint est rendue par le moteur logiciel
//! dans un tampon partagé (wl_shm), seulement là où quelque chose a changé.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType, SoftwareRenderer, TargetPixel};
use slint::platform::{EventLoopProxy, Platform, PlatformError, Renderer, WindowAdapter};
use slint::{EventLoopError, PhysicalSize, Window};
use smithay_client_toolkit::reexports::calloop::channel::{self, Channel, Sender};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

/// Un pixel ARGB8888 de Wayland, prémultiplié, en mémoire : B G R A.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct Px {
    pub b: u8,
    pub g: u8,
    pub r: u8,
    pub a: u8,
}

impl TargetPixel for Px {
    fn blend(&mut self, c: PremultipliedRgbaColor) {
        let k = (255 - c.alpha) as u16;
        self.r = (self.r as u16 * k / 255) as u8 + c.red;
        self.g = (self.g as u16 * k / 255) as u8 + c.green;
        self.b = (self.b as u16 * k / 255) as u8 + c.blue;
        self.a = (self.a as u16 * k / 255) as u8 + c.alpha;
    }
    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Px { b, g, r, a: 255 }
    }
    fn background() -> Self {
        Px::default() // transparent : l'îlot ne couvre que sa pilule
    }
}

/// Ce que devient une fenêtre Slint côté Wayland.
#[derive(Clone)]
pub enum Role {
    Layer {
        namespace: &'static str,
        layer: Layer,
        anchor: Anchor,
        /// Taille logique ; 0 dans un sens ancré des deux côtés = toute la longueur.
        size: (u32, u32),
        exclusive: i32,
        keyboard: KeyboardInteractivity,
        output: Option<String>,
    },
    Toplevel { title: String, app_id: &'static str, min: (u32, u32) },
    Lock { output: String },
}

pub struct DotWindow {
    window: Window,
    pub renderer: SoftwareRenderer,
    pub size: Cell<PhysicalSize>,
    pub dirty: Cell<bool>,
    pub visible: Cell<bool>,
    pub role: RefCell<Role>,
    /// Zone qui prend la souris, en points logiques ; None = toute la surface.
    pub input: Cell<Option<[i32; 4]>>,
    pub input_changed: Cell<bool>,
    /// Pour un calque : l'accès au clavier voulu, appliqué au prochain tour.
    pub keyboard: Cell<Option<KeyboardInteractivity>>,
    /// Appelé quand l'échelle de l'écran change (pour `Ui.dpr`).
    pub on_scale: RefCell<Option<Box<dyn Fn(f32)>>>,
}

impl DotWindow {
    pub fn set_input(&self, r: Option<[i32; 4]>) {
        if self.input.get() != r {
            self.input.set(r);
            self.input_changed.set(true);
            wake();
        }
    }
    pub fn set_keyboard(&self, k: KeyboardInteractivity) {
        self.keyboard.set(Some(k));
        wake();
    }
}

impl WindowAdapter for DotWindow {
    fn window(&self) -> &Window {
        &self.window
    }
    fn size(&self) -> PhysicalSize {
        self.size.get()
    }
    fn renderer(&self) -> &dyn Renderer {
        &self.renderer
    }
    fn request_redraw(&self) {
        self.dirty.set(true);
        wake();
    }
    fn set_visible(&self, visible: bool) -> Result<(), PlatformError> {
        self.visible.set(visible);
        CHANGED.with(|c| c.set(true));
        wake();
        Ok(())
    }
}

thread_local! {
    static NEXT_ROLE: RefCell<Option<Role>> = const { RefCell::new(None) };
    pub static WINDOWS: RefCell<Vec<Rc<DotWindow>>> = const { RefCell::new(Vec::new()) };
    /// Une fenêtre a été montrée ou cachée : les surfaces sont à revoir.
    pub static CHANGED: Cell<bool> = const { Cell::new(false) };
}

/// Crée un composant Slint dont la fenêtre prendra ce rôle.
pub fn with_role<T>(role: Role, f: impl FnOnce() -> T) -> T {
    NEXT_ROLE.with(|r| *r.borrow_mut() = Some(role));
    let out = f();
    NEXT_ROLE.with(|r| r.borrow_mut().take());
    out
}

/// La fenêtre Wayland derrière une fenêtre Slint.
pub fn adapter(w: &Window) -> Option<Rc<DotWindow>> {
    WINDOWS.with(|ws| ws.borrow().iter().find(|d| std::ptr::eq(&d.window, w)).cloned())
}

pub type Task = Box<dyn FnOnce() + Send>;
pub enum Msg {
    Run(Task),
    Quit,
}

static WAKE: std::sync::OnceLock<Sender<Msg>> = std::sync::OnceLock::new();
thread_local! {
    pub static RX: RefCell<Option<Channel<Msg>>> = const { RefCell::new(None) };
}

/// Réveille la boucle : il y a quelque chose à dessiner ou à revoir.
pub fn wake() {
    if let Some(tx) = WAKE.get() {
        let _ = tx.send(Msg::Run(Box::new(|| {})));
    }
}

pub struct DotPlatform {
    start: Instant,
}

impl DotPlatform {
    pub fn install() {
        let (tx, rx) = channel::channel();
        let _ = WAKE.set(tx);
        RX.with(|r| *r.borrow_mut() = Some(rx));
        slint::platform::set_platform(Box::new(DotPlatform { start: Instant::now() })).expect("platform");
    }
}

struct Proxy(Sender<Msg>);
impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        self.0.send(Msg::Quit).map_err(|_| EventLoopError::EventLoopTerminated)
    }
    fn invoke_from_event_loop(&self, event: Task) -> Result<(), EventLoopError> {
        self.0.send(Msg::Run(event)).map_err(|_| EventLoopError::EventLoopTerminated)
    }
}

impl Platform for DotPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let role = NEXT_ROLE.with(|r| r.borrow().clone()).unwrap_or(Role::Toplevel {
            title: "Dot".into(),
            app_id: "dot",
            min: (200, 200),
        });
        let w = Rc::new_cyclic(|weak: &std::rc::Weak<DotWindow>| DotWindow {
            window: Window::new(weak.clone() as std::rc::Weak<dyn WindowAdapter>),
            renderer: SoftwareRenderer::new_with_repaint_buffer_type(RepaintBufferType::ReusedBuffer),
            size: Cell::new(PhysicalSize::new(1, 1)),
            dirty: Cell::new(true),
            visible: Cell::new(false),
            role: RefCell::new(role),
            input: Cell::new(None),
            input_changed: Cell::new(true),
            keyboard: Cell::new(None),
            on_scale: RefCell::new(None),
        });
        WINDOWS.with(|ws| ws.borrow_mut().push(w.clone()));
        Ok(w)
    }
    fn run_event_loop(&self) -> Result<(), PlatformError> {
        crate::wl::run().map_err(|e| PlatformError::Other(e.to_string()))
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        WAKE.get().map(|tx| Box::new(Proxy(tx.clone())) as Box<dyn EventLoopProxy>)
    }
    fn duration_since_start(&self) -> core::time::Duration {
        self.start.elapsed()
    }
    /// Copier/coller des champs de texte, par wl-clipboard (le protocole data-control, sans focus à garder).
    /// La sélection primaire est ignorée : Slint la réécrit à chaque glissé de la souris.
    fn set_clipboard_text(&self, text: &str, clipboard: slint::platform::Clipboard) {
        if clipboard != slint::platform::Clipboard::DefaultClipboard {
            return;
        }
        let Ok(mut c) = std::process::Command::new("wl-copy").stdin(std::process::Stdio::piped()).spawn() else { return };
        let text = text.to_owned();
        std::thread::spawn(move || {
            use std::io::Write;
            if let Some(mut i) = c.stdin.take() {
                let _ = i.write_all(text.as_bytes());
            }
            let _ = c.wait();
        });
    }
    // ponytail: bloque la boucle le temps de wl-paste (quelques ms) ; une app source figée la figerait aussi.
    fn clipboard_text(&self, clipboard: slint::platform::Clipboard) -> Option<String> {
        if clipboard != slint::platform::Clipboard::DefaultClipboard {
            return None;
        }
        let out = std::process::Command::new("wl-paste").args(["-n", "-t", "text"]).stderr(std::process::Stdio::null()).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }
}
