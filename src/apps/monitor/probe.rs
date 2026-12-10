//! L'état du PC, lu directement dans /proc et /sys (ce que faisait backends/monitor.py, sans Python).
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type Text = Arc<str>;

pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub name: Text,
    pub cmd: Text,
    pub user: Text,
    pub state: char,
    pub threads: i64,
    pub start: u64,
    pub mem: u64,
    pub cpu: f64,
    pub gpu: f64,
}

#[derive(Clone, Copy)]
pub struct Gpu {
    pub asleep: bool,
    pub use_: f64,
    pub used: f64,
    pub total: f64,
    pub temp: f64,
    pub watts: f64,
}

pub struct Mount {
    pub name: String,
    pub free: u64,
    pub full: f64,
}

pub struct Snap {
    pub first: bool,
    pub cpu: f64,
    pub model: Text,
    pub temp: f64,
    pub ghz: f64,
    pub cores: Vec<(Text, f64, f64)>, // nom, charge, température
    pub load: [f64; 3],
    pub up: f64,
    pub mem: (u64, u64),
    pub swap: (u64, u64),
    pub cached: u64,
    /// None : pas de carte Nvidia, ou elle ne répond pas.
    pub gpu: Option<Gpu>,
    pub igpu: f64,
    pub net: (f64, f64),
    pub moved: (u64, u64),
    pub addr: String,
    pub disk: (f64, f64),
    pub mounts: Vec<Mount>,
    pub fan: u64,
    pub battery: Option<u32>,
    pub procs: Vec<Proc>,
}

pub struct Done {
    pub sig: &'static str,
    pub ok: u32,
    pub denied: u32,
}

fn read(path: &str) -> String {
    fs::read_to_string(path).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn num(s: &str) -> f64 {
    s.trim().parse().unwrap_or(0.0)
}

/// Les noms d'un dossier, triés (le glob du pauvre).
fn ls(dir: &str) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn hwmons() -> Vec<String> {
    ls("/sys/class/hwmon").into_iter().map(|h| format!("/sys/class/hwmon/{h}")).collect()
}

/// Le premier capteur de cette puce dont l'étiquette commence ainsi (vide : n'importe lequel).
fn sensor(chip: &str, label: &str) -> Option<String> {
    for d in hwmons() {
        if read(&format!("{d}/name")) != chip {
            continue;
        }
        for f in ls(&d).into_iter().filter(|f| f.starts_with("temp") && f.ends_with("_input")) {
            let path = format!("{d}/{f}");
            if label.is_empty() || read(&path.replace("_input", "_label")).starts_with(label) {
                return Some(path);
            }
        }
    }
    None
}

fn range_set(s: &str) -> HashSet<usize> {
    let mut out = HashSet::new();
    for part in s.split(',').filter(|p| !p.is_empty()) {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        if let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) {
            out.extend(a..=b);
        }
    }
    out
}

fn cpu_times() -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for line in fs::read_to_string("/proc/stat").unwrap_or_default().lines() {
        if !line.starts_with("cpu") {
            break;
        }
        let v: Vec<u64> = line.split_whitespace().skip(1).take(8).map(|x| x.parse().unwrap_or(0)).collect();
        let sum: u64 = v.iter().sum();
        out.push((sum - v.get(3).unwrap_or(&0) - v.get(4).unwrap_or(&0), sum));
    }
    out
}

fn net() -> (u64, u64) {
    let (mut down, mut up) = (0, 0);
    for line in fs::read_to_string("/proc/net/dev").unwrap_or_default().lines().skip(2) {
        let Some((name, v)) = line.split_once(':') else { continue };
        // Les vraies cartes seulement : un VPN ou un conteneur compterait deux fois.
        if fs::metadata(format!("/sys/class/net/{}/device", name.trim())).is_ok() {
            let v: Vec<u64> = v.split_whitespace().map(|x| x.parse().unwrap_or(0)).collect();
            down += v.first().unwrap_or(&0);
            up += v.get(8).unwrap_or(&0);
        }
    }
    (down, up)
}

fn disk() -> (u64, u64) {
    let (mut r, mut w) = (0, 0);
    for b in ls("/sys/block") {
        if fs::metadata(format!("/sys/block/{b}/device")).is_err() {
            continue;
        }
        let v: Vec<u64> = read(&format!("/sys/block/{b}/stat")).split_whitespace().map(|x| x.parse().unwrap_or(0)).collect();
        if v.len() > 6 {
            r += v[2] * 512;
            w += v[6] * 512;
        }
    }
    (r, w)
}

fn mounts() -> Vec<Mount> {
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    for line in fs::read_to_string("/proc/mounts").unwrap_or_default().lines() {
        let mut it = line.split_whitespace();
        let (Some(dev), Some(path)) = (it.next(), it.next()) else { continue };
        if !dev.starts_with("/dev/") || dev.starts_with("/dev/loop") || !seen.insert(dev.to_string()) {
            continue;
        }
        let path = path.replace("\\040", " ");
        let Ok(c) = std::ffi::CString::new(path.as_str()) else { continue };
        let mut fs: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut fs) } != 0 {
            continue;
        }
        let f = fs.f_frsize;
        let total = fs.f_blocks * f;
        if total > 4_000_000_000 {
            let name = if path == "/" { "System".into() } else { path.rsplit('/').next().unwrap_or("").to_string() };
            out.push(Mount { name, free: fs.f_bavail * f, full: (fs.f_blocks - fs.f_bfree) as f64 / fs.f_blocks as f64 });
        }
    }
    out
}

/// Notre adresse sur le réseau : rien ne part, on lit juste celle que le noyau choisirait.
fn addr() -> String {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("192.0.2.1:9").and_then(|_| s.local_addr()))
        .map(|a| a.ip().to_string())
        .unwrap_or_default()
}

fn smi(args: &[&str]) -> String {
    std::process::Command::new("nvidia-smi")
        .args(args)
        .stderr(std::process::Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// La carte Nvidia et ce que chaque processus y consomme. Endormie, on la laisse dormir.
fn nvidia(dev: &str) -> (Option<Gpu>, HashMap<i32, f64>) {
    let mut per = HashMap::new();
    if read(&format!("{dev}/power/runtime_status")) == "suspended" {
        return (Some(Gpu { asleep: true, use_: 0.0, used: 0.0, total: 0.0, temp: 0.0, watts: 0.0 }), per);
    }
    let out = smi(&["--query-gpu=utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw", "--format=csv,noheader,nounits"]);
    let v: Vec<f64> = out.lines().next().unwrap_or("").split(',').map(num).collect();
    if v.len() < 5 {
        return (None, per);
    }
    for line in smi(&["pmon", "-c", "1", "-s", "u"]).lines() {
        let p: Vec<&str> = line.split_whitespace().collect();
        if let (true, Ok(pid)) = (p.len() > 3, p.get(1).unwrap_or(&"").parse::<i32>()) {
            per.insert(pid, num(p[3]));
        }
    }
    (Some(Gpu { asleep: false, use_: v[0] / 100.0, used: v[1] * 1048576.0, total: v[2] * 1048576.0, temp: v[3], watts: v[4] }), per)
}

const RUNNERS: &[&str] = &["python", "node", "bun", "java", "deno", "ruby", "perl", "bash", "sh", "fish"];

struct Raw {
    t: Instant,
    cpu: Vec<(u64, u64)>,
    net: (u64, u64),
    disk: (u64, u64),
    /// pid -> (départ, tics de processeur, ns sur la carte intégrée)
    ticks: HashMap<i32, (u64, u64, u64)>,
}

pub struct Probe {
    hz: f64,
    page: u64,
    model: Text,
    cpu_temp: Option<String>,
    cores: Vec<(Text, Option<String>)>,
    freqs: Vec<String>,
    fans: Vec<String>,
    battery: Option<String>,
    gpu: Arc<Mutex<(Option<Gpu>, HashMap<i32, f64>)>>,
    names: HashMap<(i32, String), Text>,
    cmds: HashMap<(i32, u64), Text>,
    users: HashMap<u32, Text>,
    dri: HashMap<i32, Vec<String>>,
    old: Option<Raw>,
    n: u64,
}

impl Probe {
    pub fn new() -> Probe {
        let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        // Les cœurs : P (performance) et E (économie) sur les processeurs hybrides.
        let found: HashMap<String, String> = hwmons()
            .iter()
            .flat_map(|d| ls(d).into_iter().filter(|f| f.starts_with("temp") && f.ends_with("_input")).map(move |f| format!("{d}/{f}")))
            .map(|p| (read(&p.replace("_input", "_label")), p))
            .collect();
        let eco = range_set(&read("/sys/devices/cpu_atom/cpus"));
        let mut count = HashMap::new();
        let cores = (0..n)
            .map(|i| {
                let kind = if eco.is_empty() { "" } else if eco.contains(&i) { "E" } else { "P" };
                let c = count.entry(kind).or_insert(0);
                *c += 1;
                let id = read(&format!("/sys/devices/system/cpu/cpu{i}/topology/core_id"));
                (Text::from(format!("{kind}{c}")), found.get(&format!("Core {id}")).cloned())
            })
            .collect();
        let model = read("/proc/cpuinfo")
            .lines()
            .find(|l| l.starts_with("model name"))
            .and_then(|l| l.split_once(':'))
            .map(|(_, m)| ["(R)", "(TM)", "Intel", "AMD"].iter().fold(m.to_string(), |m, x| m.replace(x, "")).trim().to_string())
            .unwrap_or_default();
        let freqs = ls("/sys/devices/system/cpu")
            .into_iter()
            .filter(|c| c.strip_prefix("cpu").is_some_and(|n| n.parse::<u32>().is_ok()))
            .map(|c| format!("/sys/devices/system/cpu/{c}/cpufreq/scaling_cur_freq"))
            .collect();
        let fans = hwmons()
            .iter()
            .flat_map(|d| ls(d).into_iter().filter(|f| f.starts_with("fan") && f.ends_with("_input")).map(move |f| format!("{d}/{f}")))
            .collect();
        let battery = ls("/sys/class/power_supply")
            .into_iter()
            .map(|b| format!("/sys/class/power_supply/{b}"))
            .find(|b| read(&format!("{b}/type")) == "Battery" && read(&format!("{b}/present")) != "0");
        let dgpu = ls("/sys/bus/pci/devices").into_iter().map(|d| format!("/sys/bus/pci/devices/{d}")).find(|d| {
            read(&format!("{d}/vendor")) == "0x10de" && read(&format!("{d}/class")).starts_with("0x03")
        });
        let gpu = Arc::new(Mutex::new((None, HashMap::new())));
        // nvidia-smi répond lentement : son propre fil, pour ne pas retarder les relevés.
        if let Some(dev) = dgpu.clone() {
            let shared = Arc::downgrade(&gpu);
            std::thread::spawn(move || {
                while let Some(g) = shared.upgrade() {
                    drop(g);
                    let r = nvidia(&dev);
                    let Some(g) = shared.upgrade() else { break };
                    *g.lock().unwrap() = r;
                    drop(g);
                    std::thread::sleep(Duration::from_secs(1));
                }
            });
        }
        Probe {
            hz: unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64,
            page: unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64,
            model: (&*model).into(),
            cpu_temp: sensor("coretemp", "Package").or_else(|| sensor("k10temp", "Tctl")).or_else(|| sensor("acpitz", "")),
            cores,
            freqs,
            fans,
            battery,
            gpu,
            names: HashMap::new(),
            cmds: HashMap::new(),
            users: HashMap::new(),
            dri: HashMap::new(),
            old: None,
            n: 0,
        }
    }

    fn name(&mut self, pid: i32, comm: &str) -> Text {
        if self.names.len() > 8000 {
            self.names.clear();
        }
        let key = (pid, comm.to_string());
        if let Some(n) = self.names.get(&key) {
            return n.clone();
        }
        let mut exe = fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().trim_end_matches(" (deleted)").to_string()))
            .unwrap_or_else(|| comm.to_string());
        // « python3 » ne dit rien : le nom du script, si on le trouve.
        if RUNNERS.contains(&exe.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')) {
            let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let line = String::from_utf8_lossy(&line);
            let args: Vec<&str> = line.split('\0').skip(1).collect();
            let script = if args.contains(&"-c") || args.contains(&"-e") { "" } else { args.iter().find(|a| !a.is_empty() && !a.starts_with('-')).copied().unwrap_or("") };
            let first = script.split('\n').next().unwrap_or("").trim_end_matches('/');
            let base: String = first.rsplit('/').next().unwrap_or("").chars().take(40).collect();
            exe = if base.is_empty() { comm.to_string() } else { base };
        }
        let exe = exe.strip_prefix('.').unwrap_or(&exe);
        let exe = exe.strip_suffix("-wrapped").unwrap_or(exe);
        let n: Text = if exe.is_empty() { comm.into() } else { exe.into() };
        self.names.insert(key, n.clone());
        n
    }

    fn command(&mut self, pid: i32, start: u64) -> Text {
        if self.cmds.len() > 8000 {
            self.cmds.clear();
        }
        self.cmds
            .entry((pid, start))
            .or_insert_with(|| {
                let raw = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                let s = String::from_utf8_lossy(&raw).replace('\0', " ");
                let s: String = s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect();
                s.into()
            })
            .clone()
    }

    fn user(&mut self, uid: u32) -> Text {
        self.users
            .entry(uid)
            .or_insert_with(|| {
                let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
                let mut buf = [0 as libc::c_char; 2048];
                let mut res = std::ptr::null_mut();
                unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut res) };
                if res.is_null() {
                    uid.to_string().into()
                } else {
                    unsafe { std::ffi::CStr::from_ptr(pw.pw_name) }.to_string_lossy().as_ref().into()
                }
            })
            .clone()
    }

    /// Le temps de calcul (ns) qu'un processus a pris sur la carte intégrée (Intel, AMD).
    fn intel(&mut self, pid: i32, seen: &mut HashSet<String>, refresh: bool) -> u64 {
        if refresh || !self.dri.contains_key(&pid) {
            let fds = fs::read_dir(format!("/proc/{pid}/fd"))
                .map(|d| {
                    d.flatten()
                        .filter(|e| fs::read_link(e.path()).is_ok_and(|l| l.starts_with("/dev/dri/")))
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            self.dri.insert(pid, fds);
        }
        let mut total = 0;
        for fd in &self.dri[&pid] {
            let info = fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}")).unwrap_or_default();
            let client = info.lines().find_map(|l| l.strip_prefix("drm-client-id:")).map(str::trim).unwrap_or("");
            if client.is_empty() || !seen.insert(client.to_string()) {
                continue;
            }
            for l in info.lines() {
                if let Some((k, v)) = l.split_once(':')
                    && (k.starts_with("drm-engine-render") || k.starts_with("drm-engine-gfx"))
                {
                    total += v.split_whitespace().next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
                }
            }
        }
        total
    }

    /// Un relevé. Les débits et les pourcentages viennent de l'écart avec le précédent.
    pub fn sample(&mut self) -> Snap {
        let refresh = self.n % 10 == 0;
        self.n += 1;
        let t = Instant::now();
        let uptime = num(read("/proc/uptime").split_whitespace().next().unwrap_or("0"));
        let first = self.old.is_none();
        let cores = self.cores.len().max(1) as f64;
        let (mut procs, mut ticks, mut seen) = (Vec::new(), HashMap::new(), HashSet::new());
        let mut kernel = Proc {
            pid: 2, ppid: 0, name: "kernel".into(), cmd: "".into(), user: "root".into(),
            state: 'S', threads: 0, start: 0, mem: 0, cpu: 0.0, gpu: 0.0,
        };
        let mut kticks = 0;
        let mut alive = HashSet::new();
        for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else { continue };
            let Ok(s) = fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
            let (Some(a), Some(b)) = (s.find('('), s.rfind(')')) else { continue };
            let comm = &s[a + 1..b];
            let f: Vec<&str> = s[b + 2..].split_whitespace().collect();
            if f.len() < 20 {
                continue;
            }
            let n = |i: usize| f[i].parse::<i64>().unwrap_or(0);
            let tk = (n(11) + n(12)) as u64;
            if f[1] == "2" || pid == 2 {
                kernel.threads += 1;
                kticks += tk;
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            let m: Vec<u64> = read(&format!("/proc/{pid}/statm")).split_whitespace().map(|x| x.parse().unwrap_or(0)).collect();
            let start = n(19) as u64;
            alive.insert(pid);
            let ns = self.intel(pid, &mut seen, refresh);
            ticks.insert(pid, (start, tk, ns));
            procs.push(Proc {
                pid,
                ppid: n(1) as i32,
                name: self.name(pid, comm),
                cmd: self.command(pid, start),
                user: self.user(meta.uid()),
                state: f[0].chars().next().unwrap_or('?'),
                threads: n(17),
                start,
                // Sans la part commune à plusieurs processus, qu'on compterait plusieurs fois.
                mem: if m.len() > 2 { m[1].saturating_sub(m[2]) * self.page } else { 0 },
                cpu: 0.0,
                gpu: 0.0,
            });
        }
        self.dri.retain(|p, _| alive.contains(p));
        ticks.insert(2, (0, kticks, 0));
        procs.insert(0, kernel);
        let now = Raw { t, cpu: cpu_times(), net: net(), disk: disk(), ticks };
        let old = self.old.as_ref().unwrap_or(&now);
        let dt = (now.t - old.t).as_secs_f64().max(1e-3);
        let load: Vec<f64> = now.cpu.iter().zip(&old.cpu).map(|(a, b)| a.0.saturating_sub(b.0) as f64 / (a.1.saturating_sub(b.1)).max(1) as f64).collect();
        let (gpu, per) = if first { (None, HashMap::new()) } else { self.gpu.lock().unwrap().clone() };
        let mut busy = 0.0;
        for p in &mut procs {
            let (start, tk, ns) = now.ticks[&p.pid];
            let was = old.ticks.get(&p.pid).filter(|w| w.0 == start);
            let g = was.map_or(0.0, |w| ns.saturating_sub(w.2) as f64 / 1e9 / dt);
            busy += g;
            p.cpu = if first {
                tk as f64 / self.hz / (uptime - start as f64 / self.hz).max(1.0)
            } else {
                was.map_or(0.0, |w| tk.saturating_sub(w.1) as f64 / self.hz / dt)
            } / cores;
            p.gpu = (g + per.get(&p.pid).unwrap_or(&0.0) / 100.0).min(1.0);
        }
        let info = fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let mem: HashMap<&str, u64> = info
            .lines()
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k, v.split_whitespace().next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0) * 1024))
            .collect();
        let mi = |k: &str| *mem.get(k).unwrap_or(&0);
        let la: Vec<f64> = read("/proc/loadavg").split_whitespace().take(3).map(num).collect();
        let rate = |a: (u64, u64), b: (u64, u64)| (a.0.saturating_sub(b.0) as f64 / dt, a.1.saturating_sub(b.1) as f64 / dt);
        let snap = Snap {
            first,
            cpu: load.first().copied().unwrap_or(0.0),
            model: self.model.clone(),
            temp: self.cpu_temp.as_deref().map_or(0.0, |p| num(&read(p)) / 1000.0),
            ghz: self.freqs.iter().map(|p| num(&read(p))).fold(0.0, f64::max) / 1e6,
            cores: self.cores.iter().zip(load.iter().skip(1)).map(|(c, &l)| (c.0.clone(), l, c.1.as_deref().map_or(0.0, |p| num(&read(p)) / 1000.0))).collect(),
            load: [la.first().copied().unwrap_or(0.0), la.get(1).copied().unwrap_or(0.0), la.get(2).copied().unwrap_or(0.0)],
            up: uptime,
            mem: (mi("MemTotal") - mi("MemAvailable"), mi("MemTotal")),
            swap: (mi("SwapTotal") - mi("SwapFree"), mi("SwapTotal")),
            cached: (mi("Cached") + mi("SReclaimable")).saturating_sub(mi("Shmem")),
            gpu,
            igpu: busy.min(1.0),
            net: rate(now.net, old.net),
            moved: now.net,
            addr: addr(),
            disk: rate(now.disk, old.disk),
            mounts: mounts(),
            fan: self.fans.iter().map(|f| num(&read(f)) as u64).max().unwrap_or(0),
            battery: self.battery.as_ref().map(|b| num(&read(&format!("{b}/capacity"))) as u32),
            procs,
        };
        self.old = Some(now);
        snap
    }
}

/// Envoie ce signal à ces processus (pid, départ). Le départ évite de viser un autre
/// processus qui aurait repris le numéro.
pub fn kill(sig: &'static str, targets: &[(i32, u64)]) -> Done {
    let num = match sig {
        "TERM" => libc::SIGTERM,
        "KILL" => libc::SIGKILL,
        "STOP" => libc::SIGSTOP,
        _ => libc::SIGCONT,
    };
    let mut done = Done { sig, ok: 0, denied: 0 };
    for &(pid, start) in targets {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
        if fd < 0 {
            continue;
        }
        let s = read(&format!("/proc/{pid}/stat"));
        let now = s.rfind(')').and_then(|b| s[b + 2..].split_whitespace().nth(19)).and_then(|x| x.parse::<u64>().ok());
        if pid >= 3 && now == Some(start) {
            let r = unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd, num, std::ptr::null::<libc::siginfo_t>(), 0) };
            if r == 0 {
                done.ok += 1;
            } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) {
                done.denied += 1;
            }
        }
        unsafe { libc::close(fd) };
    }
    done
}
