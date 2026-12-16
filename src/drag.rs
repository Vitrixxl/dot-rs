//! Glisser des fichiers hors d'une fenêtre Dot (vers le navigateur, un terminal, un autre gestionnaire).
//! Slint garde son glisser interne (vers les dossiers de la fenêtre) ; on lance en même temps un vrai
//! glisser Wayland. Tant qu'il survole notre fenêtre, ses événements sont rendus à Slint comme des
//! mouvements de souris ; lâché ailleurs, l'autre appli lit la liste des fichiers.
use std::cell::{Cell, RefCell};
use std::io::Write;
use std::sync::Arc;

use slint::platform::{PointerEventButton, WindowAdapter, WindowEvent};
use slint::LogicalPosition;
use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::backend::ObjectData;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::{wl_data_device, wl_data_offer, wl_data_source, wl_shm, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};

use crate::wl::{NoEvents, State};

thread_local! {
    static WANTED: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    /// Où en est le glisser dans sa fenêtre (hors d'elle : très loin) ; rien s'il n'y en a pas.
    static AT: Cell<Option<(f32, f32)>> = const { Cell::new(None) };
}

/// Demande à glisser ces fichiers (chemins) : pris en compte au prochain tour de la boucle.
pub fn start(paths: Vec<String>) {
    if !paths.is_empty() {
        WANTED.with(|w| *w.borrow_mut() = Some(paths));
        AT.set(Some((-10_000.0, -10_000.0)));
        crate::platform::wake();
    }
}

pub fn at() -> Option<(f32, f32)> {
    AT.get()
}

/// Un glisser en cours.
pub struct Drag {
    source: wl_data_source::WlDataSource,
    origin: wl_surface::WlSurface,
    _icon: Option<(wl_surface::WlSurface, smithay_client_toolkit::shm::slot::Buffer)>,
    offer: Option<wl_data_offer::WlDataOffer>, // quand il survole notre propre fenêtre
    at: (f32, f32),
}

fn uri(p: &str) -> String {
    let mut out = String::from("file://");
    for b in p.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Ce que la source envoie à qui reçoit : la liste d'adresses, ou les chemins en texte.
struct Source(Vec<String>);

impl Dispatch2<wl_data_source::WlDataSource, State> for Source {
    fn event(&self, st: &mut State, _: &wl_data_source::WlDataSource, ev: wl_data_source::Event, _: &Connection, _: &QueueHandle<State>) {
        match ev {
            wl_data_source::Event::Send { mime_type, fd } => {
                let text = if mime_type == "text/uri-list" {
                    self.0.iter().map(|p| uri(p) + "\r\n").collect::<String>()
                } else {
                    self.0.join("\n")
                };
                // À part : un receveur lent ne doit pas figer le bureau.
                std::thread::spawn(move || { let _ = std::fs::File::from(fd).write_all(text.as_bytes()); });
            }
            wl_data_source::Event::Cancelled | wl_data_source::Event::DndFinished => st.end_drag(),
            _ => {}
        }
    }
}

/// Le périphérique de données du siège : on n'y lit que ce qui concerne notre propre glisser.
pub struct Device;

impl Dispatch2<wl_data_device::WlDataDevice, State> for Device {
    fn event(&self, st: &mut State, _: &wl_data_device::WlDataDevice, ev: wl_data_device::Event, _: &Connection, _: &QueueHandle<State>) {
        use wl_data_device::Event;
        match ev {
            Event::Enter { serial, surface, x, y, id } => {
                let ours = st.drag.as_ref().is_some_and(|d| d.origin == surface);
                match (id, ours) {
                    (Some(offer), true) => {
                        // Notre glisser revient sur sa fenêtre : on l'accepte, Slint choisira le dossier.
                        offer.accept(serial, Some("text/uri-list".into()));
                        if offer.version() >= 3 {
                            offer.set_actions(DndAction::Copy | DndAction::Move, DndAction::Move);
                        }
                        if let Some(d) = st.drag.as_mut() {
                            d.offer = Some(offer);
                        }
                        st.drag_moved(x as f32, y as f32);
                    }
                    (Some(offer), false) => offer.destroy(), // le glisser d'une autre appli : pas pris ici
                    _ => {}
                }
            }
            Event::Motion { x, y, .. } => {
                if st.drag.as_ref().is_some_and(|d| d.offer.is_some()) {
                    st.drag_moved(x as f32, y as f32);
                }
            }
            Event::Leave => {
                if let Some(o) = st.drag.as_mut().and_then(|d| d.offer.take()) {
                    o.destroy();
                    st.drag_moved(-10_000.0, -10_000.0); // plus aucun dossier sous la souris
                }
            }
            Event::Drop => {
                let Some((offer, origin, at)) = st.drag.as_mut().and_then(|d| Some((d.offer.take()?, d.origin.clone(), d.at))) else { return };
                // Lâché dans notre fenêtre : pour Slint, le bouton se relève là, et son dossier reçoit.
                st.pointer_event(&origin, WindowEvent::PointerReleased { position: LogicalPosition::new(at.0, at.1), button: PointerEventButton::Left });
                if offer.version() >= 3 {
                    offer.finish();
                }
                offer.destroy();
            }
            Event::Selection { id: Some(offer) } => offer.destroy(), // le presse-papiers passe par wl-clipboard
            _ => {}
        }
    }

    fn event_created_child(_: u16, qh: &QueueHandle<State>) -> Arc<dyn ObjectData> {
        qh.make_data::<wl_data_offer::WlDataOffer, _>(NoEvents)
    }
}

impl State {
    /// À chaque tour de boucle : lance le glisser demandé, s'il y en a un.
    pub fn poll_drag(&mut self, qh: &QueueHandle<State>) {
        let Some(paths) = WANTED.with(|w| w.borrow_mut().take()) else { return };
        let (Some(manager), Some(seat), Some(origin)) = (self.data_manager.clone(), self.seat_obj.clone(), self.pointer_on.clone()) else { return AT.set(None) };
        if self.drag.is_some() {
            return;
        }
        if self.data_device.is_none() {
            self.data_device = Some(manager.get_data_device(&seat, qh, Device));
        }
        let Some(device) = self.data_device.clone() else { return };
        let count = paths.len();
        let source = manager.create_data_source(qh, Source(paths));
        source.offer("text/uri-list".into());
        source.offer("text/plain;charset=utf-8".into());
        source.offer("text/plain".into());
        if source.version() >= 3 {
            source.set_actions(DndAction::Copy | DndAction::Move);
        }
        let icon = self.drag_icon(qh, count);
        device.start_drag(Some(&source), &origin, icon.as_ref().map(|i| &i.0), self.press_serial);
        // L'icône ne peut recevoir son image qu'une fois devenue « icône de glisser ».
        if let Some((s, b)) = &icon {
            let _ = b.attach_to(s);
            s.damage_buffer(0, 0, i32::MAX, i32::MAX);
            s.commit();
        }
        self.drag = Some(Drag { source, origin, _icon: icon, offer: None, at: (0.0, 0.0) });
    }

    /// Une petite tuile claire sous la souris, avec un point par fichier (trois au plus).
    fn drag_icon(&mut self, qh: &QueueHandle<State>, count: usize) -> Option<(wl_surface::WlSurface, smithay_client_toolkit::shm::slot::Buffer)> {
        const S: i32 = 44;
        let (buffer, canvas) = self.pool().create_buffer(S, S, S * 4, wl_shm::Format::Argb8888).ok()?;
        let dots = count.min(3) as i32;
        for y in 0..S {
            for x in 0..S {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                // Un carré arrondi (rayon 12)…
                let (qx, qy) = ((fx - 22.0).abs() - 10.0, (fy - 22.0).abs() - 10.0);
                let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - 12.0;
                let a = (0.5 - d).clamp(0.0, 1.0) * 0.94;
                // …et ses points sombres, alignés au milieu.
                let dot = (0..dots).any(|i| {
                    let cx = 22.0 + (i as f32 - (dots - 1) as f32 / 2.0) * 9.0;
                    ((fx - cx).powi(2) + (fy - 22.0).powi(2)).sqrt() < 2.6
                });
                let v = if dot { 20.0 } else { 242.0 } * a;
                let i = ((y * S + x) * 4) as usize;
                canvas[i..i + 4].copy_from_slice(&[v as u8, v as u8, v as u8, (a * 255.0) as u8]);
            }
        }
        Some((self.compositor().create_surface(qh), buffer))
    }

    /// Notre glisser bouge au-dessus de sa fenêtre : pour Slint, c'est la souris.
    fn drag_moved(&mut self, x: f32, y: f32) {
        let Some(origin) = self.drag.as_mut().map(|d| { d.at = (x, y); d.origin.clone() }) else { return };
        AT.set(Some((x, y)));
        self.pointer_event(&origin, WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
    }

    fn pointer_event(&mut self, surface: &wl_surface::WlSurface, ev: WindowEvent) {
        if let Some(win) = self.window_of(surface) {
            win.window().dispatch_event(ev);
        }
    }

    /// Fini (lâché quelque part, ou annulé) : Slint oublie son glisser interne.
    pub(crate) fn end_drag(&mut self) {
        if let Some(d) = self.drag.take() {
            AT.set(None);
            d.source.destroy();
            if let Some(o) = d.offer {
                o.destroy();
            }
            self.pointer_event(&d.origin, WindowEvent::PointerExited);
        }
    }

    /// Un glisser est-il parti de cette surface ? (Elle perd alors la souris sans que Slint doive le savoir.)
    pub fn dragging_from(&self, surface: &wl_surface::WlSurface) -> bool {
        self.drag.as_ref().is_some_and(|d| &d.origin == surface)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn uris_are_escaped() {
        assert_eq!(super::uri("/home/a b/é.txt"), "file:///home/a%20b/%C3%A9.txt");
    }
}
