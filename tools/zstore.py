#!/usr/bin/env python3
r"""zStore from the owner's PC: its keys, and putting a version of an app on its list.

    python tools/zstore.py keys --reserve E:\zstore-reserve.key
        once: makes both keys. The everyday key stays on this PC (in ~/.zarus, or in the folder
        that the environment variable ZARUS_KEYS names), the reserve key
        goes to FILE, on a USB stick that then lies in a drawer. Each gets a password.
        Only their public halves are written into src/store.rs.
    python tools/zstore.py release draw --store C:\dev\zstore
        after an app's version went up: puts its file on GitHub (with `gh`, or tells what to
        do by hand), looks that it is really there, and signs the new list in the zstore folder.
    python tools/zstore.py newkey --reserve E:\zstore-reserve.key --store C:\dev\zstore
        the everyday key was lost or seen by someone: makes a new one, and the list says so.
    python tools/zstore.py check --store C:\dev\zstore
        would Zarus OS take the list as it is?

What zStore says about an app is in tools/zstore/APP.txt, its pictures in tools/zstore/APP/.
Keys never leave these two files: they aren't shown, and nothing here sends them anywhere.
"""

import argparse
import datetime
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.request
import zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EVERYDAY = os.path.join(os.environ.get("ZARUS_KEYS") or os.path.join(os.path.expanduser("~"), ".zarus"), "zstore-everyday.key")
STORE_RS = os.path.join(ROOT, "src", "store.rs")
OWNER = "steven21in"
# The author of the commits in the zstore folder: everyone can read them there.
AUTHOR = (OWNER, f"281144878+{OWNER}@users.noreply.github.com")
RAW = f"https://raw.githubusercontent.com/{OWNER}/zstore/main"
# Each app: its file, and the repository whose Releases hold it.
APPS = {
    "draw": ("apps/bin/draw.exe", "zdraw"),
    "editor": ("apps/bin/editor.exe", "zedit"),
    # Built without H.264 and AAC, whose patents need licences before anyone else gets it:
    # `cargo build --release --no-default-features` in apps/player.
    "media": ("apps/bin/player-store.exe", "zmedia"),
    "daybreak": ("apps/bin/browser.exe", "zdaybreak"),
}
# The folder of its code, where that has another name.
CODE = {"media": "player", "daybreak": "browser"}
FIRST_LINE = "zstore-list 1"


def stop(why):
    sys.exit(why)


def zsign(*args):
    """Run apps/zlist's zsign (it asks for the passwords itself); what it answers."""
    host = re.search(r"host: (\S+)", subprocess.run(["rustc", "-vV"], capture_output=True, text=True, check=True).stdout)[1]
    home = os.path.join(ROOT, "apps", "zlist")
    subprocess.run(["cargo", "build", "-q", "--release", "--features", "sign", "--target", host], cwd=home, check=True)
    exe = os.path.join(home, "target", host, "release", "zsign" + (".exe" if os.name == "nt" else ""))
    r = subprocess.run([exe, *map(str, args)], stdout=subprocess.PIPE, text=True)
    if r.returncode:
        stop(1)
    return r.stdout.strip()


# ---- src/store.rs: the public keys ----

def source():
    with open(STORE_RS, encoding="utf-8") as f:
        return f.read()


def rust_key(public):
    b = bytes.fromhex(public)
    return "[" + ", ".join(f"0x{v:02x}" for v in b) + "]"


def built_in():
    """(reserve, number, everyday) as src/store.rs has them."""
    m = re.search(r"^const KEYS: [^=]*= Some\(\((\[[^\]]*\]), (\d+), (\[[^\]]*\])\)\);", source(), re.M)
    if not m:
        stop("Zarus OS has no zStore keys yet: make them first (zstore.py keys).")
    key = lambda t: "".join(re.findall(r"0x(\w\w)", t))
    return key(m[1]), int(m[2]), key(m[3])


def keys(a):
    if "= None;" not in re.search(r"^const KEYS: .*$", source(), re.M)[0]:
        stop("Zarus OS has its keys already. A new everyday key: zstore.py newkey.")
    for f in (EVERYDAY, a.reserve):
        if os.path.exists(f):
            stop(f"{f} is there already: it is never written over.")
    if os.name == "nt":
        import ctypes
        drive = os.path.splitdrive(os.path.abspath(a.reserve))[0]
        if ctypes.windll.kernel32.GetDriveTypeW(drive + "\\") != 2:  # 2: one that can be taken out
            stop(f"The reserve key belongs on a USB stick, and {drive} isn't one.")
    in_repository(EVERYDAY, a.reserve)
    os.makedirs(os.path.dirname(EVERYDAY), exist_ok=True)
    print("The everyday key: you type its password for every release.")
    everyday = zsign("new", EVERYDAY)
    print("The reserve key: another password. Write it down and keep it with the stick.")
    reserve = zsign("new", a.reserve)
    t = re.sub(r"^(const KEYS: [^=]*= )None;", lambda m: f"{m[1]}Some(({rust_key(reserve)}, 1, {rust_key(everyday)}));", source(), count=1, flags=re.M)
    with open(STORE_RS, "w", encoding="utf-8", newline="\n") as f:
        f.write(t)
    print(f"Done. {EVERYDAY} stays here, {a.reserve} goes into the drawer.\nsrc/store.rs has their public halves: commit that change.")


def interface_of(exe):
    """What the program was built with (apps/lzapp puts it into its file; before that it was 1)."""
    pe = int.from_bytes(exe[0x3C:0x40], "little")
    first = pe + 24 + int.from_bytes(exe[pe + 20:pe + 22], "little")
    for h in range(first, first + 40 * int.from_bytes(exe[pe + 6:pe + 8], "little"), 40):
        if exe[h:h + 8] == b".lzapp\0\0":
            at = int.from_bytes(exe[h + 20:h + 24], "little")
            if exe[at:at + 8] == b"LZAPP\0\0\0":
                return int.from_bytes(exe[at + 8:at + 12], "little")
    return 1


def in_repository(*files):
    """A key must not lie where it could be committed."""
    for f in files:
        d = os.path.dirname(os.path.abspath(f))
        while True:
            if os.path.exists(os.path.join(d, ".git")):
                stop(f"{f} would lie in a repository ({d}). Choose another place" + (" (ZARUS_KEYS names the folder)." if f == EVERYDAY else "."))
            if os.path.dirname(d) == d:
                break
            d = os.path.dirname(d)


# ---- the list ----

def read_list(store):
    """The list there is: its key line ("": none), its number, and each app's lines."""
    try:
        with open(os.path.join(store, "list.txt"), encoding="utf-8") as f:
            head, body = f.read().split("\n--\n", 1)
    except FileNotFoundError:
        return "", 0, {}
    key = next((ln for ln in head.splitlines() if ln.startswith("key ")), "")
    number, apps, now = 0, {}, None
    for ln in body.splitlines():
        if ln.startswith("app "):
            now = apps.setdefault(ln[4:], [])
        elif now is not None:
            now.append(ln)
        elif ln.startswith("number "):
            number = int(ln[7:])
    return key, number, apps


def write_list(store, key, number, apps):
    body = f"number {number}\ndate {datetime.date.today()}\n" + "".join(f"app {a}\n" + "".join(ln + "\n" for ln in lines) for a, lines in apps.items())
    with tempfile.NamedTemporaryFile("w", encoding="utf-8", newline="\n", delete=False) as f:
        f.write(body)
    try:
        sig = zsign("sign", EVERYDAY, f.name)
    finally:
        os.remove(f.name)
    to = os.path.join(store, "list.txt")
    with open(to + ".new", "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join([FIRST_LINE, *([key] if key else []), f"sig {sig}", "--"]) + "\n" + body)
    reserve, n, everyday = built_in()
    # (Git on Windows must leave the line ends alone: they are signed.)
    with open(os.path.join(store, ".gitattributes"), "w", newline="\n") as f:
        f.write("* -text\n")
    # Read as the system reads it before it takes the old one's place.
    print("Checked: " + zsign("check", to + ".new", reserve, n, everyday))
    os.replace(to + ".new", to)


def fetch(path):
    """Its size and SHA-256."""
    h, n = hashlib.sha256(), 0
    with open(path, "rb") as f:
        while d := f.read(1 << 20):
            h.update(d)
            n += len(d)
    return n, h.hexdigest()


def version(app):
    with open(os.path.join(ROOT, "apps", CODE.get(app, app), "Cargo.toml"), encoding="utf-8") as f:
        return re.search(r'^version = "([\d.]+)"', f.read(), re.M)[1]


# ---- a large app: many files in one pack (apps/zlist) ----

def files_of(app, missing=False):
    """[(its name in the app's folder, the file here)] of a large app, the program first. []: it
    is a program alone. `missing`: leave out what isn't here (for tests)."""
    if app != "daybreak":
        return []
    sys.path.insert(0, os.path.join(ROOT, "tools"))
    import zarus
    files = [("BROWSER.EXE", os.path.join(ROOT, *APPS[app][0].split("/")))]
    files += [(name, os.path.join(ROOT, *f.split("/"))) for name, f in zarus.SYSFILES if name.startswith("ENGINE/")]
    try:
        with open(os.path.join(zarus.ENGINE_DIR, "BIGFILES.TXT")) as f:
            big = [ln.split(" ") for ln in f.read().splitlines() if ln]
    except OSError:
        stop("The browser's engine isn't here: python tools/zarus.py engine")
    files += [(name, os.path.join(zarus.ENGINE_DIR, *name.split("/")[1:])) for name, _, _ in big]
    if missing:
        files = [f for f in files if os.path.exists(f[1])]
    if gone := [f for _, f in files if not os.path.exists(f)]:
        stop("Missing: " + ", ".join(gone) + " (python tools/zarus.py engine, and feeds for the ad lists)")
    for name, size, sha in big:
        if fetch(dict(files)[name]) != (int(size), sha):
            stop(f"{name} isn't what `zarus.py engine` fetched: fetch it again.")
    # (One built here may play H.264 and AAC, which need licences to be given out.)
    if not missing and fetch(dict(files)["ENGINE/libcef.dll"])[1] != zarus.CEF_DLL_SHA:
        stop("target/engine/libcef.dll isn't the one of the official package: python tools/zarus.py engine")
    return files


def make_pack(files, out):
    """Write `files` into the pack `out`, each packed by itself; the list's lines for them."""
    lines = []
    with open(out, "wb") as o:
        for name, path in files:
            z, at = zlib.compressobj(9), o.tell()
            with open(path, "rb") as f:
                while d := f.read(1 << 20):
                    o.write(z.compress(d))
            o.write(z.flush())
            size, sha = fetch(path)
            lines.append(f"part {name} {size} {sha} {o.tell() - at}")
    return lines


def lines_of(app, store):
    """What the list says of `app`; its pictures are copied to the zstore folder."""
    with open(os.path.join(ROOT, "tools", "zstore", app + ".txt"), encoding="utf-8") as f:
        lines = [ln for ln in f.read().splitlines() if ln]
    pictures = os.path.join(ROOT, "tools", "zstore", app)
    for name in sorted(os.listdir(pictures)) if os.path.isdir(pictures) else []:
        size, sha = fetch(os.path.join(pictures, name))
        # (With a part of its hash in the name: a list never points at a picture that changed.)
        base, ext = os.path.splitext(name)
        there = f"pictures/{app}/{base}-{sha[:8]}{ext}"
        os.makedirs(os.path.join(store, "pictures", app), exist_ok=True)
        shutil.copyfile(os.path.join(pictures, name), os.path.join(store, there))
        lines.append(f"shot {RAW}/{there} {size} {sha}")
    return lines


def release(a):
    if a.app not in APPS:
        stop("Apps in zStore: " + ", ".join(APPS))
    file, repo = APPS[a.app]
    v = version(a.app)
    key, number, apps = read_list(a.store)
    said = lines_of(a.app, a.store)
    title = next(ln[5:] for ln in said if ln.startswith("name "))
    was = next((ln[8:] for ln in apps.get(a.app, []) if ln.startswith("version ")), None)
    if was and [int(n) for n in was.split(".")] >= [int(n) for n in v.split(".")]:
        stop(f"The list has {a.app} {was}: raise the version in apps/{CODE.get(a.app, a.app)}/Cargo.toml, build it, and merge that first.")
    with open(os.path.join(ROOT, *file.split("/")), "rb") as f:
        if a.app == "media" and re.search(rb"h264|codec.aac", f.read()):
            stop(f"{file} has the decoders for H.264 and AAC in it. Build it with --no-default-features.")
    files = files_of(a.app)
    name = f"{a.app}-{v}" + (".pack" if files else ".exe")
    url = f"https://github.com/{OWNER}/{repo}/releases/download/v{v}/{name}"
    with tempfile.TemporaryDirectory() as d:
        out = os.path.join(d, name)
        if files:
            print(f"Packing {len(files)} files...")
            parts = make_pack(files, out)
        else:
            parts = []
            shutil.copyfile(os.path.join(ROOT, *file.split("/")), out)
        size, sha = fetch(out)
        if shutil.which("gh"):
            r = subprocess.run(["gh", "release", "create", f"v{v}", out, "--repo", f"{OWNER}/{repo}", "--title", f"{title} {v}", "--notes", f"For Zarus OS, where zStore installs it. It doesn't run on Windows.\n\nSHA-256: {sha}"])
            if r.returncode:
                print("(GitHub didn't take it. If this version is there already, that is fine.)")
        else:
            keep = os.path.join(ROOT, "dist", name)
            os.makedirs(os.path.dirname(keep), exist_ok=True)
            shutil.copyfile(out, keep)
            print(f"Open https://github.com/{OWNER}/{repo}/releases/new?tag=v{v} , attach\n  {keep}\nand press Publish release.")
            input("Then press Enter here. ")
        there = os.path.join(d, "there")
        try:
            with urllib.request.urlopen(url, timeout=60) as r, open(there, "wb") as f:
                shutil.copyfileobj(r, f)
        except OSError as e:
            stop(f"{url} can't be fetched ({e}). Is {repo} public, and the file attached?")
        if fetch(there) != (size, sha):
            stop(f"What is at {url} is another file than the one made here. Nothing was signed.")
    with open(os.path.join(ROOT, *file.split("/")), "rb") as f:
        interface = interface_of(f.read())
    apps[a.app] = said + [f"version {v}", f"{'pack' if files else 'file'} {url} {size} {sha}", *parts, f"interface {interface}"]
    write_list(a.store, key, number + 1, apps)
    print(f"{a.app} {v} is on the list. Commit and push {a.store}: from then on zStore offers it.")


def newkey(a):
    reserve, n, _ = built_in()
    old, number, apps = read_list(a.store)
    n = max(n, int(old.split()[1]) if old else 0) + 1
    if zsign("public", a.reserve) != reserve:
        stop(f"{a.reserve} isn't the reserve key Zarus OS knows.")
    if os.path.exists(EVERYDAY):
        os.replace(EVERYDAY, EVERYDAY + f".old{n - 1}")
    print("The new everyday key:")
    public = zsign("new", EVERYDAY)
    key = f"key {n} {public} {zsign('name', a.reserve, n, public)}"
    write_list(a.store, key, number + 1, apps)
    print(f"The list names everyday key {n}. Commit and push {a.store}: systems that see it stop trusting the old key.")


def check(a):
    reserve, n, everyday = built_in()
    print(zsign("check", os.path.join(a.store, "list.txt"), reserve, n, everyday))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="what", required=True)
    for name, f, wants in [("keys", keys, ("reserve",)), ("release", release, ("app", "store")), ("newkey", newkey, ("reserve", "store")), ("check", check, ("store",))]:
        p = sub.add_parser(name)
        p.set_defaults(f=f)
        for w in wants:
            p.add_argument(w if w == "app" else "--" + w, **({} if w == "app" else {"required": True}))
    a = ap.parse_args()
    if getattr(a, "store", None) and not os.path.isdir(os.path.join(a.store, ".git")):
        stop(f"{a.store} isn't a copy of the zstore repository (git clone https://github.com/{OWNER}/zstore).")
    if getattr(a, "store", None):
        for k, v in zip(("user.name", "user.email"), AUTHOR):
            subprocess.run(["git", "-C", a.store, "config", k, v], check=True)
    a.f(a)


if __name__ == "__main__":
    main()
