#!/usr/bin/env python3
"""yay, pour la fenêtre Packages (Yay.qml).

  updates        les mises à jour, dépôts et AUR
  installed      ce qui est installé exprès
  search MOTS    dans les dépôts et l'AUR
  removal NOM    ce qui partirait avec ce paquet
  run update | install dépôt/nom | remove nom   le mot de passe arrive sur l'entrée
  follow         reprend le fil de ce qui tourne
  stop           Ctrl+C
  test           vérifie ce fichier sans rien toucher

Ce qui change le système vit dans un processus à part : fermer la fenêtre ou relancer Dot
n'interrompt jamais pacman. Le mot de passe ne touche pas le disque : il passe une fois à sudo,
qui s'en souvient pour ce terminal-là, et yay --sudoloop l'empêche d'oublier."""
import fcntl, glob, json, os, pty, re, signal, shutil, struct, subprocess, sys, termios, threading, time

RUN = os.environ["XDG_RUNTIME_DIR"]
LOCK, LOG = RUN + "/dot-yay.lock", RUN + "/dot-yay.log"
PROMPT = "[dot-sudo-password]"
NAME = re.compile(r"[A-Za-z0-9@_+][A-Za-z0-9@._+-]*")
ENV = {**os.environ, "LC_ALL": "C.UTF-8", "NO_COLOR": "1"}
WRONG, SILENT = 101, 102  # mauvais mot de passe ; sudo refuse autrement


def out(*cmd):
    """(code, sortie). Une commande absente ne casse rien."""
    try:
        p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, stdin=subprocess.DEVNULL, text=True, errors="replace", env=ENV)
        return p.returncode, p.stdout, p.stderr.strip()
    except OSError as e:
        return 127, "", str(e)


def local():
    """Les paquets du PC, lus dans la base de pacman."""
    pkgs = {}
    for path in glob.glob("/var/lib/pacman/local/*/desc"):
        try:
            with open(path, errors="replace") as f:
                d = {k: v.split("\n")[0] for k, v in re.findall(r"%(\w+)%\n(.+)", f.read())}
            pkgs[d["NAME"]] = {"name": d["NAME"], "version": d["VERSION"], "desc": d.get("DESC", ""),
                               "size": int(d.get("SIZE", 0)), "explicit": d.get("REASON", "0") == "0"}
        except (OSError, KeyError):
            pass
    return pkgs


def parse_updates(text):
    return [m.groups() for m in re.finditer(r"^(\S+) (\S+) -> (\S+)", text, re.M)]


def updates():
    here = local()
    aur = []
    t = threading.Thread(target=lambda: aur.append(out("yay", "-Qua", "--color", "never")))
    t.start()
    # checkupdates regarde les dépôts sans root, dans une copie de la base.
    if shutil.which("checkupdates"):
        code, text, err = out("checkupdates", "--nocolor")
        failed = err or "Could not reach the repositories" if code not in (0, 2) else ""
    else:
        _, text, _ = out("pacman", "-Qu")
        failed = ""
    t.join()
    rows = [{"name": n, "old": a, "new": b, "aur": i, "desc": here.get(n, {}).get("desc", "")}
            for i, src in ((False, text), (True, aur[0][1])) for n, a, b in parse_updates(src)]
    return {"rows": sorted(rows, key=lambda r: r["name"]), "error": failed}


def installed():
    foreign = set(out("pacman", "-Qmq")[1].split())
    rows = [{**p, "aur": p["name"] in foreign, "here": True} for p in local().values() if p["explicit"]]
    return {"rows": sorted(rows, key=lambda r: r["name"])}


def parse_search(text, here, query):
    rows = []
    for m in re.finditer(r"^(\S+?)/(\S+) (\S+)(.*)\n\s+(.*)", text, re.M):
        repo, name, version, extra, desc = m.groups()
        votes = re.search(r"\(\+(\d+)", extra)
        rows.append({"repo": repo, "name": name, "version": version, "desc": desc.strip(), "aur": repo == "aur",
                     "here": name in here, "votes": int(votes[1]) if votes else 0})
    q = query.lower()
    # Le nom exact, puis ce qui commence pareil ; les dépôts avant l'AUR ; le plus populaire d'abord.
    rows.sort(key=lambda r: (r["name"] != q, not r["name"].startswith(q), q not in r["name"], r["aur"], -r["votes"], len(r["name"])))
    return rows


def search(query):
    words = [w for w in query.split() if not w.startswith("-")]
    if not words:
        return {"rows": []}
    code, text, err = out("yay", "-Ss", "--color", "never", "--", *words)
    rows = parse_search(text, local(), " ".join(words))[:80]
    return {"rows": rows, "error": err if code and not rows and "unreachable" in err.lower() else ""}


def removal(name):
    code, text, err = out("pacman", "-Rsp", "--print-format", "%n", "--", name)
    if code:
        need = re.findall(r"required by (\S+)", text + err)
        why = f"{need[0]} needs it" if len(need) == 1 else f"{need[0]} and {len(need) - 1} others need it" if need else err.removeprefix("error: ")
        return {"rows": [], "refused": why or "It can't be removed"}
    return {"rows": [n for n in text.split() if n != name]}


# ── Changer le système ───────────────────────────────────────────────────────

def command(what, target=None):
    if target is not None and not all(NAME.fullmatch(p) for p in target.split("/")):
        sys.exit("bad name")
    args = {"update": ["-Syu"], "install": ["-S", target], "remove": ["-Rns", target]}[what]
    return ["yay", *args, "--noconfirm", "--noprogressbar", "--color", "never", "--sudoloop",
            "--answerclean", "None", "--answerdiff", "None", "--answeredit", "None", "--answerupgrade", "None"]


def clean(line):
    """Une ligne de terminal telle qu'on la lit : sans couleurs, ni ce qu'un retour chariot a recouvert."""
    line = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b.", "", line.rstrip("\r"))
    return "".join(c for c in line.rsplit("\r", 1)[-1] if c.isprintable() or c == "\t")


def drive(cmd, password, log):
    """Lance cmd dans un terminal à lui, après sudo. Rend son code."""
    pid, fd = pty.fork()
    if pid == 0:
        for s in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT, signal.SIGPIPE):
            signal.signal(s, signal.SIG_DFL)
        os.chdir(os.path.expanduser("~"))
        os.execvpe("sh", ["sh", "-c", f'sudo -v || exit {SILENT}; exec "$@"', "sh", *cmd], {**ENV, "TERM": "dumb", "SUDO_PROMPT": PROMPT})
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 200, 0, 0))
    signal.signal(signal.SIGUSR1, lambda *_: os.write(fd, b"\x03"))
    buf, wrong = "", False
    while True:
        try:
            data = os.read(fd, 65536)
        except OSError:  # plus personne au bout du terminal
            break
        if not data:
            break
        buf += data.decode(errors="replace")
        if PROMPT in buf:
            buf = buf.replace(PROMPT, "")
            if password is None:  # sudo redemande : il n'a pas voulu du premier
                wrong = True
                os.write(fd, b"\x03")
            else:
                os.write(fd, password.encode() + b"\n")
                password = None
        *lines, buf = buf.split("\n")
        for line in lines:
            line = clean(line)
            if line.strip():
                log.write(line + "\n")
                log.flush()
    code = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
    return WRONG if wrong else code


def hold():
    """Le verrou, ou None si quelque chose tourne déjà."""
    f = open(LOCK, "a+")
    try:
        fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return f
    except BlockingIOError:
        return None


def run(what, target=None):
    cmd = command(what, target)
    password = sys.stdin.readline().rstrip("\n")
    lock = hold()
    if not lock:
        return follow()
    log = open(os.open(LOG, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w")
    if os.fork():
        lock.close()
        return follow()
    os.setsid()
    for s in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT, signal.SIGPIPE):
        signal.signal(s, signal.SIG_IGN)
    null = os.open(os.devnull, os.O_RDWR)
    for n in range(3):
        os.dup2(null, n)
    lock.truncate(0)
    lock.write(str(os.getpid()))
    lock.flush()
    note = lambda **d: (log.write(json.dumps(d) + "\n"), log.flush())
    note(what=what, target=target)
    try:
        code = drive(cmd, password, log)
    except Exception as e:
        log.write(f"error: {e}\n")
        code = 1
    note(done=code)
    if code not in (WRONG, 130):
        name = (target or "").split("/")[-1]
        title = {"update": "System updated", "install": f"{name} installed", "remove": f"{name} removed"}[what]
        subprocess.run(["notify-send", "-a", "Packages", title if code == 0 else "Something went wrong", "" if code == 0 else "Open Packages to see why"], check=False)
    os._exit(0)


def follow():
    """Recopie le journal jusqu'à la fin de ce qui tourne."""
    try:
        f = open(LOG)
    except OSError:
        return
    lock = open(LOCK, "a+")
    while True:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            over = True
            fcntl.flock(lock, fcntl.LOCK_UN)
        except BlockingIOError:
            over = False
        text = f.read()
        sys.stdout.write(text)
        sys.stdout.flush()
        if over:
            return
        time.sleep(0.1)


def stop():
    if hold() is None:
        with open(LOCK) as f:
            os.kill(int(f.read()), signal.SIGUSR1)


def test():
    assert parse_updates("foo 1:1.0-1 -> 1.1-1\nbar 2-1 -> 3-1 [3d2h]\nnoise\n") == [("foo", "1:1.0-1", "1.1-1"), ("bar", "2-1", "3-1")]
    rows = parse_search("aur/foo-git 1-1 (+9 0.1) [3d] \n    Dev foo\nextra/foo 2-1 (1 MiB 2 MiB) (Installed)\n    Foo\n", {"foo": 1}, "foo")
    assert [(r["name"], r["aur"], r["here"], r["votes"]) for r in rows] == [("foo", False, True, 0), ("foo-git", True, False, 9)]
    assert clean("\x1b[1mold\rnew\x1b[0m\r") == "new"
    assert command("install", "extra/foo")[:3] == ["yay", "-S", "extra/foo"]
    for bad in ("-Rdd", "a b", "extra/--x", "", "../x;y"):
        try:
            command("install", bad)
        except SystemExit:
            continue
        raise AssertionError(bad)
    print("ok")


if __name__ == "__main__":
    what, args = sys.argv[1], sys.argv[2:]
    result = {"updates": updates, "installed": installed, "search": search, "removal": removal, "run": run, "follow": lambda: follow() if hold() is None else None, "stop": stop, "test": test}[what](*args)
    if result is not None:
        print(json.dumps(result))
