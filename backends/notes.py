#!/usr/bin/env python3
"""Les notes : les fichiers Markdown de ~/Documents/Notes (DOT_NOTES pour un autre dossier).

Les mêmes que l'app Notes du téléphone : `A.md` est une page, `A/` ses sous-pages, `.trash`
la corbeille (« titre date tag.md », comme dot-drop). Chaque commande écrit du JSON.

  root                  le dossier
  list                  les pages : [{rel, title, icon, depth}]
  search <texte>        celles qui le contiennent : [{rel, line}]
  create                une page vide, son rel
  rename <rel> <titre>  son nouveau rel (le titre est le nom du fichier)
  trash <rel>           à la corbeille
  trashed               la corbeille : [{file, title, when}]
  restore <file>        de retour, son rel
  forget <file>         effacée pour de bon
  test                  vérifie tout ça sur un dossier jetable
"""
import json, os, re, shutil, subprocess, sys, time
from pathlib import Path

ROOT = Path(os.environ.get("DOT_NOTES") or Path(subprocess.run(
    ["xdg-user-dir", "DOCUMENTS"], capture_output=True, text=True).stdout.strip() or Path.home() / "Documents") / "Notes")
TRASH = ".trash"
STAMP = re.compile(r" \d{4}-\d\d-\d\d \d\d\.\d\d\.\d\d [0-9a-f]{4}$")


def page(rel):
    """Le fichier d'un rel, ou une erreur s'il sort du dossier ou vise un fichier caché."""
    parts = rel.split("/")
    if not rel or any(not p or p.startswith(".") or p in ("..",) for p in parts):
        raise SystemExit(f"bad page: {rel!r}")
    return ROOT.joinpath(*parts).with_suffix(".md") if not rel.endswith(".md") else ROOT.joinpath(*parts)


def icon_of(path):
    head = path.read_text(errors="replace")[:600]
    m = re.match(r"---\n(.*?)\n---\n", head, re.S)
    i = m and re.search(r"^icon:\s*(\S+)\s*$", m.group(1), re.M)
    return i.group(1) if i else ""


def walk(rel="", depth=0):
    d = ROOT / rel if rel else ROOT
    if not d.is_dir():
        return []
    out = []
    for f in sorted(d.iterdir(), key=lambda p: p.stem.lower()):
        if f.name.startswith(".") or f.suffix != ".md" or not f.is_file():
            continue
        r = f"{rel}/{f.stem}" if rel else f.stem
        out.append({"rel": r, "title": f.stem, "icon": icon_of(f), "depth": depth})
        out += walk(r, depth + 1)
    return out


def free(parent, title):
    """Un titre libre à côté des autres : « Untitled », puis « Untitled 2 »…"""
    title = re.sub(r"[/\\\x00-\x1f]", "-", title).strip().lstrip(".").strip()[:120] or "Untitled"
    base, n = title, 1
    while (parent / f"{title}.md").exists() or (parent / title).exists():
        n += 1
        title = f"{base} {n}"
    return title


def rel_of(path):
    return str(path.relative_to(ROOT).with_suffix(""))


def main(cmd, *args):
    if cmd == "root":
        return str(ROOT)
    if cmd == "list":
        return walk()
    if cmd == "search":
        q = args[0].lower()
        hits = []
        for p in walk():
            if q in p["title"].lower():
                hits.append({"rel": p["rel"], "line": ""})
                continue
            for line in page(p["rel"]).read_text(errors="replace").splitlines():
                if q in line.lower():
                    hits.append({"rel": p["rel"], "line": line.strip()[:160]})
                    break
        return hits
    if cmd == "create":
        ROOT.mkdir(parents=True, exist_ok=True)
        f = ROOT / f"{free(ROOT, 'Untitled')}.md"
        f.write_text(f"---\ncreated: {time.strftime('%Y-%m-%d')}\n---\n\n")
        return rel_of(f)
    if cmd == "rename":
        f = page(args[0])
        want = args[1].strip()
        if want == f.stem:
            return args[0]
        to = f.parent / f"{free(f.parent, want)}.md"
        f.rename(to)
        if f.with_suffix("").is_dir():
            f.with_suffix("").rename(to.with_suffix(""))
        return rel_of(to)
    if cmd == "trash":
        f = page(args[0])
        (ROOT / TRASH).mkdir(exist_ok=True)
        to = ROOT / TRASH / f"{f.stem} {time.strftime('%Y-%m-%d %H.%M.%S')} {os.urandom(2).hex()}.md"
        f.rename(to)
        if f.with_suffix("").is_dir():  # ses sous-pages partent avec elle
            f.with_suffix("").rename(to.with_suffix(""))
        return True
    if cmd == "trashed":
        t = ROOT / TRASH
        files = sorted(t.glob("*.md"), key=lambda p: p.stat().st_mtime, reverse=True) if t.is_dir() else []
        return [{"file": f.name, "title": STAMP.sub("", f.stem),
                 "when": int(f.stat().st_mtime * 1000)} for f in files]
    if cmd in ("restore", "forget"):
        f = ROOT / TRASH / args[0]
        if "/" in args[0] or not f.is_file():
            raise SystemExit(f"not in the trash: {args[0]!r}")
        if cmd == "forget":
            f.unlink()
            if f.with_suffix("").is_dir():
                shutil.rmtree(f.with_suffix(""))
            return True
        to = ROOT / f"{free(ROOT, STAMP.sub('', f.stem))}.md"
        f.rename(to)
        if f.with_suffix("").is_dir():
            f.with_suffix("").rename(to.with_suffix(""))
        os.utime(to)
        return rel_of(to)
    raise SystemExit(f"unknown command: {cmd}")


def test():
    import tempfile
    global ROOT
    ROOT = Path(tempfile.mkdtemp())
    a = main("create"); b = main("create")
    assert (a, b) == ("Untitled", "Untitled 2"), (a, b)
    page(a).write_text("---\ncreated: x\nicon: star\n---\n\nHello World\n")
    assert main("list")[0] == {"rel": "Untitled", "title": "Untitled", "icon": "star", "depth": 0}
    assert main("search", "world") == [{"rel": "Untitled", "line": "Hello World"}]
    assert main("rename", a, "Untitled 2") == "Untitled 2 2"  # pris : on n'écrase rien
    c = main("rename", "Untitled 2 2", "a/b")
    assert c == "a-b", c
    (ROOT / "a-b").mkdir(); (ROOT / "a-b" / "kid.md").write_text("x")
    assert [p["rel"] for p in main("list")] == ["a-b", "a-b/kid", "Untitled 2"]
    assert main("rename", "a-b", "Parent") == "Parent" and (ROOT / "Parent" / "kid.md").exists()
    main("trash", "Parent")
    t = main("trashed")
    assert t[0]["title"] == "Parent", t
    assert main("restore", t[0]["file"]) == "Parent"
    assert (ROOT / "Parent" / "kid.md").exists()
    main("trash", "Parent"); main("forget", main("trashed")[0]["file"])
    assert not any((ROOT / TRASH).iterdir())
    main("trash", "Untitled 2"); main("forget", main("trashed")[0]["file"])
    assert main("trashed") == [] and main("list") == []
    for bad in ("../x", ".trash/x", ""):
        try:
            page(bad)
        except SystemExit:
            continue
        raise AssertionError(bad)
    print("ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["test"]:
        test()
    else:
        print(json.dumps(main(*sys.argv[1:])))
