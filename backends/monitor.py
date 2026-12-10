#!/usr/bin/env python3
"""L'état du PC, une ligne JSON par seconde, tant que le moniteur est ouvert (Stats.qml).
Sur l'entrée : « KILL pid:départ … » envoie ce signal à ces processus."""
import glob, json, os, pwd, re, select, signal, socket, subprocess, sys, threading, time

PAGE, HZ, CORES = os.sysconf("SC_PAGE_SIZE"), os.sysconf("SC_CLK_TCK"), os.cpu_count()
DGPU = next((os.path.dirname(p) for p in glob.glob("/sys/bus/pci/devices/*/vendor")
             if open(p).read().strip() == "0x10de" and open(os.path.dirname(p) + "/class").read().startswith("0x03")), None)
RUNNERS = re.compile(r"^(python|node|bun|java|deno|ruby|perl|bash|sh|fish)[\d.]*$")


def read(path, default=""):
    try:
        with open(path) as f:
            return f.read().strip()
    except OSError:
        return default


def sensor(chip, *labels):
    """Le premier capteur de cette puce (dont l'étiquette commence ainsi), ou None."""
    for d in glob.glob("/sys/class/hwmon/hwmon*"):
        if read(d + "/name") == chip:
            for f in sorted(glob.glob(d + "/temp*_input")):
                if not labels or read(f.replace("_input", "_label")).startswith(labels):
                    return f
    return None


CPU_TEMP = sensor("coretemp", "Package") or sensor("k10temp", "Tctl") or sensor("acpitz")
def coretemps():
    """Pour chaque cœur, son étiquette (P : performance, E : économie) et son capteur."""
    found = {read(f.replace("_input", "_label")): f for f in glob.glob("/sys/class/hwmon/hwmon*/temp*_input")}
    eco = set()
    for part in filter(None, read("/sys/devices/cpu_atom/cpus").split(",")):
        a, _, b = part.partition("-")
        eco |= set(range(int(a), int(b or a) + 1))
    out, count = [], {"P": 0, "E": 0, "": 0}
    for i in range(CORES):
        kind = "" if not eco else "E" if i in eco else "P"
        count[kind] += 1
        out.append((f"{kind}{count[kind]}", found.get("Core " + read(f"/sys/devices/system/cpu/cpu{i}/topology/core_id", "?"))))
    return out


CORE = coretemps()
MODEL = re.sub(r"\(R\)|\(TM\)|Intel|AMD", "", next((l.split(":")[1] for l in read("/proc/cpuinfo").splitlines() if l.startswith("model name")), "")).strip()
FANS = sorted(glob.glob("/sys/class/hwmon/hwmon*/fan*_input"))


def cpu():
    """(occupé, total) pour tout le processeur puis chaque cœur."""
    out = []
    for line in read("/proc/stat").splitlines():
        if not line.startswith("cpu"):
            break
        v = [int(x) for x in line.split()[1:9]]
        out.append((sum(v) - v[3] - v[4], sum(v)))
    return out


def net():
    down = up = 0
    for line in read("/proc/net/dev").splitlines()[2:]:
        name, v = line.split(":")
        # Les vraies cartes seulement : un VPN ou un conteneur compterait deux fois.
        if os.path.exists(f"/sys/class/net/{name.strip()}/device"):
            v = v.split()
            down, up = down + int(v[0]), up + int(v[8])
    return down, up


def disk():
    r = w = 0
    for d in glob.glob("/sys/block/*/device"):
        v = read(os.path.dirname(d) + "/stat").split()
        if len(v) > 6:
            r, w = r + int(v[2]) * 512, w + int(v[6]) * 512
    return r, w


def mounts():
    out, seen = [], set()
    for line in read("/proc/mounts").splitlines():
        dev, path = line.split()[:2]
        if not dev.startswith("/dev/") or dev.startswith("/dev/loop") or dev in seen:
            continue
        seen.add(dev)
        path = path.replace("\\040", " ")
        try:
            fs = os.statvfs(path)
        except OSError:
            continue
        if fs.f_blocks * fs.f_frsize > 4e9:
            out.append({"name": "System" if path == "/" else os.path.basename(path), "used": (fs.f_blocks - fs.f_bfree) * fs.f_frsize, "free": fs.f_bavail * fs.f_frsize, "total": fs.f_blocks * fs.f_frsize})
    return out


def link():
    """La carte réseau qui sort, et notre adresse."""
    dev = next((l.split()[0] for l in read("/proc/net/route").splitlines()[1:] if l.split()[1] == "00000000"), "")
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            s.connect(("192.0.2.1", 9))  # rien ne part : on lit juste l'adresse choisie
            return dev, s.getsockname()[0]
    except OSError:
        return dev, ""


def number(s):
    try:
        return float(s)
    except ValueError:
        return 0.0


def smi(*args):
    try:
        return subprocess.run(["nvidia-smi", *args], capture_output=True, text=True, timeout=3).stdout
    except (OSError, subprocess.TimeoutExpired):
        return ""


def nvidia():
    """La carte, et ce que chaque processus y consomme. Endormie, on la laisse dormir."""
    if not DGPU:
        return None, {}
    if read(DGPU + "/power/runtime_status") == "suspended":
        return {"asleep": True}, {}
    v = smi("--query-gpu=utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,clocks.gr", "--format=csv,noheader,nounits").strip().split("\n")[0].split(",")
    if len(v) < 6:
        return None, {}
    use, used, total, temp, watts, mhz = map(number, v)
    per = {}
    for line in smi("pmon", "-c", "1", "-s", "u").splitlines():
        p = line.split()
        if len(p) > 3 and p[1].isdigit():
            per[int(p[1])] = number(p[3])
    return {"use": use / 100, "used": used * 2**20, "total": total * 2**20, "temp": temp, "watts": watts, "mhz": mhz}, per


def name(pid, comm, cache={}):
    key = (pid, comm)
    if key not in cache:
        try:
            exe = os.path.basename(os.readlink(f"/proc/{pid}/exe").removesuffix(" (deleted)"))
        except OSError:
            exe = comm
        if RUNNERS.match(exe):  # « python3 » ne dit rien : le nom du script, si
            args = read(f"/proc/{pid}/cmdline").split("\0")[1:]
            script = next((a for a in args if a and not a.startswith("-")), "") if "-c" not in args and "-e" not in args else ""
            exe = os.path.basename(script.split("\n")[0].rstrip("/"))[:40] or comm
        cache[key] = exe.removeprefix(".").removesuffix("-wrapped") or comm
        if len(cache) > 8000:
            cache.clear()
            return exe
    return cache[key]


DRI = {}  # pid -> ses accès à la carte graphique intégrée


def intel(pid, seen, refresh):
    """Le temps de calcul (ns) qu'un processus a pris sur la carte Intel ou AMD."""
    if refresh or pid not in DRI:
        DRI[pid] = []
        try:
            for fd in os.scandir(f"/proc/{pid}/fd"):
                if os.readlink(fd.path).startswith("/dev/dri/"):
                    DRI[pid].append(fd.name)
        except OSError:
            pass
    total = 0
    for fd in DRI[pid]:
        info = dict(l.split(":", 1) for l in read(f"/proc/{pid}/fdinfo/{fd}").splitlines() if ":" in l)
        client = info.get("drm-client-id", "").strip()
        if not client or client in seen:
            continue
        seen.add(client)
        total += sum(int(v.split()[0]) for k, v in info.items() if k.startswith(("drm-engine-render", "drm-engine-gfx")))
    return total


USERS = {}


def user(uid):
    if uid not in USERS:
        try:
            USERS[uid] = pwd.getpwuid(uid).pw_name
        except KeyError:
            USERS[uid] = str(uid)
    return USERS[uid]


def command(pid, start, cache={}):
    key = (pid, start)
    if key not in cache:
        if len(cache) > 8000:
            cache.clear()
        cache[key] = " ".join(read(f"/proc/{pid}/cmdline").replace("\0", " ").split())[:300]
    return cache[key]


def processes(refresh):
    """pid -> ce qu'on en sait ; « ticks » et « ns » sont les compteurs du processeur et de la carte."""
    out, seen = {}, set()
    kernel = {"pid": 2, "ppid": 0, "name": "kernel", "cmd": "", "user": "root", "state": "S", "threads": 0, "nice": 0, "start": 0, "mem": 0, "ticks": 0, "ns": 0}
    for pid in filter(str.isdigit, os.listdir("/proc")):
        s = read(f"/proc/{pid}/stat")
        if not s:
            continue
        comm = s[s.index("(") + 1:s.rindex(")")]
        f = s[s.rindex(")") + 2:].split()
        ticks = int(f[11]) + int(f[12])
        if f[1] == "2" or pid == "2":
            kernel["threads"] += 1
            kernel["ticks"] += ticks
            continue
        try:
            uid = os.stat(f"/proc/{pid}").st_uid
        except OSError:
            continue
        m = read(f"/proc/{pid}/statm").split()
        out[int(pid)] = {
            "pid": int(pid), "ppid": int(f[1]), "name": name(pid, comm), "cmd": command(pid, f[19]), "user": user(uid),
            "state": f[0], "threads": int(f[17]), "nice": int(f[16]), "start": int(f[19]),
            # Sans la part commune à plusieurs processus, qu'on compterait plusieurs fois.
            "mem": max(0, (int(m[1]) - int(m[2])) * PAGE) if len(m) > 2 else 0,
            "ticks": ticks, "ns": intel(pid, seen, refresh),
        }
    for gone in set(DRI) - {str(p) for p in out}:
        del DRI[gone]
    return {2: kernel, **out}


def kill(line):
    """« KILL 123:456 » : le signal, puis pid:départ. Le départ évite de viser un autre processus qui aurait repris le numéro."""
    sig, *targets = line.split()
    num = {"TERM": signal.SIGTERM, "KILL": signal.SIGKILL, "STOP": signal.SIGSTOP, "CONT": signal.SIGCONT}[sig]
    done = {"sig": sig, "ok": 0, "denied": 0, "gone": 0}
    for t in targets:
        pid, start = map(int, t.split(":"))
        try:
            fd = os.pidfd_open(pid)
        except (OSError, ValueError):
            done["gone"] += 1
            continue
        try:
            s = read(f"/proc/{pid}/stat")
            if pid < 3 or not s or int(s[s.rindex(")") + 2:].split()[19]) != start:
                done["gone"] += 1
                continue
            signal.pidfd_send_signal(fd, num)
            done["ok"] += 1
        except PermissionError:
            done["denied"] += 1
        except ProcessLookupError:
            done["gone"] += 1
        finally:
            os.close(fd)
    return done


def wait(seconds):
    """Attend le prochain relevé, ou un ordre."""
    if not select.select([0], [], [], seconds)[0]:
        return
    data = os.read(0, 1 << 20)
    while data and not data.endswith(b"\n"):
        more = os.read(0, 1 << 20)
        if not more:
            break
        data += more
    if not data:
        sys.exit(0)  # le shell est parti
    for line in data.decode().splitlines():
        try:
            print(json.dumps({"done": kill(line)}), flush=True)
        except (ValueError, KeyError):
            pass
    time.sleep(0.25)  # le temps qu'ils partent


def main(every=1.0):
    old = None
    n = 0
    early = []  # la carte graphique répond lentement : on l'interroge pendant le premier relevé
    asking = threading.Thread(target=lambda: early.append(nvidia()), daemon=True)
    asking.start()
    while True:
        t = time.monotonic()
        now = {"t": t, "cpu": cpu(), "net": net(), "disk": disk(), "p": processes(n % 10 == 0)}
        n += 1
        # On attend devant l'écran : tout ce qui ne demande qu'un relevé part aussitôt,
        # les débits et les pourcentages au suivant.
        first = old is None
        uptime = number(read("/proc/uptime").split()[0])
        if first:
            old = now
        dt = max(t - old["t"], 1e-3)
        load = [max(0, a[0] - b[0]) / max(1, a[1] - b[1]) for a, b in zip(now["cpu"], old["cpu"])]
        if n == 2:
            asking.join()
        gpu, per = (None, {}) if first else early.pop() if n == 2 and early else nvidia()
        busy, procs = 0.0, []
        for pid, p in now["p"].items():
            was = old["p"].get(pid)
            known = was and was["start"] == p["start"]
            g = max(0, p["ns"] - was["ns"]) / 1e9 / dt if known else 0
            busy += g
            q = {**p, "cpu": (p["ticks"] / HZ / max(1, uptime - p["start"] / HZ) if first else max(0, p["ticks"] - was["ticks"]) / HZ / dt if known else 0) / CORES, "gpu": min(1, g + per.get(pid, 0) / 100)}
            del q["ticks"], q["ns"]
            procs.append(q)
        mem = {k: int(v.split()[0]) * 1024 for k, v in (l.split(":") for l in read("/proc/meminfo").splitlines())}
        freq = [int(x) for x in (read(p, "0") for p in glob.glob("/sys/devices/system/cpu/cpu*/cpufreq/scaling_cur_freq")) if x.isdigit()]
        print(json.dumps({
            "first": first, "cpu": load[0], "model": MODEL, "temp": number(read(CPU_TEMP, "")) / 1000 if CPU_TEMP else 0, "ghz": max(freq, default=0) / 1e6,
            "cores": [{"name": c[0], "load": v, "temp": number(read(c[1])) / 1000 if c[1] else 0} for c, v in zip(CORE, load[1:])],
            "load": os.getloadavg(), "up": uptime,
            "mem": [mem["MemTotal"] - mem["MemAvailable"], mem["MemTotal"]], "swap": [mem["SwapTotal"] - mem["SwapFree"], mem["SwapTotal"]],
            "cached": mem["Cached"] + mem["SReclaimable"] - mem["Shmem"], "free": mem["MemFree"],
            "gpu": gpu, "igpu": min(1, busy),
            "net": [(a - b) / dt for a, b in zip(now["net"], old["net"])], "moved": now["net"], "link": link(),
            "disk": [(a - b) / dt for a, b in zip(now["disk"], old["disk"])], "mounts": mounts(),
            "fan": max((int(read(f, "0") or 0) for f in FANS), default=0), "procs": procs,
        }), flush=True)
        old = now
        wait(max(0.1, {1: 0.15, 2: 0.5}.get(n, every) - (time.monotonic() - t)))


if __name__ == "__main__":
    try:
        main()
    except (KeyboardInterrupt, BrokenPipeError):
        sys.exit(0)
