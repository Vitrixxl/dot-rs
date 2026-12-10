//! Le fond : des points gris sur du noir, qui s'allument autour du curseur.
//! Dessiné à la main, sans Slint : une image fixe, et seul le carré autour du curseur est repeint.
use smithay_client_toolkit::{
    seat::pointer::PointerEventKind,
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerSurface},
    },
    shm::slot::{Buffer, SlotPool},
};
use wayland_client::{Proxy, QueueHandle, protocol::{wl_output, wl_shm, wl_surface}};
use wayland_protocols::wp::{fractional_scale::v1::client::wp_fractional_scale_v1, viewporter::client::wp_viewport};

use crate::wl::State;

const STEP: f32 = 24.0; // d'un point à l'autre, en points logiques
const DOT: f32 = 2.8; // rayon
const REACH: f32 = 180.0; // portée de la lumière
const PUSH: f32 = 9.0; // de combien le curseur écarte les points les plus proches
const BASE: f32 = 66.0; // gris des points (#424246)
// L'accueil écarte les points autour de ses cartes, sur un ressort, et lance une onde en arrivant.
const FIELD_PUSH: f32 = 12.0; // écart au bord des cartes
const FIELD_REACH: f32 = 110.0; // jusqu'où les points sentent les cartes
const WAVE_SPEED: f32 = 1300.0; // points logiques par seconde
const WAVE_LIFE: f32 = 1.1; // secondes

thread_local! {
    static HOME: std::cell::RefCell<std::collections::HashSet<String>> = std::cell::RefCell::new(Default::default());
}

/// L'accueil apparaît (ou part) sur cette sortie : le fond réagit.
pub fn home(output: &str, shown: bool) {
    let changed = HOME.with(|h| if shown { h.borrow_mut().insert(output.to_string()) } else { h.borrow_mut().remove(output) });
    if changed {
        crate::platform::wake();
    }
}

pub struct Wallpaper {
    name: String,
    field: f32, // 0 : pas d'accueil, 1 : les cartes sont là (dépasse un peu, c'est un ressort)
    speed: f32,
    wave: Option<f32>, // depuis combien de temps l'onde court
    shown_for: f32,    // depuis combien de temps l'accueil est là
    cover: f32,        // 1 : les points sous les cartes sont éteints (une fois les cartes posées)
    layer: LayerSurface,
    viewport: Option<wp_viewport::WpViewport>,
    _fractional: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    scale120: u32,
    logical: (u32, u32),
    size: (usize, usize),
    buffer: Option<Buffer>,
    mask: Vec<u8>,
    grid: (f32, f32, f32, f32), // origine x, y, pas, rayon (pixels)
    cursor: Option<(f32, f32)>,
    lit: Option<[usize; 4]>, // le carré éclairé au dernier dessin
    glow: f32,
    target: f32,
    full: bool,
    moved: bool,
    frame_pending: bool,
    configured: bool,
    last: std::time::Instant,
}

impl Wallpaper {
    pub fn new(st: &mut State, qh: &QueueHandle<State>, output: &wl_output::WlOutput, name: String) -> Option<Self> {
        let surface = st.compositor().create_surface(qh);
        let viewport = st.viewporter().map(|v| v.get_viewport(&surface, qh, crate::wl::NoEvents));
        let fractional = crate::wl::fractional_for(st, &surface, qh);
        let layer = st.layer_shell()?.create_layer_surface(qh, surface, Layer::Background, Some("dot-wallpaper"), Some(output));
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.commit();
        Some(Wallpaper {
            name,
            field: 0.0,
            speed: 0.0,
            wave: None,
            shown_for: 0.0,
            cover: 0.0,
            layer,
            viewport,
            _fractional: fractional,
            scale120: 120,
            logical: (0, 0),
            size: (0, 0),
            buffer: None,
            mask: Vec::new(),
            grid: (0.0, 0.0, 1.0, 1.0),
            cursor: None,
            lit: None,
            glow: 0.0,
            target: 0.0,
            full: true,
            moved: false,
            frame_pending: false,
            configured: false,
            last: std::time::Instant::now(),
        })
    }

    pub fn surface(&self) -> &wl_surface::WlSurface {
        self.layer.wl_surface()
    }

    pub fn configure(&mut self, size: (u32, u32)) {
        // DOT_WALL_CURSOR=x,y : un curseur fixe, pour regarder l'effet sans souris (banc d'essai).
        if let Some((x, y)) = std::env::var("DOT_WALL_CURSOR").ok().and_then(|v| v.split_once(',').map(|(a, b)| (a.parse::<f32>().unwrap_or(0.0), b.parse::<f32>().unwrap_or(0.0)))) {
            let k = self.k();
            self.cursor = Some((x * k, y * k));
            self.target = 1.0;
            self.moved = true;
        }
        self.logical = size;
        self.configured = true;
        self.resize();
    }

    pub fn scale_changed(&mut self, id: &wayland_client::backend::ObjectId, scale: u32) {
        if &self.surface().id() == id && scale != self.scale120 {
            self.scale120 = scale;
            self.resize();
        }
    }

    fn k(&self) -> f32 {
        self.scale120 as f32 / 120.0
    }

    fn resize(&mut self) {
        let k = self.k();
        let (w, h) = (((self.logical.0 as f32) * k).round() as usize, ((self.logical.1 as f32) * k).round() as usize);
        if (w, h) == self.size || w == 0 || h == 0 {
            return;
        }
        self.size = (w, h);
        self.buffer = None;
        // La couverture de chaque point, une fois pour toutes.
        let mut mask = vec![0u8; w * h];
        let (step, r) = (STEP * k, DOT * k);
        let ox = ((self.logical.0 as f32 % STEP) / 2.0).floor() * k;
        let oy = ((self.logical.1 as f32 % STEP) / 2.0).floor() * k;
        self.grid = (ox, oy, step, r);
        let mut cy = oy;
        while cy <= h as f32 + r {
            let mut cx = ox;
            while cx <= w as f32 + r {
                let (x0, x1) = ((cx - r - 1.0).max(0.0) as usize, ((cx + r + 1.0) as usize).min(w));
                let (y0, y1) = ((cy - r - 1.0).max(0.0) as usize, ((cy + r + 1.0) as usize).min(h));
                for y in y0..y1 {
                    for x in x0..x1 {
                        let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                        let a = (r + 0.5 - d).clamp(0.0, 1.0);
                        let m = &mut mask[y * w + x];
                        *m = (*m).max((a * 255.0) as u8);
                    }
                }
                cx += step;
            }
            cy += step;
        }
        self.mask = mask;
        self.full = true;
    }

    pub fn pointer(&mut self, surface: &wl_surface::WlSurface, kind: &PointerEventKind, pos: (f64, f64)) {
        if surface != self.surface() {
            return;
        }
        let k = self.k();
        match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.cursor = Some((pos.0 as f32 * k, pos.1 as f32 * k));
                self.target = 1.0;
                self.moved = true;
            }
            PointerEventKind::Leave { .. } => self.target = 0.0, // s'éteint sur place
            _ => {}
        }
    }

    pub fn frame_done(&mut self, surface: &wl_surface::WlSurface) {
        if surface == self.surface() {
            self.frame_pending = false;
        }
    }

    fn animating(&self) -> bool {
        (self.glow - self.target).abs() > 0.004
    }

    fn field_target(&self) -> f32 {
        if HOME.with(|h| h.borrow().contains(&self.name)) { 1.0 } else { 0.0 }
    }

    fn field_moving(&self) -> bool {
        let t = self.field_target();
        self.wave.is_some() || (self.cover - t).abs() > 0.002 || (self.field - self.field_target()).abs() > 0.002 || self.speed.abs() > 0.002
    }

    /// Le rectangle des cartes, en pixels : centré sous la barre de l'îlot.
    fn cards(&self) -> [f32; 4] {
        let k = self.k();
        let (cw, ch) = (crate::shell::HOME_SIZE.0 as f32, crate::shell::HOME_SIZE.1 as f32);
        let top = crate::shell::BAR as f32;
        let x = ((self.logical.0 as f32 - cw) / 2.0).floor();
        let y = top + ((self.logical.1 as f32 - top - ch) / 2.0).floor();
        [x * k, y * k, (x + cw) * k, (y + ch) * k]
    }

    pub fn draw(&mut self, pool: &mut SlotPool, qh: &QueueHandle<State>) {
        if !self.configured || self.frame_pending || self.size.0 == 0 {
            return;
        }
        let animating = self.animating();
        let field_moving = self.field_moving();
        if !self.full && !self.moved && !animating && !field_moving {
            self.last = std::time::Instant::now();
            return;
        }
        // La lueur suit sa cible en 300 ms environ.
        let dt = self.last.elapsed().as_secs_f32().min(0.1);
        self.last = std::time::Instant::now();
        if animating {
            let step = dt / 0.3;
            self.glow = if self.target > self.glow { (self.glow + step).min(self.target) } else { (self.glow - step).max(self.target) };
        }
        if field_moving {
            let target = self.field_target();
            if target > 0.5 && self.field < 0.05 && self.speed.abs() < 0.01 {
                self.wave = Some(0.0); // les cartes arrivent : l'onde part
            }
            // Ressort amorti à 50 % : un petit dépassement, puis ça se pose.
            for _ in 0..4 {
                let h = dt / 4.0;
                let a = 140.0 * (target - self.field) - 12.0 * self.speed;
                self.speed += a * h;
                self.field += self.speed * h;
            }
            if (self.field - target).abs() < 0.002 && self.speed.abs() < 0.002 {
                self.field = target;
                self.speed = 0.0;
            }
            self.wave = self.wave.map(|t| t + dt).filter(|t| *t < WAVE_LIFE);
            // Les cartes arrivent l'une après l'autre (≈ 0,6 s) : on n'éteint le dessous qu'ensuite.
            if target > 0.5 {
                self.shown_for += dt;
                if self.shown_for > 0.55 {
                    self.cover = (self.cover + dt / 0.25).min(1.0);
                }
            } else {
                self.shown_for = 0.0;
                self.cover = self.cover.min(self.field.max(0.0));
                if self.cover < 0.01 {
                    self.cover = 0.0;
                }
            }
            if target < 0.5 {
                self.wave = None;
            }
        }
        let (w, h) = self.size;
        if self.buffer.is_none() {
            self.buffer = pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Xrgb8888).ok().map(|b| b.0);
            self.full = true;
        }
        let k = self.k();
        let cards = self.cards();
        let Some(buf) = self.buffer.as_mut() else { return };
        let Some(canvas) = buf.canvas(pool) else { return };
        let px: &mut [u32] = unsafe { std::slice::from_raw_parts_mut(canvas.as_mut_ptr() as *mut u32, w * h) };

        let reach = REACH * k;
        let lit = self.cursor.filter(|_| self.glow > 0.0).map(|(cx, cy)| {
            [
                (cx - reach).max(0.0) as usize,
                (cy - reach).max(0.0) as usize,
                ((cx + reach).ceil() as usize).min(w),
                ((cy + reach).ceil() as usize).min(h),
            ]
        });
        // Tant que les cartes poussent, tout l'écran bouge.
        let area = if self.full || field_moving {
            Some([0, 0, w, h])
        } else {
            union(self.lit, lit)
        };
        let plain = self.full && !field_moving && self.field == 0.0;
        if let Some([x0, y0, x1, y1]) = area {
            let (cx, cy) = self.cursor.unwrap_or((-1e6, -1e6));
            let glow = self.glow;
            if plain {
                // Tout l'écran, sans accueil : l'image fixe des points.
                for y in y0..y1 {
                    let row = y * w;
                    for x in x0..x1 {
                        let c = (BASE * self.mask[row + x] as f32 / 255.0) as u32;
                        px[row + x] = 0xff00_0000 | c << 16 | c << 8 | c;
                    }
                }
            } else {
                // Point par point : chacun s'éclaire et s'écarte selon le curseur, les cartes et l'onde.
                for y in y0..y1 {
                    px[y * w + x0..y * w + x1].fill(0xff00_0000);
                }
                let (ox, oy, step, r) = self.grid;
                let [rx0, ry0, rx1, ry1] = cards;
                let (rcx, rcy, hw, hh, rr) = ((rx0 + rx1) / 2.0, (ry0 + ry1) / 2.0, (rx1 - rx0) / 2.0, (ry1 - ry0) / 2.0, 28.0 * k);
                let field = self.field;
                let cover = self.cover;
                let (freach, fpush) = (FIELD_REACH * k, FIELD_PUSH * k);
                let wave = self.wave.map(|t| (t * WAVE_SPEED * k, 1.0 - t / WAVE_LIFE));
                let push = PUSH * k + fpush * 1.4 + 8.0 * k;
                let i0 = (((x0 as f32 - ox - r - push) / step).floor().max(0.0)) as i32;
                let i1 = ((x1 as f32 - ox + r + push) / step).ceil() as i32;
                let j0 = (((y0 as f32 - oy - r - push) / step).floor().max(0.0)) as i32;
                let j1 = ((y1 as f32 - oy + r + push) / step).ceil() as i32;
                for j in j0..=j1 {
                    for i in i0..=i1 {
                        let (bx, by) = (ox + i as f32 * step, oy + j as f32 * step);
                        let (vx, vy) = (bx - cx, by - cy);
                        let dist = (vx * vx + vy * vy).sqrt();
                        let d = dist / reach;
                        let mut light = falloff(d) * glow;
                        let m = if d < 1.0 { PUSH * k * (1.0 - d).powi(2) * glow / dist.max(1.0) } else { 0.0 };
                        let (mut dx, mut dy) = (bx + vx * m, by + vy * m);
                        let mut alpha = 1.0;
                        if field > 0.0 || wave.is_some() {
                            // Distance au rectangle arrondi des cartes (négative dedans) et sens pour en sortir.
                            let (px_, py_) = (bx - rcx, by - rcy);
                            let (qx, qy) = (px_.abs() - hw + rr, py_.abs() - hh + rr);
                            let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
                            let sd = outside + qx.max(qy).min(0.0) - rr;
                            let (mut nx, mut ny) = if outside > 0.0 {
                                (px_.signum() * qx.max(0.0) / outside, py_.signum() * qy.max(0.0) / outside)
                            } else if qx > qy { (px_.signum(), 0.0) } else { (0.0, py_.signum()) };
                            if nx == 0.0 && ny == 0.0 { ny = -1.0; nx = 0.0; }
                            let mut f = if sd < 0.0 { 1.0 } else if sd < freach { (1.0 - sd / freach).powi(2) } else { 0.0 };
                            f *= fpush * field;
                            if let Some((front, life)) = wave {
                                // L'onde : un anneau qui part du bord des cartes, pousse et éclaire en passant.
                                let e = (-((sd - front) / (70.0 * k)).powi(2)).exp() * life.max(0.0);
                                f += 8.0 * k * e;
                                light = (light + 0.55 * e).min(1.0);
                            }
                            dx += nx * f;
                            dy += ny * f;
                            if sd < 0.0 {
                                alpha = (1.0 - cover).clamp(0.0, 1.0); // sous les cartes : effacés une fois posées
                            }
                        }
                        if alpha <= 0.0 {
                            continue;
                        }
                        let v = (BASE + (242.0 - BASE) * light) * alpha;
                        circle(px, w, [x0, y0, x1, y1], dx, dy, r, v);
                    }
                }
            }
            let s = self.layer.wl_surface();
            s.damage_buffer(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32);
        }
        self.lit = lit;
        self.full = false;
        self.moved = false;
        let s = self.layer.wl_surface();
        let _ = buf.attach_to(s);
        if let Some(v) = &self.viewport {
            v.set_destination(self.logical.0 as i32, self.logical.1 as i32);
        }
        s.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(s.clone()));
        self.frame_pending = true;
        s.commit();
    }
}

/// Un point anticrénelé de gris `v`, limité à la zone repeinte.
fn circle(px: &mut [u32], w: usize, [x0, y0, x1, y1]: [usize; 4], cx: f32, cy: f32, r: f32, v: f32) {
    let (xa, xb) = (((cx - r - 1.0).max(x0 as f32)) as usize, ((cx + r + 1.0).max(0.0) as usize).min(x1));
    let (ya, yb) = (((cy - r - 1.0).max(y0 as f32)) as usize, ((cy + r + 1.0).max(0.0) as usize).min(y1));
    for y in ya..yb {
        for x in xa..xb {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            let a = (r + 0.5 - d).clamp(0.0, 1.0);
            if a > 0.0 {
                let c = (v * a) as u32;
                let p = &mut px[y * w + x];
                if c > (*p & 0xff) {
                    *p = 0xff00_0000 | c << 16 | c << 8 | c;
                }
            }
        }
    }
}

/// La lumière selon la distance (0 au curseur, 1 au bord) : celle du dégradé de la version QML.
fn falloff(d: f32) -> f32 {
    const STOPS: [(f32, f32); 4] = [(0.0, 1.0), (0.35, 0.55), (0.7, 0.15), (1.0, 0.0)];
    if d >= 1.0 {
        return 0.0;
    }
    for w in STOPS.windows(2) {
        let ((a, va), (b, vb)) = (w[0], w[1]);
        if d <= b {
            return va + (vb - va) * (d - a) / (b - a);
        }
    }
    0.0
}

fn union(a: Option<[usize; 4]>, b: Option<[usize; 4]>) -> Option<[usize; 4]> {
    match (a, b) {
        (Some(a), Some(b)) => Some([a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn falloff_matches_the_gradient() {
        assert_eq!(super::falloff(0.0), 1.0);
        assert!((super::falloff(0.35) - 0.55).abs() < 1e-6);
        assert_eq!(super::falloff(1.0), 0.0);
        assert_eq!(super::union(Some([0, 0, 2, 2]), Some([1, 1, 3, 3])), Some([0, 0, 3, 3]));
    }
}
