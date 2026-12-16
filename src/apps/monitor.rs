//! Monitor : chaque cœur, la carte graphique, la mémoire, le réseau, les disques, et tous les
//! processus, qu'on peut arrêter. Un fil relève l'état du PC tant que la fenêtre est ouverte.
mod probe;

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::{DotCharts, MonCore, MonMount, MonRow, MonitorWindow};
use probe::{Proc, Snap, Text};

const SORTS: [&str; 7] = ["pid", "name", "user", "threads", "mem", "gpu", "cpu"];
const VITAL: [&str; 10] = ["Hyprland", "start-hyprland", "quickshell", "qs", "systemd", "dbus-broker", "dbus-broker-launch", "dbus-daemon", "greetd", "uwsm"];
const HINT: &str = "↑↓ select   ←→ sort   / find   T quit   K kill   P pause   E tree   A apps   +− interval";
/// Le temps entre deux relevés, au choix (ms).
const EVERY: [u64; 6] = [250, 500, 1000, 2000, 5000, 10000];

type Hist = HashMap<String, VecDeque<f32>>;

/// Ce que la fenêtre garde : son état, ses courbes. Les rappels de la fenêtre le tiennent en vie ;
/// fermée, il part, et avec lui `tx`, ce qui arrête le fil de relevé.
struct Ctx {
    st: RefCell<State>,
    hist: Rc<RefCell<Hist>>,
    ui: slint::Weak<MonitorWindow>,
}

impl Ctx {
    fn run<R: Default>(&self, f: impl FnOnce(&mut State, &MonitorWindow) -> R) -> R {
        let Some(ui) = self.ui.upgrade() else { return R::default() };
        f(&mut self.st.borrow_mut(), &ui)
    }
}

thread_local! {
    /// Pour ce qui revient du fil de relevé (lien faible : ne garde rien en vie).
    static CTX: RefCell<std::rc::Weak<Ctx>> = const { RefCell::new(std::rc::Weak::new()) };
}

fn later(f: impl FnOnce(&Ctx) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(c) = CTX.with(|c| c.borrow().upgrade()) {
            f(&c)
        }
    });
}

fn state_path() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME").map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state"));
    base.join("dot/monitor.json")
}

/// L'intervalle gardé de la dernière fois, une seconde sinon.
fn load_every() -> u64 {
    let v: serde_json::Value = std::fs::read(state_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    v["every"].as_u64().filter(|e| EVERY.contains(e)).unwrap_or(1000)
}

pub fn open() -> MonitorWindow {
    let ui = super::toplevel("monitor", (820, 560), || MonitorWindow::new().unwrap());
    let (tx, rx) = mpsc::channel::<(&'static str, Vec<(i32, u64)>)>();
    let every = Arc::new(AtomicU64::new(load_every()));
    ui.set_every(every.load(Relaxed) as f32 / 1000.0);
    let state = State {
        snap: None,
        view: "list",
        sort: "cpu",
        up: false,
        first: 0,
        rows: Vec::new(),
        sel: None,
        ask: None,
        pending: None,
        said: String::new(),
        hush: slint::Timer::default(),
        still: Instant::now(),
        hovered: false,
        tx,
        every: every.clone(),
        model: Rc::new(VecModel::default()),
        cores: (Rc::new(VecModel::default()), Rc::new(VecModel::default())),
    };
    ui.set_rows(ModelRc::from(state.model.clone()));
    ui.set_cores_a(ModelRc::from(state.cores.0.clone()));
    ui.set_cores_b(ModelRc::from(state.cores.1.clone()));
    let ctx = Rc::new(Ctx { st: RefCell::new(state), hist: Rc::default(), ui: ui.as_weak() });
    CTX.with(|c| *c.borrow_mut() = Rc::downgrade(&ctx));

    // Les courbes en points, dessinées ici : une image par courbe plutôt que des milliers de ronds.
    let (h, w) = (ctx.hist.clone(), ui.as_weak());
    ui.global::<DotCharts>().on_draw(move |series, _, wl, hl, pitch, max, alarm| {
        let scale = w.upgrade().map_or(1.0, |u| u.window().scale_factor());
        let Ok(h) = h.try_borrow() else { return slint::Image::default() };
        let empty = VecDeque::new();
        chart(h.get(series.as_str()).unwrap_or(&empty), wl, hl, pitch, max, alarm, scale)
    });

    // Le relevé, dans son fil.
    std::thread::spawn(move || {
        let mut probe = probe::Probe::new();
        for n in 1.. {
            let t = Instant::now();
            let snap = probe.sample();
            later(move |c| c.got(snap));
            // Tout de suite ce qui ne demande qu'un relevé, les débits au suivant.
            let every = match n {
                1 => 150,
                2 => every.load(Relaxed).min(500),
                _ => every.load(Relaxed),
            };
            let wait = Duration::from_millis(every).saturating_sub(t.elapsed()).max(Duration::from_millis(100));
            match rx.recv_timeout(wait) {
                // L'intervalle vient de changer : un relevé, pas trop près du dernier (les débits sauteraient).
                Ok((_, targets)) if targets.is_empty() => std::thread::sleep(Duration::from_millis(250).saturating_sub(t.elapsed())),
                Ok((sig, targets)) => {
                    let done = probe::kill(sig, &targets);
                    later(move |c| c.run(|s, ui| s.done(done, ui)));
                    std::thread::sleep(Duration::from_millis(250)); // le temps qu'ils partent
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    let c = ctx.clone();
    ui.on_key(move |text, typing, mods| c.run(|s, ui| s.key(&text, typing, mods, ui)));
    let c = ctx.clone();
    ui.on_edited(move || {
        c.run(|s, ui| {
            s.first = 0;
            s.ask = None;
            s.again(ui)
        })
    });
    let c = ctx.clone();
    ui.on_relines(move || c.run(|s, ui| s.scroll(0, ui)));
    let c = ctx.clone();
    ui.on_sort_by(move |k| c.run(|s, ui| s.sort_by(&k, ui)));
    let c = ctx.clone();
    ui.on_set_view(move |v| {
        c.run(|s, ui| {
            ui.invoke_focus_keys();
            s.set_view(&v, ui)
        })
    });
    let c = ctx.clone();
    ui.on_pick(move |i| {
        c.run(|s, ui| {
            ui.invoke_focus_keys();
            s.hold();
            s.ask = None;
            s.sel = s.rows.get(s.first + i as usize).map(|r| r.key.clone());
            s.show(ui)
        })
    });
    let c = ctx.clone();
    ui.on_stop(move |i| {
        c.run(|s, ui| {
            ui.invoke_focus_keys();
            let r = s.rows.get(s.first + i as usize).cloned();
            s.propose("TERM", r, ui)
        })
    });
    let c = ctx.clone();
    ui.on_act(move |a| {
        c.run(|s, ui| {
            ui.invoke_focus_keys();
            let cur = s.cur().cloned();
            match a.as_str() {
                "cancel" => s.ask = None,
                "confirm" => s.confirm(),
                "pause" => s.pause(cur, ui),
                "term" => s.propose("TERM", cur, ui),
                _ => s.propose("KILL", cur, ui),
            }
            s.show(ui)
        })
    });
    let c = ctx.clone();
    ui.on_pace(move |n| c.run(|s, ui| s.pace(n, ui)));
    let c = ctx.clone();
    ui.on_hover(move |on| {
        c.run(|s, _| {
            s.hovered = on;
            s.hold()
        })
    });
    let (c, rest) = (ctx, std::cell::Cell::new(0.0f32));
    ui.on_wheel(move |dy| {
        c.run(|s, ui| {
            s.hold();
            rest.set(rest.get() - dy / 13.333); // 40 px par cran : 3 lignes
            let n = rest.get().trunc();
            rest.set(rest.get() - n);
            s.scroll(n as i64, ui)
        })
    });
    ui.invoke_focus_keys();
    ui
}

impl Ctx {
    /// Un relevé arrive : on garde les courbes, puis on montre.
    fn got(&self, s: Snap) {
        if !s.first {
            let mut hist = self.hist.borrow_mut();
            let mut push = |k: String, v: f64| {
                let q = hist.entry(k).or_default();
                q.push_back(v as f32);
                if q.len() > 200 {
                    q.pop_front();
                }
            };
            push("cpu".into(), s.cpu);
            push("gpu".into(), s.gpu.filter(|g| !g.asleep).map_or(0.0, |g| g.use_).max(s.igpu));
            push("mem".into(), s.mem.0 as f64 / s.mem.1.max(1) as f64);
            push("down".into(), s.net.0);
            push("up".into(), s.net.1);
            for (i, c) in s.cores.iter().enumerate() {
                push(format!("core{i}"), c.1);
            }
        }
        let gpu = self.hist.borrow().get("gpu").and_then(|q| q.back()).copied().unwrap_or(0.0);
        self.run(|st, ui| st.got(s, gpu, ui))
    }
}

#[derive(Clone)]
struct Row {
    key: String,
    pid: i32,
    ppid: i32,
    name: Text,
    cmd: Text,
    user: Text,
    state: char,
    threads: i64,
    mem: u64,
    gpu: f64,
    cpu: f64,
    start: u64,
    n: usize,
    depth: usize,
    all: Vec<(i32, u64)>,
}

impl Row {
    fn of(p: &Proc) -> Row {
        Row {
            key: p.pid.to_string(),
            pid: p.pid,
            ppid: p.ppid,
            name: p.name.clone(),
            cmd: p.cmd.clone(),
            user: p.user.clone(),
            state: p.state,
            threads: p.threads,
            mem: p.mem,
            gpu: p.gpu,
            cpu: p.cpu,
            start: p.start,
            n: 1,
            depth: 0,
            all: if p.pid > 2 { vec![(p.pid, p.start)] } else { vec![] },
        }
    }
    fn val(&self, k: &str) -> f64 {
        match k {
            "pid" => self.pid as f64,
            "threads" => self.threads as f64,
            "mem" => self.mem as f64,
            "gpu" => self.gpu,
            _ => self.cpu,
        }
    }
}

struct State {
    snap: Option<Snap>,
    view: &'static str,
    sort: &'static str,
    up: bool,
    first: usize,
    rows: Vec<Row>,
    sel: Option<String>,
    ask: Option<(&'static str, Row)>,
    pending: Option<(&'static str, Row)>,
    said: String,
    hush: slint::Timer,
    /// Jusqu'à quand l'ordre ne bouge pas.
    still: Instant,
    hovered: bool,
    /// Un signal et ses cibles ; sans cible, réveille seulement le relevé.
    tx: mpsc::Sender<(&'static str, Vec<(i32, u64)>)>,
    every: Arc<AtomicU64>,
    model: Rc<VecModel<MonRow>>,
    cores: (Rc<VecModel<MonCore>>, Rc<VecModel<MonCore>>),
}

fn size(b: f64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let (mut b, mut i) = (b, 0);
    while b >= 1000.0 && i < 4 {
        b /= 1024.0;
        i += 1;
    }
    if b < 10.0 && i > 2 { format!("{b:.1} {}", U[i]) } else { format!("{} {}", b.round(), U[i]) }
}

fn pct(v: f64) -> String {
    if v < 0.0005 { "–".into() } else if v < 0.0995 { format!("{:.1}", v * 100.0) } else { format!("{}", (v * 100.0).round()) }
}

fn ago(sec: f64) -> String {
    let s = sec.max(0.0) as u64;
    let (m, h, d) = (s / 60, s / 3600, s / 86400);
    if d > 0 {
        format!("{d}d {}h", h % 24)
    } else if h > 0 {
        format!("{h}h {}m", m % 60)
    } else if m > 0 {
        format!("{m}m")
    } else {
        format!("{s}s")
    }
}

/// Comparaison de texte sans tenir compte de la casse (comme localeCompare).
fn text_cmp(a: &str, b: &str) -> Ordering {
    a.chars().flat_map(char::to_lowercase).cmp(b.chars().flat_map(char::to_lowercase)).then_with(|| a.cmp(b))
}

impl State {
    fn cur(&self) -> Option<&Row> {
        let sel = self.sel.as_ref()?;
        self.rows.iter().find(|r| &r.key == sel)
    }

    fn lines(ui: &MonitorWindow) -> usize {
        ui.get_lines().max(1) as usize
    }

    fn hold(&mut self) {
        self.still = Instant::now() + Duration::from_secs(3); // rien ne bouge sous la souris
    }

    /// Un relevé arrive : lissé, pour que la liste ne saute pas sans arrêt.
    fn got(&mut self, mut s: Snap, gpu: f32, ui: &MonitorWindow) {
        if let Some(old) = &self.snap {
            let was: HashMap<i32, &Proc> = old.procs.iter().map(|p| (p.pid, p)).collect();
            for p in &mut s.procs {
                if let Some(w) = was.get(&p.pid).filter(|w| w.start == p.start) {
                    p.cpu = (p.cpu + w.cpu) / 2.0;
                    p.gpu = (p.gpu + w.gpu) / 2.0;
                }
            }
        }
        let card = s.gpu.filter(|g| !g.asleep);
        let charts = ui.global::<DotCharts>();
        charts.set_tick(charts.get_tick() + 1);

        ui.set_loaded(true);
        ui.set_cpu(s.cpu as f32);
        ui.set_model(s.model.to_uppercase().into());
        ui.set_cpu_note(format!("{}° · {:.1} GHZ", s.temp.round(), s.ghz).into());
        ui.set_cpu_hot(s.temp >= 95.0);
        ui.set_load(format!("{:.1}  {:.1}  {:.1}", s.load[0], s.load[1], s.load[2]).into());
        ui.set_fan(if s.fan > 0 { format!("{} rpm", s.fan) } else { "off".into() }.into());
        ui.set_battery(s.battery.map(|b| format!("{b}%")).unwrap_or_default().into());
        ui.set_uptime(ago(s.up).into());
        let half = s.cores.len().div_ceil(2);
        for (side, part) in [(&self.cores.0, &s.cores[..half]), (&self.cores.1, &s.cores[half..])] {
            let off = if std::ptr::eq(side, &self.cores.0) { 0 } else { half };
            let v: Vec<MonCore> = part
                .iter()
                .enumerate()
                .map(|(i, c)| MonCore { name: c.0.as_ref().into(), load: c.1 as f32, temp: c.2 as f32, series: format!("core{}", off + i).into() })
                .collect();
            if side.row_count() != v.len() {
                side.set_vec(v);
            } else {
                for (i, c) in v.into_iter().enumerate() {
                    side.set_row_data(i, c);
                }
            }
        }

        ui.set_gpu_note(match (card, s.gpu) {
            (Some(g), _) => format!("{}° · {} W", g.temp.round(), g.watts.round()),
            (None, Some(_)) => "ASLEEP".into(),
            _ => String::new(),
        }
        .into());
        ui.set_gpu_hot(card.is_some_and(|g| g.temp >= 87.0));
        ui.set_gpu(gpu);
        ui.set_rtx(card.map_or("–".into(), |g| format!("{}%  {:.1}/{:.0} GB", (g.use_ * 100.0).round(), g.used / 1073741824.0, g.total / 1073741824.0)).into());
        ui.set_intel(format!("{}%", (s.igpu * 100.0).round()).into());

        ui.set_mem(s.mem.0 as f32 / s.mem.1.max(1) as f32);
        ui.set_mem_note(format!("{} / {}", size(s.mem.0 as f64), size(s.mem.1 as f64)).into());
        ui.set_cache(size(s.cached as f64).into());
        ui.set_swap(if s.swap.1 > 0 { format!("{} / {}", size(s.swap.0 as f64), size(s.swap.1 as f64)) } else { "none".into() }.into());

        ui.set_addr(if s.addr.is_empty() { "OFFLINE".into() } else { s.addr.clone() }.into());
        ui.set_down(format!("{}/s", size(s.net.0)).into());
        ui.set_upload(format!("{}/s", size(s.net.1)).into());
        ui.set_down_total(size(s.moved.0 as f64).into());
        ui.set_up_total(size(s.moved.1 as f64).into());
        let mounts: Vec<MonMount> = s.mounts.iter().take(3).map(|m| MonMount { name: m.name.as_str().into(), free: size(m.free as f64).into(), full: m.full as f32 }).collect();
        ui.set_mounts(ModelRc::new(VecModel::from(mounts)));
        ui.set_read(format!("{}/s", size(s.disk.0)).into());
        ui.set_write(format!("{}/s", size(s.disk.1)).into());

        self.snap = Some(s);
        self.build(ui);
    }

    // ── La liste ────────────────────────────────────────────────────────────
    fn build(&mut self, ui: &MonitorWindow) {
        let Some(snap) = &self.snap else { return };
        let mut list: Vec<Row> = snap.procs.iter().map(Row::of).collect();
        if self.view == "apps" {
            let mut by: HashMap<Text, usize> = HashMap::new();
            let mut apps: Vec<Row> = Vec::new();
            for p in list {
                match by.get(&p.name) {
                    None => {
                        by.insert(p.name.clone(), apps.len());
                        apps.push(Row { key: format!("app:{}", p.name), ..p });
                    }
                    Some(&i) => {
                        let a = &mut apps[i];
                        a.all.extend(p.all);
                        a.n += p.n;
                        a.cpu += p.cpu;
                        a.mem += p.mem;
                        a.threads += p.threads;
                        a.gpu = (a.gpu + p.gpu).min(1.0);
                        a.start = a.start.min(p.start);
                    }
                }
            }
            list = apps;
        }
        let find = ui.get_find().to_lowercase();
        let words: Vec<&str> = find.split_whitespace().collect();
        if !words.is_empty() {
            list.retain(|p| {
                let t = format!("{} {} {} {}", p.name, p.cmd, p.pid, p.user).to_lowercase();
                words.iter().all(|w| t.contains(w))
            });
        }

        let (sort, up) = (self.sort, self.up);
        let text = sort == "name" || sort == "user";
        let order = |a: &Row, b: &Row, va: f64, vb: f64| {
            let o = if text {
                if sort == "name" { text_cmp(&a.name, &b.name) } else { text_cmp(&a.user, &b.user) }
            } else {
                va.partial_cmp(&vb).unwrap_or(Ordering::Equal)
            };
            (if up { o } else { o.reverse() }).then(b.mem.cmp(&a.mem)).then(a.pid.cmp(&b.pid))
        };
        if self.view == "tree" && words.is_empty() {
            let here: HashSet<i32> = list.iter().map(|p| p.pid).collect();
            let mut kids: HashMap<i32, Vec<usize>> = HashMap::new();
            for (i, p) in list.iter().enumerate() {
                kids.entry(if here.contains(&p.ppid) { p.ppid } else { 0 }).or_default().push(i);
            }
            // Une branche pèse ce que pèsent ses processus.
            fn sum(i: usize, list: &[Row], kids: &HashMap<i32, Vec<usize>>, sums: &mut [f64], own: &dyn Fn(&Row) -> f64) -> f64 {
                let s = own(&list[i]) + kids.get(&list[i].pid).map_or(0.0, |k| k.iter().map(|&j| sum(j, list, kids, sums, own)).sum());
                sums[i] = s;
                s
            }
            let mut sums = vec![0.0; list.len()];
            let own = |p: &Row| if text { 0.0 } else { p.val(sort) };
            for &i in kids.get(&0).map(Vec::as_slice).unwrap_or(&[]) {
                sum(i, &list, &kids, &mut sums, &own);
            }
            let key = |i: usize| if sort == "pid" { list[i].pid as f64 } else { sums[i] };
            let mut order_of: Vec<usize> = Vec::with_capacity(list.len());
            let mut depth = vec![0; list.len()];
            let sorted = |pid: i32| {
                let mut k = kids.get(&pid).cloned().unwrap_or_default();
                k.sort_by(|&a, &b| order(&list[a], &list[b], key(a), key(b)));
                k
            };
            // Parcours en profondeur, sans récursion.
            let mut todo: Vec<(usize, usize)> = sorted(0).into_iter().rev().map(|i| (i, 0)).collect();
            while let Some((i, d)) = todo.pop() {
                depth[i] = d;
                order_of.push(i);
                todo.extend(sorted(list[i].pid).into_iter().rev().map(|j| (j, d + 1)));
            }
            let mut slots: Vec<Option<Row>> = list.into_iter().map(Some).collect();
            list = order_of
                .into_iter()
                .filter_map(|i| {
                    let mut r = slots[i].take()?;
                    r.depth = depth[i];
                    Some(r)
                })
                .collect();
        } else if self.hovered || Instant::now() < self.still {
            let rank: HashMap<&str, usize> = self.rows.iter().enumerate().map(|(i, r)| (r.key.as_str(), i)).collect();
            list.sort_by_key(|r| rank.get(r.key.as_str()).copied().unwrap_or(usize::MAX));
        } else {
            list.sort_by(|a, b| order(a, b, a.val(sort), b.val(sort)));
        }
        self.rows = list;
        self.scroll(0, ui);
    }

    fn again(&mut self, ui: &MonitorWindow) {
        self.still = Instant::now();
        self.hovered = false;
        self.build(ui)
    }

    fn scroll(&mut self, n: i64, ui: &MonitorWindow) {
        let max = self.rows.len().saturating_sub(Self::lines(ui)) as i64;
        self.first = (self.first as i64 + n).min(max).max(0) as usize;
        self.show(ui)
    }

    fn mv(&mut self, n: i64, ui: &MonitorWindow) {
        self.hold();
        let lines = Self::lines(ui);
        let i = self.sel.as_ref().and_then(|s| self.rows.iter().position(|r| &r.key == s));
        let j = match i {
            None if n.abs() < 2 => self.first as i64,
            None => n - 1,
            Some(i) => i as i64 + n,
        };
        if self.rows.is_empty() {
            return self.show(ui);
        }
        let j = j.clamp(0, self.rows.len() as i64 - 1) as usize;
        self.sel = Some(self.rows[j].key.clone());
        if j < self.first {
            self.first = j;
        } else if j >= self.first + lines {
            self.first = j + 1 - lines;
        }
        self.show(ui)
    }

    fn sort_by(&mut self, k: &str, ui: &MonitorWindow) {
        let Some(&k) = SORTS.iter().find(|s| **s == k) else { return };
        if self.sort == k {
            self.up = !self.up;
        } else {
            self.sort = k;
            self.up = matches!(k, "name" | "user" | "pid");
        }
        self.first = 0;
        self.again(ui)
    }

    fn set_view(&mut self, v: &str, ui: &MonitorWindow) {
        self.view = match v {
            "tree" => "tree",
            "apps" => "apps",
            _ => "list",
        };
        self.sel = None;
        self.ask = None;
        self.first = 0;
        self.again(ui)
    }

    /// Des relevés plus espacés (1) ou plus serrés (-1).
    fn pace(&mut self, n: i32, ui: &MonitorWindow) {
        let i = EVERY.iter().position(|e| *e == self.every.load(Relaxed)).unwrap_or(2) as i32;
        let ms = EVERY[(i + n).clamp(0, EVERY.len() as i32 - 1) as usize];
        if self.every.swap(ms, Relaxed) == ms {
            return;
        }
        ui.set_every(ms as f32 / 1000.0);
        let _ = self.tx.send(("", Vec::new()));
        let p = state_path();
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let _ = std::fs::write(p, serde_json::json!({ "every": ms }).to_string());
    }

    // ── Arrêter ─────────────────────────────────────────────────────────────
    fn propose(&mut self, sig: &'static str, row: Option<Row>, ui: &MonitorWindow) {
        let Some(row) = row else { return };
        self.sel = Some(row.key.clone());
        if row.all.is_empty() {
            self.say("The kernel can't be stopped");
        } else {
            self.ask = Some((sig, row));
        }
        self.show(ui)
    }

    fn pause(&mut self, row: Option<Row>, ui: &MonitorWindow) {
        let Some(row) = row.filter(|r| !r.all.is_empty()) else { return };
        if row.state == 'T' {
            let _ = self.tx.send(("CONT", row.all.clone()));
            self.pending = Some(("CONT", row));
        } else {
            self.propose("STOP", Some(row), ui)
        }
    }

    fn confirm(&mut self) {
        let Some((sig, row)) = self.ask.take() else { return };
        // Une appli a pu ouvrir d'autres processus pendant la question.
        let now = self.rows.iter().find(|r| r.key == row.key && r.start == row.start);
        let _ = self.tx.send((sig, now.unwrap_or(&row).all.clone()));
        self.pending = Some((sig, row));
    }

    fn say(&mut self, t: &str) {
        self.said = t.into();
        self.hush.start(slint::TimerMode::SingleShot, Duration::from_secs(4), || {
            if let Some(c) = CTX.with(|c| c.borrow().upgrade()) {
                c.run(|s, ui| {
                    s.said.clear();
                    s.show(ui)
                });
            }
        });
    }

    fn done(&mut self, d: probe::Done, ui: &MonitorWindow) {
        let (name, user) = self.pending.as_ref().map_or(("".into(), "root".into()), |p| (p.1.name.to_string(), p.1.user.to_string()));
        let t = if d.ok > 0 {
            match d.sig {
                "TERM" => format!("Asked {name} to quit"),
                "KILL" => format!("{name} killed"),
                "STOP" => format!("{name} paused"),
                _ => format!("{name} resumed"),
            }
        } else if d.denied > 0 {
            format!("Not allowed: {name} runs as {user}")
        } else {
            format!("{name} had already stopped")
        };
        self.say(&t);
        self.show(ui)
    }

    fn key(&mut self, t: &str, typing: bool, mods: bool, ui: &MonitorWindow) -> bool {
        use slint::platform::Key;
        let is = |k: Key| t == SharedString::from(k).as_str();
        let lines = Self::lines(ui) as i64;
        if is(Key::Escape) {
            if self.ask.is_some() {
                self.ask = None;
            } else if typing || !ui.get_find().is_empty() {
                ui.set_find("".into());
                ui.invoke_focus_keys();
                self.first = 0;
                return {
                    self.again(ui);
                    true
                };
            } else {
                self.sel = None;
            }
        } else if is(Key::Return) {
            if typing {
                ui.invoke_focus_keys();
                if !self.rows.is_empty() {
                    self.mv(0, ui);
                }
            } else {
                self.confirm();
            }
        } else if is(Key::DownArrow) || is(Key::UpArrow) {
            ui.invoke_focus_keys();
            self.ask = None;
            self.mv(if is(Key::DownArrow) { 1 } else { -1 }, ui);
        } else if is(Key::PageDown) || is(Key::PageUp) {
            self.ask = None;
            self.mv(if is(Key::PageDown) { lines } else { -lines }, ui);
        } else if typing || mods {
            return false;
        } else if is(Key::Home) {
            self.mv(-1_000_000, ui);
        } else if is(Key::End) {
            self.mv(1_000_000, ui);
        } else if is(Key::LeftArrow) || is(Key::RightArrow) {
            let i = SORTS.iter().position(|s| *s == self.sort).unwrap_or(0);
            let j = if is(Key::RightArrow) { (i + 1) % SORTS.len() } else { (i + SORTS.len() - 1) % SORTS.len() };
            self.sort_by(SORTS[j], ui);
        } else if t == "/" || t == "f" {
            ui.invoke_focus_find();
        } else if t == "t" || is(Key::Delete) {
            let c = self.cur().cloned();
            self.propose("TERM", c, ui);
        } else if t == "k" {
            let c = self.cur().cloned();
            self.propose("KILL", c, ui);
        } else if t == "p" {
            let c = self.cur().cloned();
            self.pause(c, ui);
        } else if t == "e" {
            self.set_view(if self.view == "tree" { "list" } else { "tree" }, ui);
        } else if t == "a" {
            self.set_view(if self.view == "apps" { "list" } else { "apps" }, ui);
        } else if t == "+" || t == "-" {
            self.pace(if t == "+" { 1 } else { -1 }, ui);
        } else if t == "r" {
            self.sort_by(self.sort, ui);
        } else if t == "q" {
            // Hors de ce rappel : fermer la fenêtre la détruit.
            let w = ui.as_weak();
            slint::Timer::single_shot(Duration::ZERO, move || {
                if let Some(ui) = w.upgrade() {
                    let _ = ui.hide();
                    super::closed("monitor");
                }
            });
        } else {
            return false;
        }
        self.show(ui);
        true
    }

    /// Met la fenêtre à jour : les lignes visibles, la ligne choisie, le pied.
    fn show(&self, ui: &MonitorWindow) {
        let lines = Self::lines(ui);
        let parent: HashMap<i32, &Text> = self.snap.as_ref().map(|s| s.procs.iter().map(|p| (p.pid, &p.name)).collect()).unwrap_or_default();
        let apps = self.view == "apps";
        let vis: Vec<MonRow> = self.rows[self.first.min(self.rows.len())..]
            .iter()
            .take(lines)
            .map(|r| MonRow {
                chosen: self.sel.as_ref() == Some(&r.key),
                pid: if apps { if r.n > 1 { format!("×{}", r.n) } else { String::new() } } else { r.pid.to_string() }.into(),
                name: r.name.as_ref().into(),
                depth: r.depth.min(12) as i32,
                cmd: match r.state {
                    'T' => "paused".into(),
                    'Z' => "finished, waiting for its parent".into(),
                    _ => r.cmd.as_ref().into(),
                },
                user: r.user.as_ref().into(),
                threads: r.threads.to_string().into(),
                mem: if r.mem > 0 { size(r.mem as f64) } else { "–".into() }.into(),
                gpu: pct(r.gpu).into(),
                cpu: pct(r.cpu).into(),
                paused: r.state == 'T',
            })
            .collect();
        let m = &self.model;
        while m.row_count() > vis.len() {
            m.remove(m.row_count() - 1);
        }
        for (i, r) in vis.into_iter().enumerate() {
            if i >= m.row_count() {
                m.push(r);
            } else if m.row_data(i).as_ref() != Some(&r) {
                m.set_row_data(i, r);
            }
        }
        ui.set_first(self.first as i32);
        ui.set_total(self.rows.len() as i32);
        ui.set_count(format!("{} {}", self.rows.len(), if apps { "APPS" } else { "PROCESSES" }).into());
        ui.set_view(self.view.into());
        ui.set_sort(self.sort.into());
        ui.set_up(self.up);

        let cur = self.cur();
        let (title, sub, alarm) = if let Some((sig, r)) = &self.ask {
            let verb = match *sig {
                "TERM" => "Quit",
                "KILL" => "Kill",
                _ => "Pause",
            };
            let n = r.all.len();
            let vital = VITAL.contains(&r.name.as_ref());
            let sub = if vital {
                "This can close your whole session"
            } else {
                match *sig {
                    "TERM" => "It gets the chance to save first",
                    "KILL" => "Unsaved work is lost",
                    _ => "It freezes until you resume it",
                }
            };
            (format!("{verb} {}{}", r.name, if n > 1 { format!(" ({n} processes)?") } else { "?".into() }), sub.to_string(), vital)
        } else {
            let title = if !self.said.is_empty() {
                self.said.clone()
            } else {
                cur.map_or("Select a process to stop it".into(), |r| r.name.to_string())
            };
            let sub = match cur {
                None => HINT.to_string(),
                Some(r) if r.key == "2" => "The system itself".into(),
                Some(r) => {
                    let up = self.snap.as_ref().map_or(0.0, |s| s.up);
                    let hz = 100.0; // USER_HZ, comme la version QML
                    format!(
                        "{} · {}{}{}",
                        if apps {
                            format!("{} {}", r.n, if r.n > 1 { "processes" } else { "process" })
                        } else {
                            format!("PID {} · from {}", r.pid, parent.get(&r.ppid).map_or("kernel", |n| n.as_ref()))
                        },
                        ago(up - r.start as f64 / hz),
                        if r.state == 'T' { " · paused" } else { "" },
                        if r.cmd.is_empty() { String::new() } else { format!(" · {}", r.cmd) }
                    )
                }
            };
            (title, sub, false)
        };
        ui.set_title_lit(self.ask.is_some() || cur.is_some() || !self.said.is_empty());
        ui.set_headline(title.into());
        ui.set_sub(sub.into());
        ui.set_alarm(alarm);
        ui.set_ask(self.ask.as_ref().map_or("", |a| a.0).into());
        ui.set_can_act(cur.is_some_and(|r| !r.all.is_empty()));
        ui.set_cur_paused(cur.is_some_and(|r| r.state == 'T'));
    }
}

/// Une courbe en points, le présent à droite. Sur une seule ligne, c'est l'éclat du point qui compte.
fn chart(vs: &VecDeque<f32>, w: f32, h: f32, pitch: f32, max: f32, alarm: bool, scale: f32) -> slint::Image {
    let (pw, ph) = ((w * scale).round().max(1.0) as u32, (h * scale).round().max(1.0) as u32);
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(pw, ph);
    let cols = ((w + 2.0) / pitch).floor().max(1.0) as usize;
    let rows = ((h + 2.0) / pitch).floor().max(1.0) as usize;
    let d = pitch - 2.0;
    let step = (w - d) / (cols.max(2) - 1) as f32;
    // max ≤ 0 : à l'échelle de ce qu'on voit (le réseau), 20 Ko/s au moins.
    let max = if max > 0.0 { max } else { vs.iter().rev().take(cols).fold(20000.0f32, |a, &b| a.max(b)) };
    let (hi, fg, red) = ([0x26, 0x26, 0x29], [0xf2, 0xf2, 0xf2], [0xd7, 0x19, 0x21]);
    let stride = pw as usize;
    let px = buf.make_mut_slice();
    for i in 0..cols {
        let raw = (vs.len() + i).checked_sub(cols).and_then(|k| vs.get(k));
        let v = raw.map_or(-1.0, |r| r / max);
        let lit = if v < 0.0 { 0 } else if rows == 1 { 1 } else { ((v * rows as f32).round() as usize).max(1) };
        for r in 0..rows {
            let c: [u8; 3] = if r >= lit {
                hi
            } else if alarm && v > 0.9 {
                red
            } else if rows == 1 {
                let a = v.max(0.0).sqrt().min(1.0);
                std::array::from_fn(|k| (hi[k] as f32 + (fg[k] as f32 - hi[k] as f32) * a).round() as u8)
            } else {
                fg
            };
            // Le rond, lissé au bord.
            let (cx, cy, rad) = ((i as f32 * step + d / 2.0) * scale, (h - (r + 1) as f32 * pitch + 2.0 + d / 2.0) * scale, d / 2.0 * scale);
            let (x0, x1) = (((cx - rad).floor().max(0.0)) as usize, ((cx + rad).ceil() as usize).min(pw as usize));
            let (y0, y1) = (((cy - rad).floor().max(0.0)) as usize, ((cy + rad).ceil().max(0.0) as usize).min(ph as usize));
            for y in y0..y1 {
                for x in x0..x1 {
                    let dist = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                    let a = (rad - dist + 0.5).clamp(0.0, 1.0);
                    if a > 0.0 {
                        px[y * stride + x] = slint::Rgba8Pixel { r: c[0], g: c[1], b: c[2], a: (a * 255.0) as u8 };
                    }
                }
            }
        }
    }
    slint::Image::from_rgba8(buf)
}
