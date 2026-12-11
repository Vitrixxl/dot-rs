//! La boucle Wayland : surfaces (calques, fenêtres, verrouillage), rendu dans les tampons
//! partagés, échelle fractionnaire, souris et clavier, et le fond d'écran dessiné à la main.
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result};
use slint::platform::{Key, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{LogicalPosition, LogicalSize, PhysicalSize};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputState},
    reexports::calloop::{EventLoop, LoopHandle, channel::Event as ChanEvent},
    reexports::calloop_wayland_source::WaylandSource,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
    },
    session_lock::{SessionLock, SessionLockHandler, SessionLockState, SessionLockSurface, SessionLockSurfaceConfigure},
    shell::{
        WaylandSurface,
        wlr_layer::{LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        xdg::{
            XdgShell,
            window::{Window as XdgWindow, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler, slot::{Buffer, SlotPool}},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    globals::{GlobalList, registry_queue_init},
    protocol::{wl_data_device, wl_data_device_manager, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
};
use wayland_protocols::wp::cursor_shape::v1::client::{wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1};
use wayland_protocols::wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};

use crate::platform::{CHANGED, DotWindow, Msg, Px, RX, Role, WINDOWS};

enum Kind {
    Layer(LayerSurface),
    Toplevel(XdgWindow),
    Lock(SessionLockSurface),
}

struct Surf {
    win: Rc<DotWindow>,
    kind: Kind,
    surface: wl_surface::WlSurface,
    viewport: Option<wp_viewport::WpViewport>,
    _fractional: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    scale120: u32,
    logical: (u32, u32),
    configured: bool,
    frame_pending: bool,
    buffer: Option<Buffer>,
}

impl Surf {
    fn physical(&self) -> (u32, u32) {
        let f = |v: u32| ((v * self.scale120 + 60) / 120).max(1);
        (f(self.logical.0), f(self.logical.1))
    }
    fn scale(&self) -> f32 {
        self.scale120 as f32 / 120.0
    }
    fn wl(&self) -> &wl_surface::WlSurface {
        &self.surface
    }
}

pub struct State {
    registry: RegistryState,
    seat: SeatState,
    output: OutputState,
    compositor: CompositorState,
    shm: Shm,
    layer_shell: Option<LayerShell>,
    xdg: XdgShell,
    lock_state: SessionLockState,
    pub lock: Option<SessionLock>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    fractional: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    cursor_shape: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    cursor_device: Option<wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>,
    pool: SlotPool,
    surfs: Vec<Surf>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pub(crate) pointer_on: Option<wl_surface::WlSurface>,
    // Glisser des fichiers vers d'autres applis (drag.rs).
    pub(crate) data_manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    pub(crate) data_device: Option<wl_data_device::WlDataDevice>,
    pub(crate) seat_obj: Option<wl_seat::WlSeat>,
    pub(crate) press_serial: u32,
    pub(crate) drag: Option<crate::drag::Drag>,
    keyboard_on: Option<wl_surface::WlSurface>,
    // La répétition des touches, faite ici : celle de sctk peut retirer son minuteur pendant que calloop
    // en retire déjà un (« RefCell already borrowed », plantage du 2026-12-10).
    repeat_info: (u32, u32), // délai (ms), touches par seconde
    repeat: Option<(u32, smithay_client_toolkit::reexports::calloop::RegistrationToken)>,
    pub wallpapers: Vec<crate::wallpaper::Wallpaper>,
    loop_handle: LoopHandle<'static, State>,
    pub exit: bool,
    started: bool,
}

thread_local! {
    static STATE_QH: std::cell::RefCell<Option<QueueHandle<State>>> = const { std::cell::RefCell::new(None) };
}

pub fn run() -> Result<()> {
    let conn = Connection::connect_to_env().context("no Wayland display")?;
    let (globals, queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<State> = EventLoop::try_new()?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), queue).insert(handle.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;

    // Les tâches des autres fils (services) et les réveils de Slint.
    let rx = RX.with(|r| r.borrow_mut().take()).context("platform not installed")?;
    handle
        .insert_source(rx, |ev, _, st: &mut State| match ev {
            ChanEvent::Msg(Msg::Run(f)) => f(),
            ChanEvent::Msg(Msg::Quit) | ChanEvent::Closed => st.exit = true,
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let shm = Shm::bind(&globals, &qh)?;
    let pool = SlotPool::new(1 << 20, &shm)?;
    let mut state = State {
        registry: RegistryState::new(&globals),
        seat: SeatState::new(&globals, &qh),
        output: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh)?,
        layer_shell: LayerShell::bind(&globals, &qh).ok(), // absent dans un cage de test
        xdg: XdgShell::bind(&globals, &qh)?,
        lock_state: SessionLockState::new(&globals, &qh),
        lock: None,
        viewporter: bind(&globals, &qh, 1),
        fractional: bind(&globals, &qh, 1),
        cursor_shape: bind(&globals, &qh, 1),
        cursor_device: None,
        shm,
        pool,
        surfs: Vec::new(),
        pointer: None,
        keyboard: None,
        pointer_on: None,
        data_manager: bind(&globals, &qh, 3),
        data_device: None,
        seat_obj: None,
        press_serial: 0,
        drag: None,
        keyboard_on: None,
        repeat_info: (600, 25),
        repeat: None,
        wallpapers: Vec::new(),
        loop_handle: handle.clone(),
        exit: false,
        started: false,
    };
    STATE_QH.with(|s| *s.borrow_mut() = Some(qh.clone()));
    event_loop.dispatch(Duration::from_millis(50), &mut state)?; // les écrans
    crate::shell::start(&mut state, &handle, &qh);
    state.started = true;
    crate::lock::resume();

    while !state.exit {
        slint::platform::update_timers_and_animations();
        crate::lock::poll(&mut state, &qh);
        state.poll_drag(&qh);
        state.sync(&qh);
        state.render(&qh);
        for w in state.wallpapers.iter_mut() {
            w.draw(&mut state.pool, &qh);
        }
        conn.flush()?;
        let timeout = if state.surfs.iter().any(|s| s.win.dirty.get() && !s.frame_pending && s.configured) {
            Some(Duration::ZERO)
        } else {
            slint::platform::duration_until_next_timer_update()
        };
        event_loop.dispatch(timeout, &mut state)?;
    }
    Ok(())
}

fn bind<I: Proxy + 'static>(g: &GlobalList, qh: &QueueHandle<State>, v: u32) -> Option<I>
where
    NoEvents: Dispatch2<I, State>,
{
    g.bind(qh, 1..=v, NoEvents).ok()
}

/// Les objets dont les événements ne nous servent pas.
pub struct NoEvents;
impl<I: Proxy> Dispatch2<I, State> for NoEvents {
    fn event(&self, _: &mut State, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<State>) {}
}

/// L'échelle fractionnaire voulue pour une surface.
pub struct Frac(wayland_client::backend::ObjectId);

impl State {
    pub fn outputs(&self) -> Vec<(String, wl_output::WlOutput, (i32, i32))> {
        self.output
            .outputs()
            .filter_map(|o| {
                let i = self.output.info(&o)?;
                let size = i.logical_size.unwrap_or((0, 0));
                Some((i.name.clone().unwrap_or_default(), o, size))
            })
            .collect()
    }

    fn output_named(&self, name: &str) -> Option<wl_output::WlOutput> {
        self.outputs().into_iter().find(|(n, _, _)| n == name).map(|(_, o, _)| o)
    }

    /// Crée les surfaces des fenêtres montrées, détruit celles des fenêtres cachées.
    fn sync(&mut self, qh: &QueueHandle<State>) {
        if CHANGED.with(|c| c.replace(false)) {
            self.surfs.retain(|s| {
                if s.win.visible.get() {
                    return true;
                }
                // Une surface de verrouillage ne se vide pas (erreur de protocole) : on la détruit seulement.
                if !matches!(s.kind, Kind::Lock(_)) {
                    s.surface.attach(None, 0, 0);
                    s.surface.commit();
                }
                false
            });
            let wins: Vec<_> = WINDOWS.with(|ws| ws.borrow().clone());
            for w in wins {
                if w.visible.get() && !self.surfs.iter().any(|s| Rc::ptr_eq(&s.win, &w)) {
                    self.create(w, qh);
                }
            }
            WINDOWS.with(|ws| ws.borrow_mut().retain(|w| Rc::strong_count(w) > 1));
        }
        for s in &mut self.surfs {
            // Pas avant la première image : valider une surface de verrouillage vide est une erreur
            // de protocole (Hyprland couperait Dot, et l'écran resterait verrouillé sans rien dessus).
            if s.buffer.is_some() && s.win.input_changed.replace(false) {
                match s.win.input.get() {
                    Some([x, y, w, h]) => {
                        if let Ok(r) = Region::new(&self.compositor) {
                            r.add(x, y, w, h);
                            s.surface.set_input_region(Some(r.wl_region()));
                        }
                    }
                    None => s.surface.set_input_region(None),
                }
                s.surface.commit();
            }
            if let (Some(k), Kind::Layer(l)) = (s.win.keyboard.take(), &s.kind) {
                l.set_keyboard_interactivity(k);
                l.commit();
            }
        }
    }

    fn create(&mut self, win: Rc<DotWindow>, qh: &QueueHandle<State>) {
        let surface = self.compositor.create_surface(qh);
        let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(&surface, qh, NoEvents));
        let fractional = self.fractional.as_ref().map(|f| f.get_fractional_scale(&surface, qh, Frac(surface.id())));
        let role = win.role.borrow().clone();
        let (kind, logical) = match role {
            Role::Layer { namespace, layer, anchor, size, exclusive, keyboard, output } => {
                // Son écran n'existe plus (débranché) : pas de surface, sinon elle atterrirait sur un autre écran.
                if output.as_ref().is_some_and(|n| self.output_named(n).is_none()) {
                    return;
                }
                let out = output.and_then(|n| self.output_named(&n));
                let Some(shell) = self.layer_shell.as_ref() else { return };
                let l = shell.create_layer_surface(qh, surface.clone(), layer, Some(namespace), out.as_ref());
                l.set_anchor(anchor);
                l.set_size(size.0, size.1);
                l.set_exclusive_zone(exclusive);
                l.set_keyboard_interactivity(keyboard);
                l.commit();
                (Kind::Layer(l), size)
            }
            Role::Toplevel { title, app_id, min } => {
                let w = self.xdg.create_window(surface.clone(), WindowDecorations::RequestServer, qh);
                w.set_title(title);
                w.set_app_id(app_id);
                w.set_min_size(Some(min));
                w.commit();
                let s = win.window().size().to_logical(1.0);
                (Kind::Toplevel(w), (s.width.max(min.0 as f32) as u32, s.height.max(min.1 as f32) as u32))
            }
            Role::Lock { output } => {
                let (Some(lock), Some(out)) = (self.lock.as_ref(), self.output_named(&output)) else { return };
                (Kind::Lock(lock.create_lock_surface(surface.clone(), &out, qh)), (1, 1))
            }
        };
        self.surfs.push(Surf {
            win,
            kind,
            surface,
            viewport,
            _fractional: fractional,
            // DOT_SCALE=1.25 : l'échelle quand le compositeur n'en donne pas (le cage de l'écran de connexion).
            scale120: std::env::var("DOT_SCALE").ok().and_then(|v| v.parse::<f32>().ok()).map_or(120, |k| (k * 120.0).round() as u32),
            logical,
            configured: false,
            frame_pending: false,
            buffer: None,
        });
    }

    fn surf(&mut self, surface: &wl_surface::WlSurface) -> Option<&mut Surf> {
        self.surfs.iter_mut().find(|s| s.wl() == surface)
    }

    fn configured(&mut self, surface: &wl_surface::WlSurface, w: u32, h: u32) {
        let Some(s) = self.surf(surface) else { return };
        if w > 0 && h > 0 {
            s.logical = (w, h);
        }
        s.configured = true;
        s.resized();
    }

    fn render(&mut self, qh: &QueueHandle<State>) {
        for s in self.surfs.iter_mut() {
            if !s.configured || s.frame_pending {
                continue;
            }
            if !s.win.dirty.get() && !s.win.window().has_active_animations() {
                continue;
            }
            let (w, h) = s.physical();
            // Taille changée, ou le compositeur garde encore l'ancien (wlroots le garde jusqu'au suivant) :
            // un tampon neuf, redessiné en entier.
            let pool = &mut self.pool;
            if s.buffer.as_ref().is_none_or(|b| b.height() != h as i32 || b.stride() != w as i32 * 4 || b.canvas(pool).is_none()) {
                s.buffer = self.pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888).ok().map(|b| b.0);
                s.win.renderer.set_repaint_buffer_type(slint::platform::software_renderer::RepaintBufferType::NewBuffer);
            }
            let Some(buf) = s.buffer.as_mut() else { continue };
            let Some(canvas) = buf.canvas(&mut self.pool) else { continue };
            s.win.dirty.set(false);
            let px: &mut [Px] = unsafe { std::slice::from_raw_parts_mut(canvas.as_mut_ptr() as *mut Px, (w * h) as usize) };
            let region = s.win.renderer.render(px, w as usize);
            s.win.renderer.set_repaint_buffer_type(slint::platform::software_renderer::RepaintBufferType::ReusedBuffer);
            for (o, sz) in region.iter() {
                s.surface.damage_buffer(o.x, o.y, sz.width as i32, sz.height as i32);
            }
            let _ = buf.attach_to(&s.surface);
            if let Some(v) = &s.viewport {
                v.set_destination(s.logical.0 as i32, s.logical.1 as i32);
            } else {
                s.surface.set_buffer_scale(1);
            }
            s.surface.frame(qh, FrameCallbackData(s.surface.clone()));
            s.frame_pending = true;
            s.surface.commit();
            if std::env::var_os("DOT_TIMING").is_some() {
                let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() % 100_000_000).unwrap_or(0) as f64 / 1000.0;
                eprintln!("shot {ms:>10.1} ms  frame {}x{}", w, h);
            }
        }
    }

    /// La fenêtre Slint derrière une surface.
    pub(crate) fn window_of(&self, surface: &wl_surface::WlSurface) -> Option<Rc<DotWindow>> {
        self.surfs.iter().find(|s| &s.surface == surface).map(|s| s.win.clone())
    }
    pub fn pool(&mut self) -> &mut SlotPool {
        &mut self.pool
    }
    pub fn compositor(&self) -> &CompositorState {
        &self.compositor
    }
    pub fn layer_shell(&self) -> Option<&LayerShell> {
        self.layer_shell.as_ref()
    }
    pub fn viewporter(&self) -> Option<&wp_viewporter::WpViewporter> {
        self.viewporter.as_ref()
    }

    pub fn start_lock(&mut self, qh: &QueueHandle<State>) {
        if self.lock.is_none() {
            self.lock = self.lock_state.lock(qh).ok();
        }
    }
    pub fn end_lock(&mut self) {
        if let Some(l) = self.lock.take() {
            l.unlock();
        }
    }
}

impl Surf {
    fn resized(&mut self) {
        let (w, h) = self.physical();
        self.win.size.set(PhysicalSize::new(w, h));
        let win = self.win.window();
        win.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: self.scale() });
        if let Some(f) = self.win.on_scale.borrow().as_ref() {
            f(self.scale());
        }
        win.dispatch_event(WindowEvent::Resized { size: LogicalSize::new(self.logical.0 as f32, self.logical.1 as f32) });
        self.win.dirty.set(true);
    }
}

pub fn qh() -> QueueHandle<State> {
    STATE_QH.with(|s| s.borrow().clone()).expect("wayland not running")
}

// ── Échelle fractionnaire, viewport, forme du curseur ───────────────────────

impl Dispatch2<wp_fractional_scale_v1::WpFractionalScaleV1, State> for Frac {
    fn event(
        &self,
        st: &mut State,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        let id = &self.0;
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            if let Some(s) = st.surfs.iter_mut().find(|s| &s.surface.id() == id) {
                if s.scale120 != scale {
                    s.scale120 = scale;
                    s.buffer = None;
                    s.resized();
                }
            }
            for w in st.wallpapers.iter_mut() {
                w.scale_changed(id, scale);
            }
        }
    }
}

// ── sctk ────────────────────────────────────────────────────────────────────

impl CompositorHandler for State {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        if self.fractional.is_some() {
            return; // l'échelle fractionnaire fait foi
        }
        if let Some(s) = self.surf(surface) {
            s.scale120 = factor as u32 * 120;
            s.buffer = None;
            s.resized();
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if let Some(s) = self.surf(surface) {
            s.frame_pending = false;
            if s.win.window().has_active_animations() {
                s.win.dirty.set(true);
            }
        }
        for w in self.wallpapers.iter_mut() {
            w.frame_done(surface);
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output
    }
    fn new_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: wl_output::WlOutput) {
        if self.started {
            crate::shell::outputs_changed(self, qh);
        }
    }
    fn update_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: wl_output::WlOutput) {
        if self.started {
            crate::shell::outputs_changed(self, qh);
        }
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, o: wl_output::WlOutput) {
        if let Some(name) = self.output.info(&o).and_then(|i| i.name) {
            crate::shell::output_gone(&name);
        }
    }
}

impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.surfs.retain(|s| s.wl() != layer.wl_surface());
        self.wallpapers.retain(|w| w.surface() != layer.wl_surface());
    }
    fn configure(&mut self, _: &Connection, qh: &QueueHandle<Self>, layer: &LayerSurface, c: LayerSurfaceConfigure, _: u32) {
        let surface = layer.wl_surface().clone();
        if let Some(w) = self.wallpapers.iter_mut().find(|w| w.surface() == &surface) {
            w.configure(c.new_size);
            w.draw(&mut self.pool, qh);
            return;
        }
        self.configured(&surface, c.new_size.0, c.new_size.1);
    }
}

impl WindowHandler for State {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &XdgWindow) {
        if let Some(s) = self.surf(window.wl_surface()) {
            s.win.window().dispatch_event(WindowEvent::CloseRequested);
        }
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &XdgWindow, c: WindowConfigure, _: u32) {
        let surface = window.wl_surface().clone();
        let (w, h) = c.new_size;
        self.configured(&surface, w.map_or(0, |v| v.get()), h.map_or(0, |v| v.get()));
    }
}

impl SessionLockHandler for State {
    fn locked(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        crate::lock::session_locked(self);
    }
    fn finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        self.lock = None;
        crate::lock::session_finished();
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, s: SessionLockSurface, c: SessionLockSurfaceConfigure, _: u32) {
        self.configured(&s.wl_surface().clone(), c.new_size.0, c.new_size.1);
    }
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        self.seat_obj.get_or_insert_with(|| seat.clone());
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat.get_keyboard(qh, &seat, None).ok();
        }
        if cap == Capability::Pointer && self.pointer.is_none() {
            let p = self.seat.get_pointer(qh, &seat).ok();
            if let (Some(p), Some(m)) = (&p, &self.cursor_shape) {
                self.cursor_device = Some(m.get_pointer(p, qh, NoEvents));
            }
            self.pointer = p;
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard {
            self.stop_repeat();
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
        if cap == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for State {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for e in events {
            for w in self.wallpapers.iter_mut() {
                w.pointer(&e.surface, &e.kind, e.position);
            }
            if matches!(e.kind, PointerEventKind::Press { .. }) {
                self.end_drag(); // un clic : s'il restait un glisser en mémoire, il est fini depuis longtemps
            }
            let Some(s) = self.surfs.iter().find(|s| s.surface == e.surface) else { continue };
            // L'accueil couvre le fond : il lui passe la souris, pour que les points s'allument toujours.
            if let crate::platform::Role::Layer { namespace: "dot-home", output: Some(out), .. } = &*s.win.role.borrow() {
                for w in self.wallpapers.iter_mut() {
                    w.pointer_over_home(out, &e.kind, e.position);
                }
            }
            let win = s.win.window();
            let position = LogicalPosition::new(e.position.0 as f32, e.position.1 as f32);
            match e.kind {
                PointerEventKind::Enter { serial } => {
                    self.pointer_on = Some(e.surface.clone());
                    if let Some(d) = &self.cursor_device {
                        d.set_shape(serial, wp_cursor_shape_device_v1::Shape::Default);
                    }
                    win.dispatch_event(WindowEvent::PointerMoved { position });
                }
                PointerEventKind::Leave { .. } => {
                    self.pointer_on = None;
                    // Un glisser vient d'en partir : Slint garde le sien, drag.rs lui dira la suite.
                    if !self.dragging_from(&e.surface) {
                        win.dispatch_event(WindowEvent::PointerExited);
                    }
                }
                PointerEventKind::Motion { .. } => win.dispatch_event(WindowEvent::PointerMoved { position }),
                PointerEventKind::Press { button, serial, .. } => {
                    self.press_serial = serial;
                    win.dispatch_event(WindowEvent::PointerPressed { position, button: button_of(button) })
                }
                PointerEventKind::Release { button, .. } => win.dispatch_event(WindowEvent::PointerReleased { position, button: button_of(button) }),
                PointerEventKind::Axis { horizontal, vertical, .. } => {
                    let d = |a: smithay_client_toolkit::seat::pointer::AxisScroll| {
                        if a.absolute != 0.0 { -a.absolute as f32 } else { -(a.discrete as f32) * 40.0 }
                    };
                    win.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: d(horizontal), delta_y: d(vertical) });
                }
            }
        }
    }
}

fn button_of(b: u32) -> PointerEventButton {
    match b {
        0x110 => PointerEventButton::Left,
        0x111 => PointerEventButton::Right,
        0x112 => PointerEventButton::Middle,
        0x113 => PointerEventButton::Back,
        0x114 => PointerEventButton::Forward,
        _ => PointerEventButton::Other,
    }
}

impl KeyboardHandler for State {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {
        self.keyboard_on = Some(surface.clone());
        if let Some(s) = self.surf(surface) {
            s.win.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
        }
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, _: u32) {
        if let Some(s) = self.surf(surface) {
            s.win.window().dispatch_event(WindowEvent::WindowActiveChanged(false));
        }
        self.keyboard_on = None;
        self.stop_repeat();
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, ev: KeyEvent) {
        self.stop_repeat();
        self.key(ev.clone(), true, false);
        let (delay, rate) = self.repeat_info;
        if rate == 0 || ev.keysym.is_modifier_key() {
            return;
        }
        let code = ev.raw_code;
        let gap = std::time::Duration::from_millis(1000 / rate as u64);
        // Le minuteur ne garde que la touche : le retirer ne déclenche rien d'autre.
        let timer = smithay_client_toolkit::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_millis(delay as u64));
        if let Ok(t) = self.loop_handle.insert_source(timer, move |_, _, st: &mut State| {
            st.key(ev.clone(), true, true);
            smithay_client_toolkit::reexports::calloop::timer::TimeoutAction::ToDuration(gap)
        }) {
            self.repeat = Some((code, t));
        }
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, ev: KeyEvent) {
        if self.repeat.is_some_and(|r| r.0 == ev.raw_code) {
            self.stop_repeat();
        }
        self.key(ev, false, false);
    }
    fn update_repeat_info(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, info: smithay_client_toolkit::seat::keyboard::RepeatInfo) {
        self.repeat_info = match info {
            smithay_client_toolkit::seat::keyboard::RepeatInfo::Repeat { rate, delay } => (delay, rate.get()),
            smithay_client_toolkit::seat::keyboard::RepeatInfo::Disable => (0, 0),
        };
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, m: Modifiers, _: RawModifiers, _: u32) {
        // Gardés pour que Ctrl+C donne « c » plutôt qu'un caractère de contrôle.
        MODS.with(|c| c.set((m.ctrl, m.alt)));
    }
}

thread_local! {
    static MODS: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

impl State {
    fn stop_repeat(&mut self) {
        if let Some((_, t)) = self.repeat.take() {
            self.loop_handle.remove(t);
        }
    }
    fn key(&mut self, ev: KeyEvent, down: bool, repeat: bool) {
        let Some(on) = self.keyboard_on.clone() else { return };
        let Some(s) = self.surf(&on) else { return };
        let Some(text) = key_text(&ev, MODS.with(|m| m.get())) else { return };
        let win = s.win.window();
        win.dispatch_event(if !down {
            WindowEvent::KeyReleased { text }
        } else if repeat {
            WindowEvent::KeyPressRepeated { text }
        } else {
            WindowEvent::KeyPressed { text }
        });
    }
}

fn key_text(ev: &KeyEvent, (ctrl, alt): (bool, bool)) -> Option<slint::SharedString> {
    let k = match ev.keysym {
        Keysym::Escape => Key::Escape,
        Keysym::Return | Keysym::KP_Enter => Key::Return,
        Keysym::BackSpace => Key::Backspace,
        Keysym::Tab => Key::Tab,
        Keysym::ISO_Left_Tab => Key::Backtab,
        Keysym::Delete | Keysym::KP_Delete => Key::Delete,
        Keysym::Up | Keysym::KP_Up => Key::UpArrow,
        Keysym::Down | Keysym::KP_Down => Key::DownArrow,
        Keysym::Left | Keysym::KP_Left => Key::LeftArrow,
        Keysym::Right | Keysym::KP_Right => Key::RightArrow,
        Keysym::Home | Keysym::KP_Home => Key::Home,
        Keysym::End | Keysym::KP_End => Key::End,
        Keysym::Page_Up | Keysym::KP_Page_Up => Key::PageUp,
        Keysym::Page_Down | Keysym::KP_Page_Down => Key::PageDown,
        Keysym::Shift_L => Key::Shift,
        Keysym::Shift_R => Key::ShiftR,
        Keysym::Control_L => Key::Control,
        Keysym::Control_R => Key::ControlR,
        Keysym::Alt_L | Keysym::Alt_R => Key::Alt,
        Keysym::Super_L | Keysym::Super_R => Key::Meta,
        Keysym::F1 => Key::F1,
        Keysym::F2 => Key::F2,
        Keysym::F3 => Key::F3,
        Keysym::F4 => Key::F4,
        Keysym::F5 => Key::F5,
        Keysym::F6 => Key::F6,
        Keysym::F7 => Key::F7,
        Keysym::F8 => Key::F8,
        Keysym::F9 => Key::F9,
        Keysym::F10 => Key::F10,
        Keysym::F11 => Key::F11,
        Keysym::F12 => Key::F12,
        _ => {
            // Avec Ctrl ou Alt, la lettre elle-même, pas le caractère de contrôle.
            if ctrl || alt {
                return ev.keysym.key_char().map(|c| c.to_lowercase().collect::<String>().into());
            }
            return ev.utf8.as_ref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control)).map(|t| t.as_str().into())
                .or_else(|| ev.keysym.key_char().filter(|c| !c.is_control()).map(|c| c.to_string().into()));
        }
    };
    Some(k.into())
}

smithay_client_toolkit::delegate_dispatch2!(State);
delegate_registry!(State);

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

pub fn fractional_for(
    st: &State,
    surface: &wl_surface::WlSurface,
    qh: &QueueHandle<State>,
) -> Option<wp_fractional_scale_v1::WpFractionalScaleV1> {
    st.fractional.as_ref().map(|f| f.get_fractional_scale(surface, qh, Frac(surface.id())))
}
