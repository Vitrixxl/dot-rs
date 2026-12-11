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
// Les cartes de l'accueil naissent chacune d'un point, qui grossit et écarte ses voisins.
// Mêmes durées et mêmes formules que `Home` dans ui/island.slint : les deux surfaces bougent ensemble.
const FIELD_PUSH: f32 = 12.0; // écart au bord d'une carte
const FIELD_REACH: f32 = 70.0; // jusqu'où les points sentent une carte
const SHOW: f32 = 0.9; // secondes pour arriver, 0,35 pour repartir
const HIDE: f32 = 0.35;
const CELL: f32 = 150.0;
const GAP: f32 = 12.0;

#[derive(Default)]
struct Shared {
    shown: std::collections::HashSet<String>,
    layout: Vec<(i32, i32, i32, i32, bool)>, // x, y, l, h (en cases), posée
    live: std::collections::HashMap<String, (usize, [f32; 4])>, // la carte qu'on tire, en points logiques
}

thread_local! {
    static HOME: std::cell::RefCell<Shared> = std::cell::RefCell::new(Default::default());
}

/// L'accueil apparaît (ou part) sur cette sortie : le fond réagit.
pub fn home(output: &str, shown: bool) {
    let changed = HOME.with(|h| if shown { h.borrow_mut().shown.insert(output.to_string()) } else { h.borrow_mut().shown.remove(output) });
    if changed {
        crate::platform::wake();
    }
}

/// Les cartes de l'accueil ont changé (posées, déplacées, retirées).
pub fn layout(l: Vec<(i32, i32, i32, i32, bool)>) {
    HOME.with(|h| h.borrow_mut().layout = l);
    crate::platform::wake();
}

/// Pendant un geste d'édition, la carte suit la souris : le fond aussi.
pub fn live(output: &str, card: Option<(usize, [f32; 4])>) {
    HOME.with(|h| match card {
        Some(c) => { h.borrow_mut().live.insert(output.to_string(), c); }
        None => { h.borrow_mut().live.remove(output); }
    });
    crate::platform::wake();
}

/// La grille de l'accueil sur un écran de cette taille : gauche, haut, colonnes, rangées.
fn grid_of(w: f32, h: f32) -> (f32, f32, i32, i32) {
    let bar = crate::shell::BAR as f32;
    let cols = (((w - 48.0 + GAP) / (CELL + GAP)).floor() as i32).max(1);
    let rows = (((h - bar - 96.0 + GAP) / (CELL + GAP)).floor() as i32).max(1);
    ((w - cols as f32 * (CELL + GAP) + GAP) / 2.0, bar + (h - bar - rows as f32 * (CELL + GAP) + GAP) / 2.0, cols, rows)
}

/// De 0 à 1 avec un léger dépassement : la carte se pose en rebondissant à peine.
fn ease(p: f32) -> f32 {
    1.0 + 1.8 * (p - 1.0).powi(3) + 0.8 * (p - 1.0).powi(2)
}

/// Une carte telle que le fond la suit : sa place (adoucie) et sa présence.
#[derive(Clone, Copy, Default)]
struct Card {
    cur: [f32; 4],
    pop: f32,
    known: bool,
}

/// Une carte à l'instant du dessin, en pixels : centre, demi-tailles, arrondi, force, lueur.
struct Blob {
    cx: f32,
    cy: f32,
    hw: f32,
    hh: f32,
    rr: f32,
    amp: f32,
    glow: f32,
}

pub struct Wallpaper {
    name: String,
    t: f32, // 0 : pas d'accueil, 1 : les cartes sont là
    cards: Vec<Card>,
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
            t: 0.0,
            cards: Vec::new(),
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
        if surface == self.surface() {
            self.cursor_at(kind, pos);
        }
    }

    /// L'accueil couvre tout l'écran quand il est montré : il nous passe la souris, pour la lumière.
    pub fn pointer_over_home(&mut self, output: &str, kind: &PointerEventKind, pos: (f64, f64)) {
        if output == self.name {
            self.cursor_at(kind, pos);
        }
    }

    fn cursor_at(&mut self, kind: &PointerEventKind, pos: (f64, f64)) {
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

    /// Avance l'accueil d'un pas : son arrivée, puis chaque carte vers sa place. Rend ce qu'il faut
    /// dessiner, et s'il reste du mouvement.
    fn step_home(&mut self, dt: f32) -> (Vec<Blob>, bool) {
        let (shown, layout, live) = HOME.with(|h| {
            let h = h.borrow();
            (h.shown.contains(&self.name), h.layout.clone(), h.live.get(&self.name).copied())
        });
        let target = if shown { 1.0 } else { 0.0 };
        let mut moving = self.t != target;
        self.t = if shown { (self.t + dt / SHOW).min(1.0) } else { (self.t - dt / HIDE).max(0.0) };
        let (lw, lh) = (self.logical.0 as f32, self.logical.1 as f32);
        let (left, top, cols, rows) = grid_of(lw, lh);
        self.cards.resize(layout.len(), Card::default());
        let k = self.k();
        let wox = ((lw % STEP) / 2.0).floor();
        let woy = ((lh % STEP) / 2.0).floor();
        let half = ((lw / 2.0).powi(2) + (lh / 2.0).powi(2)).sqrt().max(1.0);
        let mut blobs = Vec::new();
        for (i, &(x, y, w, h, on)) in layout.iter().enumerate() {
            let slot = [left + x as f32 * (CELL + GAP), top + y as f32 * (CELL + GAP), w as f32 * (CELL + GAP) - GAP, h as f32 * (CELL + GAP) - GAP];
            let pop = if on && x + w <= cols && y + h <= rows { 1.0 } else { 0.0 };
            let dragged = live.filter(|l| l.0 == i).map(|l| l.1);
            let c = &mut self.cards[i];
            if !c.known || self.t == 0.0 {
                *c = Card { cur: slot, pop, known: true }; // rien à l'écran : pas d'animation à jouer
            } else if let Some(r) = dragged {
                c.cur = r;
                moving = true;
            } else {
                // Comme l'« ease-out » de 240 ms côté Slint, à peu près.
                let a = 1.0 - (-dt * 16.0).exp();
                for j in 0..4 {
                    c.cur[j] += (slot[j] - c.cur[j]) * a;
                    if (slot[j] - c.cur[j]).abs() < 0.3 {
                        c.cur[j] = slot[j];
                    } else {
                        moving = true;
                    }
                }
                if c.pop != pop {
                    c.pop = if pop > c.pop { (c.pop + dt / 0.3).min(1.0) } else { (c.pop - dt / 0.3).max(0.0) };
                    moving = true;
                }
            }
            // L'arrivée : les cartes proches du centre d'abord.
            let dn = (((slot[0] + slot[2] / 2.0 - lw / 2.0).powi(2) + (slot[1] + slot[3] / 2.0 - lh / 2.0).powi(2)).sqrt() / half).clamp(0.0, 1.0);
            let p = ((self.t - 0.38 * dn) / 0.62).clamp(0.0, 1.0) * c.pop;
            if p <= 0.001 {
                continue;
            }
            let e = ease(p);
            // Du point du fond le plus proche de son centre jusqu'à sa taille.
            let d0 = DOT * 2.0;
            let dx = wox + ((c.cur[0] + c.cur[2] / 2.0 - wox) / STEP).round() * STEP - d0 / 2.0;
            let dy = woy + ((c.cur[1] + c.cur[3] / 2.0 - woy) / STEP).round() * STEP - d0 / 2.0;
            let (rx, ry) = (dx + (c.cur[0] - dx) * e, dy + (c.cur[1] - dy) * e);
            let (rw, rh) = (d0 + (c.cur[2] - d0) * e, d0 + (c.cur[3] - d0) * e);
            blobs.push(Blob {
                cx: (rx + rw / 2.0) * k,
                cy: (ry + rh / 2.0) * k,
                hw: rw / 2.0 * k,
                hh: rh / 2.0 * k,
                rr: 28f32.min(rw.min(rh) / 2.0) * k,
                amp: e.clamp(0.0, 1.0),
                glow: (std::f32::consts::PI * p).sin(),
            });
        }
        (blobs, moving)
    }

    pub fn draw(&mut self, pool: &mut SlotPool, qh: &QueueHandle<State>) {
        if !self.configured || self.frame_pending || self.size.0 == 0 {
            return;
        }
        let animating = self.animating();
        let dt = self.last.elapsed().as_secs_f32().min(0.1);
        self.last = std::time::Instant::now();
        let (blobs, field_moving) = self.step_home(dt);
        if !self.full && !self.moved && !animating && !field_moving {
            return;
        }
        // La lueur suit sa cible en 300 ms environ.
        if animating {
            let step = dt / 0.3;
            self.glow = if self.target > self.glow { (self.glow + step).min(self.target) } else { (self.glow - step).max(self.target) };
        }
        let (w, h) = self.size;
        if self.buffer.is_none() {
            self.buffer = pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Xrgb8888).ok().map(|b| b.0);
            self.full = true;
        }
        let k = self.k();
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
        let plain = self.full && !field_moving && blobs.is_empty();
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
                let (freach, fpush) = (FIELD_REACH * k, FIELD_PUSH * k);
                let push = PUSH * k + fpush * 1.3;
                let i0 = (((x0 as f32 - ox - r - push) / step).floor().max(0.0)) as i32;
                let i1 = ((x1 as f32 - ox + r + push) / step).ceil() as i32;
                let j0 = (((y0 as f32 - oy - r - push) / step).floor().max(0.0)) as i32;
                let j1 = ((y1 as f32 - oy + r + push) / step).ceil() as i32;
                for j in j0..=j1 {
                    'dot: for i in i0..=i1 {
                        let (bx, by) = (ox + i as f32 * step, oy + j as f32 * step);
                        let (vx, vy) = (bx - cx, by - cy);
                        let dist = (vx * vx + vy * vy).sqrt();
                        let d = dist / reach;
                        let mut light = falloff(d) * glow;
                        let m = if d < 1.0 { PUSH * k * (1.0 - d).powi(2) * glow / dist.max(1.0) } else { 0.0 };
                        let (mut dx, mut dy) = (bx + vx * m, by + vy * m);
                        // Les cartes : chacune pousse ce qui l'entoure ; dessous, rien à dessiner.
                        let (mut fx, mut fy) = (0.0f32, 0.0f32);
                        let (mut near, mut second) = (f32::MAX, f32::MAX);
                        for b in &blobs {
                            let (px_, py_) = (bx - b.cx, by - b.cy);
                            if px_.abs() > b.hw + freach || py_.abs() > b.hh + freach {
                                continue;
                            }
                            // Distance au rectangle arrondi (négative dedans) et sens pour en sortir.
                            let (qx, qy) = (px_.abs() - b.hw + b.rr, py_.abs() - b.hh + b.rr);
                            let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
                            let sd = outside + qx.max(qy).min(0.0) - b.rr;
                            if sd < 0.0 {
                                continue 'dot;
                            }
                            if sd < near {
                                second = near;
                                near = sd;
                            } else if sd < second {
                                second = sd;
                            }
                            if sd < freach {
                                let (nx, ny) = if outside > 0.0 {
                                    (px_.signum() * qx.max(0.0) / outside, py_.signum() * qy.max(0.0) / outside)
                                } else if qx > qy { (px_.signum(), 0.0) } else { (0.0, py_.signum()) };
                                let f = (1.0 - sd / freach).powi(2) * fpush * b.amp;
                                fx += nx * f;
                                fy += ny * f;
                                // En grossissant, la carte éclaire ceux qu'elle pousse.
                                light = (light + 0.6 * b.glow * (1.0 - sd / freach).powi(2)).min(1.0);
                            }
                        }
                        // Coincé entre deux cartes : le point s'efface, les gouttières restent noires.
                        let alpha = ((second - 22.0 * k) / (10.0 * k)).clamp(0.0, 1.0);
                        if alpha <= 0.0 {
                            continue;
                        }
                        let fl = (fx * fx + fy * fy).sqrt();
                        if fl > fpush * 1.3 {
                            fx *= fpush * 1.3 / fl;
                            fy *= fpush * 1.3 / fl;
                        }
                        dx += fx;
                        dy += fy;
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
