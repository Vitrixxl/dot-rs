//! Le son qui sort, en barres par fréquence, pour la carte Musique de l'accueil.
//! `pw-record` écoute la sortie par défaut ; on ne tourne que si l'accueil est montré et que ça joue.
use std::cell::{Cell, RefCell};
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;

use slint::{Model, VecModel};

pub const BANDS: usize = 28;
const RATE: f32 = 24000.0;
const N: usize = 1024; // la fenêtre analysée : 43 ms
const HOP: usize = 800; // une image toutes les 33 ms

thread_local! {
    static CHILD: RefCell<Option<Child>> = const { RefCell::new(None) };
    static WANT: Cell<(bool, bool)> = const { Cell::new((false, false)) }; // accueil montré, lecture en cours
    static LEVELS: Rc<VecModel<f32>> = Rc::new(VecModel::from(vec![0.0; BANDS])); // le même modèle pour tous les écrans
}

pub fn wire(ui: &crate::Ui) {
    ui.set_spectrum(LEVELS.with(|m| m.clone()).into());
}

pub fn home_shown(on: bool) {
    WANT.with(|w| w.set((on, w.get().1)));
    update();
}

pub fn playing(on: bool) {
    WANT.with(|w| w.set((w.get().0, on)));
    update();
}

fn update() {
    let (home, playing) = WANT.with(|w| w.get());
    let on = home && playing;
    CHILD.with(|c| {
        let mut c = c.borrow_mut();
        if on && c.is_none() {
            *c = start();
        } else if !on {
            if let Some(mut child) = c.take() {
                let _ = child.kill();
                std::thread::spawn(move || { let _ = child.wait(); });
                LEVELS.with(|m| (0..m.row_count()).for_each(|i| m.set_row_data(i, 0.0)));
            }
        }
    });
}

fn start() -> Option<Child> {
    let mut child = crate::svc::tied(&mut Command::new("pw-record"))
        .args(["--raw", "--rate", "24000", "--channels", "1", "--format", "s16", "--latency", "20ms", "-P", "{ stream.capture.sink = true node.name = dot-spectrum }", "-"])
        .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut out = child.stdout.take()?;
    std::thread::spawn(move || {
        let mut analyser = Analyser::default();
        let mut ring = vec![0f32; N];
        let mut bytes = vec![0u8; HOP * 2];
        while out.read_exact(&mut bytes).is_ok() {
            ring.copy_within(HOP.., 0);
            for (s, b) in ring[N - HOP..].iter_mut().zip(bytes.chunks_exact(2)) {
                *s = i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0;
            }
            let levels = analyser.frame(&ring);
            let _ = slint::invoke_from_event_loop(move || {
                // Arrêté entre-temps : on ne rallume pas les barres.
                if CHILD.with(|c| c.borrow().is_some()) {
                    LEVELS.with(|m| levels.iter().enumerate().for_each(|(i, v)| m.set_row_data(i, *v)));
                }
            });
        }
    });
    Some(child)
}

/// D'une fenêtre de son aux hauteurs des barres (0 à 1), lissées d'une image à l'autre.
struct Analyser {
    levels: [f32; BANDS],
    peak: f32, // le plus fort entendu récemment (dB) : le volume réglé bas donne les mêmes barres
}

impl Default for Analyser {
    fn default() -> Self {
        Analyser { levels: [0.0; BANDS], peak: -50.0 }
    }
}

impl Analyser {
    fn frame(&mut self, samples: &[f32]) -> [f32; BANDS] {
        let n = samples.len();
        // Fenêtre de Hann, puis le spectre.
        let mut re: Vec<f32> = samples.iter().enumerate().map(|(i, s)| s * (0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / n as f32).cos())).collect();
        let mut im = vec![0f32; n];
        fft(&mut re, &mut im);
        let mut db = [0f32; BANDS];
        let (lo, hi) = (55f32, 9000f32);
        for (b, d) in db.iter_mut().enumerate() {
            // Des bandes égales à l'oreille (logarithmiques), la plus forte raie de chacune.
            let f0 = lo * (hi / lo).powf(b as f32 / BANDS as f32);
            let f1 = lo * (hi / lo).powf((b + 1) as f32 / BANDS as f32);
            let (k0, k1) = ((f0 * n as f32 / RATE).floor() as usize, ((f1 * n as f32 / RATE).ceil() as usize).max((f0 * n as f32 / RATE).floor() as usize + 1));
            let mag = (k0.max(1)..k1.min(n / 2)).map(|k| (re[k] * re[k] + im[k] * im[k]).sqrt()).fold(0f32, f32::max) / (n as f32 / 4.0);
            // La musique perd ~3 dB par octave vers l'aigu : on les lui rend, sinon seules les basses bougent.
            *d = 20.0 * mag.max(1e-7).log10() + 3.0 * (f0 / 100.0).log2();
        }
        let loud = db.iter().copied().fold(f32::MIN, f32::max);
        self.peak = (self.peak - 0.05).max(loud).max(-70.0);
        for (l, d) in self.levels.iter_mut().zip(db) {
            // 36 dB de la plus petite barre à la plus grande ; le silence (sous -70 dB) ne s'amplifie pas.
            let v = if self.peak <= -69.0 { 0.0 } else { ((d - self.peak + 36.0) / 36.0).clamp(0.0, 1.0) };
            *l = if v > *l { *l + (v - *l) * 0.65 } else { (*l - 0.07).max(v) }; // monte vite, retombe doucement
        }
        self.levels
    }
}

/// Transformée de Fourier rapide, sur place ; la longueur est une puissance de deux.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -std::f32::consts::TAU / len as f32;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (wr, wi) = ((ang * k as f32).cos(), (ang * k as f32).sin());
                let (a, b) = (start + k, start + k + len / 2);
                let (xr, xi) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                re[b] = re[a] - xr;
                im[b] = im[a] - xi;
                re[a] += xr;
                im[a] += xi;
            }
        }
        len <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_tone_lights_its_band() {
        // 1 kHz pur : la barre de 1 kHz est la plus haute, le silence n'allume rien.
        let tone: Vec<f32> = (0..N).map(|i| 0.5 * (std::f32::consts::TAU * 1000.0 * i as f32 / RATE).sin()).collect();
        let mut a = Analyser::default();
        let mut l = [0.0; BANDS];
        for _ in 0..10 {
            l = a.frame(&tone);
        }
        let best = (0..BANDS).max_by(|a, b| l[*a].total_cmp(&l[*b])).unwrap();
        let (lo, hi) = (55f32, 9000f32);
        let band_of_1k = ((1000f32 / lo).ln() / (hi / lo).ln() * BANDS as f32) as usize;
        assert!(best.abs_diff(band_of_1k) <= 1, "{best} vs {band_of_1k}");
        assert!(l[best] > 0.9 && l[0] < 0.2);
        let mut quiet = Analyser::default();
        assert!(quiet.frame(&vec![0.0; N]).iter().all(|v| *v == 0.0));
    }
}
