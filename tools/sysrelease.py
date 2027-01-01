#!/usr/bin/env python3
r"""A new version of Zarus OS for everybody, from the owner's PC: its files, and the signed list
that every installed system looks at once a day (src/sysupdate.rs).

    python tools/sysrelease.py --reserve E:\zstore-reserve.key --store C:\dev\zstore

        once a version is good: builds it, puts its files on GitHub (with `gh`, or tells what to
        do by hand), looks that they are really there, and signs the new list in the zstore
        folder with the reserve key. Plug in the stick with that key first. Once the zstore
        folder's change is on GitHub, the version is offered.

        Only from a clone of the public repository, at the newest commit of its main and with
        nothing changed: what people get is what they can read.

    python tools/sysrelease.py --again --reserve ... --store ...
        after the files are on GitHub, if something went wrong later: takes the ones already
        made. (A published release can't be changed: files made anew would need a new version.)

    python tools/sysrelease.py --files
        only the files, to look at them. Nothing is signed or sent.

The files, in target/release-VERSION/:
    zarus-os-VERSION.zip   the .iso to write to a USB stick (tools/mkimage.py)
    zarus-os-VERSION.pack  the same files one after the other, for systems that update

The version is the one at the top of WHATSNEW.txt, and so is what people read about it.
The block lists, Face ID's networks and the browser's engine (where the browser is in the
repository) have to be here; --download fetches them.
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

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import mkimage  # noqa: E402
import zstore  # noqa: E402
from zstore import stop, zsign  # noqa: E402

REPO = f"{zstore.OWNER}/ZarusOS"
FIRST_LINE = "zarus-system 1"
KERNEL = "EFI/BOOT/BOOTX64.EFI"


def whats_new():
    """(version, its lines "new ...", "better ...", "fixed ...") from the top of WHATSNEW.txt."""
    version, lines = None, []
    with open(os.path.join(ROOT, "WHATSNEW.txt"), encoding="utf-8") as f:
        for ln in f:
            kind, _, rest = ln.strip().partition(" ")
            if kind in ("new", "better", "fixed"):
                lines.append(f"{kind} {rest.strip()}")
            elif re.match(r"\d", ln):
                if version:
                    break
                version = kind
    return version, lines


def number_of(version):
    n = [int(p) for p in version.split(".")]
    return n + [0] * (4 - len(n))


def make_pack(files, out):
    """All files one after the other: the kernel, then the rest by size (what is big
    changes least often and comes last). Returns their lines for the list."""
    lines = []
    # (The protection lists come every day by themselves: newer ones would be overwritten.)
    lists = {"ZARUS/" + n for n in mkimage.lists()}
    with open(out, "wb") as f:
        for name in sorted(files.keys() - lists, key=lambda n: (n != KERNEL, len(files[n]), n)):
            d = files[name]
            if d:  # (an empty file can't be sent, and nothing needs one)
                f.write(d)
                lines.append(f"file {'KERNEL' if name == KERNEL else name.removeprefix('ZARUS/')} {len(d)} {hashlib.sha256(d).hexdigest()}")
    return lines


def make_body(number, version, news, url, size, lines):
    return "\n".join([f"number {number}", f"version {version}", f"date {datetime.date.today()}", *news, f"pack {url} {size}", *lines]) + "\n"


def before(store):
    """The number and version on the list there is."""
    try:
        with open(os.path.join(store, "system.txt"), encoding="utf-8") as f:
            t = f.read()
    except FileNotFoundError:
        return 0, None
    return int(re.search(r"^number (\d+)$", t, re.M)[1]), re.search(r"^version (\S+)$", t, re.M)[1]


def sha256_of(f):
    h, n = hashlib.sha256(), 0
    while d := f.read(1 << 20):
        h.update(d)
        n += len(d)
    return n, h.hexdigest()


def git(*args):
    r = subprocess.run(["git", "-C", ROOT, *args], capture_output=True, text=True)
    return r.stdout.strip() if r.returncode == 0 else ""


def public_commit():
    """The commit this is, if everybody can read it: the newest of the public main, unchanged."""
    clone = f"git clone https://github.com/{REPO}"
    if not re.search(rf"[/:]{REPO}(\.git)?/?$", git("remote", "get-url", "origin"), re.I):
        stop(f"A version for everybody is made from the public code: {clone}, and run this there. (--files works anywhere.)")
    if git("status", "--porcelain", "--untracked-files=normal"):
        stop("Something in this folder isn't as in the repository (git status). A version is made from exactly what is there.")
    here, there = git("rev-parse", "HEAD"), git("ls-remote", "origin", "refs/heads/main").partition("\t")[0]
    if not there or here != there:
        stop(f"This isn't the newest commit of {REPO}'s main, or GitHub can't be reached: git pull first.")
    return here


def upload(version, files, commit):
    url = f"https://github.com/{REPO}/releases"
    if shutil.which("gh"):
        r = subprocess.run(["gh", "release", "create", f"v{version}", *files, "--repo", REPO, "--target", commit, "--title", f"Zarus OS {version}", "--notes", "To try it, download the .zip, unpack it and write the .iso in it to a USB stick. INSTALL.md says how. To run Windows programs, get \"Windows programs\" in zStore afterwards."])
        if r.returncode:
            print("(GitHub didn't take it. If this version is there already, that is fine.)")
    else:
        print(f"Open {url}/new?tag=v{version}&target={commit} , attach\n" + "".join(f"  {f}\n" for f in files)
              + "and press Publish release once all are there: nothing can be added or changed after that.")
        input("Then press Enter here. ")
    for f in files:
        at = f"{url}/download/v{version}/{os.path.basename(f)}"
        print(f"Looking at {at} ...")
        with open(f, "rb") as ours:
            want = sha256_of(ours)
        try:
            with urllib.request.urlopen(at, timeout=60) as r:
                there = sha256_of(r)
        except OSError as e:
            stop(f"It can't be fetched ({e}). Is {REPO} public, and the file attached?")
        if there != want:
            stop("What is there is another file. Nothing was signed.")


def sign(body, key, reserve, store):
    """Write the signed list to the zstore folder, once it reads as a system would read it."""
    with tempfile.NamedTemporaryFile("w", encoding="utf-8", newline="\n", delete=False) as f:
        f.write(body)
    try:
        sig = zsign("system", key, f.name)
    finally:
        os.remove(f.name)
    to = os.path.join(store, "system.txt")
    with open(to + ".new", "w", encoding="utf-8", newline="\n") as f:
        f.write(f"{FIRST_LINE}\nsig {sig}\n--\n{body}")
    # (Git on Windows must leave the line ends alone: they are signed.)
    with open(os.path.join(store, ".gitattributes"), "w", newline="\n") as f:
        f.write("* -text\n")
    print("Checked: " + zsign("checksystem", to + ".new", reserve))
    os.replace(to + ".new", to)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--reserve", help="the reserve key's file, on its USB stick")
    ap.add_argument("--store", help="the folder of the zstore repository")
    ap.add_argument("--files", action="store_true", help="only make the files")
    ap.add_argument("--download", action="store_true", help="fetch the lists, the networks and the engine first")
    ap.add_argument("--no-build", action="store_true", help="use the kernel already in target/image/")
    ap.add_argument("--again", action="store_true", help="use the files already in target/release-VERSION/")
    a = ap.parse_args()
    version, news = whats_new()
    if not a.files:
        # Everything that can be wrong is looked at before the long part.
        if not a.reserve or not a.store:
            ap.error("--reserve and --store are needed (or --files)")
        commit = public_commit()
        if not os.path.isdir(os.path.join(a.store, ".git")):
            stop(f"{a.store} isn't a copy of the zstore repository (git clone https://github.com/{zstore.OWNER}/zstore).")
        # (Everyone can read who made a commit there: never the PC's usual address.)
        for k, v in zip(("user.name", "user.email"), zstore.AUTHOR):
            subprocess.run(["git", "-C", a.store, "config", k, v], check=True)
        reserve = zstore.built_in()[0]
        if not os.path.exists(a.reserve):
            stop(f"{a.reserve} isn't there. Is the stick with the reserve key plugged in?")
        if zsign("public", a.reserve) != reserve:
            stop(f"{a.reserve} isn't the reserve key Zarus OS knows.")
        number, was = before(a.store)
        if was and number_of(was) >= number_of(version):
            stop(f"The list has {was} already: begin a new version at the top of WHATSNEW.txt first.")
    if a.download and not a.again:
        mkimage.download()
    if not a.no_build and not a.again:
        mkimage.build()
    files = mkimage.contents()
    mkimage.look_for_leaks(files)
    lacks = []
    if mkimage.has_browser() and not any("libcef" in n.lower() for n in files):
        lacks.append("the browser's engine")
    if "ZARUS/MODELS/FACEREC.BIN" not in files:
        lacks.append("Face ID's networks")
    if any("ZARUS/" + n not in files for n in mkimage.lists()):
        lacks.append("the protection lists")
    if lacks:
        print(f"Without {' and '.join(lacks)}: fine to look at, but not to release.")
        if not a.files:
            stop("Fetch them with --download.")
    folder = os.path.join(ROOT, "target", f"release-{version}")
    os.makedirs(folder, exist_ok=True)
    zipped = os.path.join(folder, f"zarus-os-{version}.zip")
    iso, pack = (os.path.join(folder, f"zarus-os-{version}.{e}") for e in ("iso", "pack"))
    if not a.again:
        mkimage.make(iso, files)
        zipped = mkimage.pack(iso)
    elif not os.path.exists(zipped):
        stop(f"{zipped} isn't there: run without --again.")
    lines = make_pack(files, pack)
    files = [zipped, pack]
    for f in files:
        print(f"{f}: {os.path.getsize(f) / 1e6:.0f} MB")
    if a.files:
        return
    upload(version, files, commit)
    url = f"https://github.com/{REPO}/releases/download/v{version}/{os.path.basename(pack)}"
    sign(make_body(number + 1, version, news, url, os.path.getsize(pack), lines), a.reserve, reserve, a.store)
    print(f"Zarus OS {version} is on the list in {a.store}. Once that change is on GitHub's main (by a pull request, if main takes nothing else), it is offered.")


if __name__ == "__main__":
    main()
