#!/usr/bin/env python3
"""Les fichiers, pour Files.qml. Chaque commande écrit du JSON.

  places                      les dossiers de la barre latérale
  list <dossier> [hidden]     son contenu : [{name, path, dir, size, mtime, icon, image}]
  search <texte> <où> [hidden]  fd, sous <où> (/ pour tout le disque)
  trash <chemin>…             à la corbeille (gio trash)
  rename <chemin> <nom>       le nouveau chemin
  mkdir <dossier>             un « New folder » libre, son chemin
  paste copy|move <dest> <chemin>…  copiés ou déplacés, sans rien écraser
  extract <archive>…          chacune à côté d'elle, sans rien écraser
  test                        vérifie tout ça dans un dossier jetable
"""
import json, mimetypes, os, shutil, subprocess, sys
from pathlib import Path

HOME = Path.home()
# Un symbole Material par genre de fichier : le bureau est en noir et blanc.
KINDS = [
    ({"image"}, set(), "image"), ({"video"}, set(), "movie"), ({"audio"}, set(), "music_note"),
    (set(), {".pdf"}, "picture_as_pdf"),
    (set(), {".zip", ".tar", ".gz", ".xz", ".zst", ".7z", ".rar", ".bz2", ".tgz"}, "folder_zip"),
    (set(), {".py", ".js", ".ts", ".tsx", ".jsx", ".rs", ".go", ".c", ".h", ".cpp", ".java", ".kt", ".qml", ".lua",
             ".json", ".toml", ".yaml", ".yml", ".html", ".css", ".xml", ".sql", ".svelte", ".vue"}, "code"),
    (set(), {".sh", ".fish", ".bash", ".zsh"}, "terminal"),
    (set(), {".md", ".txt", ".log", ".err", ".csv", ".org", ".rst"}, "description"),
    (set(), {".apk", ".AppImage", ".deb", ".rpm", ".exe", ".msi"}, "deployed_code"),
    (set(), {".iso", ".img"}, "album"),
    (set(), {".doc", ".docx", ".odt", ".rtf"}, "article"),
    (set(), {".xls", ".xlsx", ".ods"}, "table_chart"),
    (set(), {".ppt", ".pptx", ".odp", ".key"}, "slideshow"),
    (set(), {".ttf", ".otf", ".woff", ".woff2"}, "font_download"),
]
FOLDERS = {"Desktop": "desktop_windows", "Documents": "folder_open", "Downloads": "download", "Pictures": "photo_library",
           "Videos": "video_library", "Music": "library_music", "Public": "share", "Templates": "draft", "dev": "code",
           "Projects": "code", "dotfiles": "settings"}
THUMBS = {".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp", ".svg"}


def entry(p, st=None):
    try:
        st = st or p.stat()
        is_dir = p.is_dir()
    except OSError:
        return None
    ext = p.suffix.lower()
    if is_dir:
        icon = FOLDERS.get(p.name, "folder") if p.parent == HOME else "folder"
    else:
        major = (mimetypes.guess_type(p.name)[0] or "").split("/")[0]
        icon = next((i for majors, exts, i in KINDS if major in majors or ext in exts or p.suffix in exts), "draft")
    return {"name": p.name, "path": str(p), "dir": is_dir, "size": 0 if is_dir else st.st_size,
            "mtime": int(st.st_mtime * 1000), "icon": icon, "image": not is_dir and ext in THUMBS}


def ordered(items):
    return sorted((i for i in items if i), key=lambda e: (not e["dir"], e["name"].lower()))


def free(dest, name):
    """Un nom libre dans dest : « a.txt », puis « a (2).txt »…"""
    p, n = dest / name, 1
    stem, ext = (name, "") if (dest / name).is_dir() else (Path(name).stem, Path(name).suffix)
    while p.exists() or p.is_symlink():
        n += 1
        p = dest / f"{stem} ({n}){ext}"
    return p


# Un fichier compressé seul (a.txt.gz) n'est pas une archive : bsdtar n'en veut pas.
SINGLE = {".gz": "gzip", ".bz2": "bzip2", ".xz": "xz", ".zst": "zstd"}


def extract(src):
    """Le chemin de ce qui est sorti : l'unique élément de l'archive, sinon un dossier à son nom."""
    import tempfile
    stem, ext = src.stem, src.suffix.lower()
    if stem.lower().endswith(".tar"):
        stem, ext = stem[:-4], ".tar"
    # À part, puis déplacé d'un coup : pas de dossier à moitié plein si ça rate.
    tmp = Path(tempfile.mkdtemp(prefix=".extract-", dir=src.parent))
    # Sans terminal ni entrée : une archive à mot de passe échoue au lieu d'attendre.
    opts = {"stdin": subprocess.DEVNULL, "stderr": subprocess.PIPE, "start_new_session": True,
            "env": {**os.environ, "LC_ALL": "C.UTF-8"}}
    try:
        if ext in SINGLE:
            with open(tmp / stem, "wb") as f:
                r = subprocess.run([SINGLE[ext], "-dc", "--", str(src)], stdout=f, **opts)
        else:
            r = subprocess.run(["bsdtar", "-xf", str(src), "-C", str(tmp)], stdout=subprocess.DEVNULL, **opts)
        if r.returncode:
            msg = r.stderr.decode(errors="replace").strip()
            if "passphrase" in msg.lower() or "encrypt" in msg.lower():
                raise OSError("it needs a password")
            lines = [x for x in msg.splitlines() if "Error exit delayed" not in x]
            raise OSError(lines[-1].removeprefix("bsdtar: ") if lines else "unreadable archive")
        inside = list(tmp.iterdir())
        if not inside:
            raise OSError("it is empty")
        one = inside[0] if len(inside) == 1 else None
        if one:
            to = free(src.parent, one.name)
            if one.is_dir() and not one.is_symlink():
                one.chmod(one.stat().st_mode | 0o700)  # en lecture seule, il ne se déplacerait pas
            one.rename(to)
        else:
            to = free(src.parent, stem)
            tmp.rename(to)
            to.chmod(0o755)  # mkdtemp le ferme aux autres
        return to
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def user_dirs():
    out = {}
    try:
        for line in (HOME / ".config/user-dirs.dirs").read_text().splitlines():
            if line.startswith("XDG_") and "=" in line:
                k, v = line.split("=", 1)
                out[k] = Path(v.strip('"').replace("$HOME", str(HOME)))
    except OSError:
        pass
    return out


def main(cmd, *a):
    if cmd == "places":
        dirs = user_dirs()
        seen, out = set(), [{"name": "Home", "path": str(HOME), "icon": "home"}]
        for key, icon in [("DESKTOP", "desktop_windows"), ("DOCUMENTS", "folder_open"), ("DOWNLOAD", "download"),
                          ("PICTURES", "photo_library"), ("VIDEOS", "video_library"), ("MUSIC", "library_music")]:
            p = dirs.get(f"XDG_{key}_DIR")
            if p and p.is_dir() and p != HOME:
                out.append({"name": p.name, "path": str(p), "icon": icon})
        for f in (HOME / ".config/gtk-3.0/bookmarks",):  # les signets de Thunar et de GTK
            try:
                for line in f.read_text().splitlines():
                    uri, _, label = line.partition(" ")
                    if uri.startswith("file://"):
                        from urllib.parse import unquote
                        p = Path(unquote(uri[7:]))
                        if p.is_dir():
                            out.append({"name": label or p.name, "path": str(p), "icon": "bookmark"})
            except OSError:
                pass
        out.append({"name": "File system", "path": "/", "icon": "hard_drive"})
        return [p for p in out if not (p["path"] in seen or seen.add(p["path"]))]
    if cmd == "list":
        d, hidden = Path(a[0]), len(a) > 1 and a[1] == "1"
        try:
            items = [entry(Path(e.path)) for e in os.scandir(d) if hidden or not e.name.startswith(".")]
        except OSError as e:
            return {"error": e.strerror, "items": []}
        return {"error": "", "items": ordered(items)}
    if cmd == "search":
        q, root, hidden = a[0], a[1], len(a) > 2 and a[2] == "1"
        args = ["fd", "-i", "-F", "--absolute-path", "--max-results", "400", "--one-file-system"]
        if hidden:
            args.append("-H")
        if root == "/":  # tout le disque : les dossiers montés à part (/home) aussi
            args += ["--exclude", "/proc", "--exclude", "/sys"]
        found = subprocess.run(args + ["--", q, root], capture_output=True, text=True).stdout.splitlines()
        if root == "/" and not any(f.startswith(str(HOME)) for f in found):
            found += subprocess.run(args + ["--", q, str(HOME)], capture_output=True, text=True).stdout.splitlines()
        items = [entry(Path(f.rstrip("/"))) for f in dict.fromkeys(found)]
        # Les noms qui commencent par la recherche d'abord, puis les moins profonds.
        ql = q.lower()
        # Les fichiers de l'utilisateur avant ceux du système.
        return sorted((i for i in items if i), key=lambda e: (not e["path"].startswith(str(HOME) + "/"), not e["name"].lower().startswith(ql),
                                                              e["path"].count("/"), e["name"].lower()))
    if cmd == "trash":
        r = subprocess.run(["gio", "trash", "--", *a], capture_output=True, text=True)
        return {"error": r.stderr.strip()}
    if cmd == "rename":
        p, name = Path(a[0]), a[1].strip()
        if not name or "/" in name or name in (".", ".."):
            return {"error": "Not a valid name", "path": str(p)}
        to = p.with_name(name)
        if to.exists() and to != p:
            return {"error": f"{name} already exists", "path": str(p)}
        p.rename(to)
        return {"error": "", "path": str(to)}
    if cmd == "mkdir":
        p = free(Path(a[0]), "New folder")
        p.mkdir()
        return str(p)
    if cmd == "paste":
        mode, dest, out = a[0], Path(a[1]), []
        for src in map(Path, a[2:]):
            if mode == "move" and src.parent == dest:
                continue
            if src.is_dir() and dest.resolve().is_relative_to(src.resolve()):
                return {"error": f"Can't put {src.name} inside itself", "paths": out}
            to = free(dest, src.name)
            if mode == "move":
                shutil.move(str(src), str(to))
            elif src.is_dir() and not src.is_symlink():
                shutil.copytree(src, to, symlinks=True)
            else:
                shutil.copy2(src, to, follow_symlinks=False)
            out.append(str(to))
        return {"error": "", "paths": out}
    if cmd == "extract":
        out, errors = [], []
        for src in map(Path, a):
            try:
                out.append(str(extract(src)))
            except OSError as e:
                errors.append(f"{src.name}: {e.strerror or e}")
        return {"error": " · ".join(errors), "paths": out}
    raise SystemExit(f"unknown command: {cmd}")


def test():
    import tempfile
    t = Path(tempfile.mkdtemp())
    (t / "b.txt").write_text("x"); (t / "A").mkdir(); (t / ".h").write_text("")
    names = [e["name"] for e in main("list", str(t))["items"]]
    assert names == ["A", "b.txt"], names
    assert len(main("list", str(t), "1")["items"]) == 3
    assert main("list", str(t / "nope"))["error"]
    assert main("mkdir", str(t)).endswith("New folder") and main("mkdir", str(t)).endswith("New folder (2)")
    assert main("rename", str(t / "b.txt"), "c.txt")["path"] == str(t / "c.txt")
    assert main("rename", str(t / "c.txt"), "A")["error"]
    assert main("paste", "copy", str(t), str(t / "c.txt"))["paths"] == [str(t / "c (2).txt")]
    assert main("paste", "move", str(t / "A"), str(t / "c (2).txt"))["paths"] == [str(t / "A" / "c (2).txt")]
    assert main("paste", "copy", str(t / "A"), str(t / "A"))["error"]  # pas dans lui-même
    assert [e["name"] for e in main("search", "c (2)", str(t))] == ["c (2).txt"]
    assert main("search", "zzzz-nothing-zzzz", str(t)) == []
    e = entry(t / "c.txt")
    assert (e["icon"], e["image"], e["dir"]) == ("description", False, False), e
    z = t / "z"
    z.mkdir()
    (z / "é.txt").write_text("1"); (z / "two.txt").write_text("2")
    subprocess.run(["bsdtar", "-caf", str(t / "many.zip"), "-C", str(z), "é.txt", "two.txt"], check=True)
    subprocess.run(["bsdtar", "-caf", str(t / "one.tar.gz"), "-C", str(t), "z"], check=True)
    subprocess.run(["bsdtar", "-caf", str(t / "lock.zip"), "--options", "zip:encryption", "--passphrase", "p", "-C", str(z), "two.txt"], check=True)
    subprocess.run(["gzip", "-k", str(t / "c.txt")], check=True)
    (t / "bad.zip").write_text("nope")
    r = main("extract", str(t / "many.zip"), str(t / "one.tar.gz"), str(t / "c.txt.gz"))
    assert r == {"error": "", "paths": [str(t / "many"), str(t / "z (2)"), str(t / "c (2).txt")]}, r
    assert sorted(os.listdir(t / "many")) == ["two.txt", "é.txt"] and (t / "c (2).txt").read_text() == "x"
    assert main("extract", str(t / "many.zip"))["paths"] == [str(t / "many (2)")]
    r = main("extract", str(t / "bad.zip"), str(t / "lock.zip"))
    assert "bad.zip" in r["error"] and "password" in r["error"] and r["paths"] == [], r
    assert not [n for n in os.listdir(t) if n.startswith(".extract-")]
    shutil.rmtree(t)
    print("ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["test"]:
        test()
    else:
        print(json.dumps(main(*sys.argv[1:])))
