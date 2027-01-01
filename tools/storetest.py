#!/usr/bin/env python3
r"""zStore's test (src/store.rs, apps/zlist): lists and apps that are good, and those that
must be refused; the plug pulled while an app is installed; its window; a program that attacks
its files. With keys made for this run only, which the emulator hands to the system (src/fwcfg.rs).

    python3 tools/storetest.py [--no-build] [CASE...]     (Linux only)

The case `github` runs only when it is named: it installs from the public list, over the internet.
Needs what tools/updatetest.py needs. Logs: target/storetest/CASE/.
"""

import hashlib
import http.server
import os
import re
import subprocess
import sys
import tempfile
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import zarus  # noqa: E402
import uitest  # noqa: E402
import updatetest  # noqa: E402
import zstore  # noqa: E402

updatetest.OUT = OUT = os.path.join(ROOT, "target", "storetest")
ZLIST = os.path.join(ROOT, "apps", "zlist")
ZSIGN = os.path.join(ZLIST, "target", "x86_64-unknown-linux-gnu", "release", "zsign")
DRAW = updatetest.read(os.path.join(ROOT, "apps", "bin", "draw.exe"))
APPS = "ZARUS/APPS"
# The calls this system has; one more is what an app for a later system is made for.
CALLS = int(re.search(r"pub const INTERFACE: u32 = (\d+);", updatetest.read(os.path.join(ROOT, "apps", "lzapp", "src", "lib.rs")).decode()).group(1))
# The internet of the case "window", as the emulator sees it: http://10.0.2.2:WEB/.
WEB = 8123
os.environ["ZSIGN_TEST_PASSWORD"] = "only for this test"


def zsign(*args):
    return subprocess.run([ZSIGN, *map(str, args)], check=True, capture_output=True, text=True).stdout.strip()


class Keys:
    def __init__(self):
        self.dir = tempfile.mkdtemp(prefix="storetest-")
        self.public = {n: zsign("new", os.path.join(self.dir, n)) for n in ("reserve", "everyday", "second", "stranger")}

    def file(self, name):
        return os.path.join(self.dir, name)

    def list(self, number, apps, by="everyday", key=None, url="https://github.com/x/draw.exe", id="draw", others=()):
        """A signed list. `apps`: (version, file, more lines); `key`: (number, name, by whom);
        `others`: (id, name, version, its pack) of more apps."""
        body = f"number {number}\ndate 2026-12-30\n"
        for version, data, more in apps:
            what = data if isinstance(data, Pack) else f"file {url} {len(data)} {hashlib.sha256(data).hexdigest()}\n"
            body += f"app {id}\nname {id.capitalize()}\nversion {version}\n{what}interface 1\n{more}"
        for other, name, version, pack in others:
            body += f"app {other}\nname {name}\nversion {version}\n{pack}interface 1\n"
        path = self.file("body")
        with open(path, "w", newline="\n") as f:
            f.write(body)
        head = "zstore-list 1\n"
        if key:
            n, name, whose = key
            head += f"key {n} {self.public[name]} {zsign('name', self.file(whose), n, self.public[name])}\n"
        return (head + f"sig {zsign('sign', self.file(by), path)}\n--\n{body}").encode()


def app(n, of="draw"):
    """A Draw (or another app) that isn't the built-in one, but works like it."""
    return updatetest.read(os.path.join(ROOT, "apps", "bin", of + ".exe")) + f"version {n}".encode()


class Pack(str):
    """A large app's lines on the list. `packed`: its file on the server; `plain`: all its files
    one after the other, for the shell."""

    @staticmethod
    def of(files, url="http://10.0.2.2/x.pack"):
        with tempfile.TemporaryDirectory() as d:
            here = []
            for n, (name, data) in enumerate(files):
                here.append((name, data if isinstance(data, str) else os.path.join(d, str(n))))
                if not isinstance(data, str):
                    with open(here[-1][1], "wb") as f:
                        f.write(data)
            out = os.path.join(d, "pack")
            lines = zstore.make_pack(here, out)
            size, sha = zstore.fetch(out)
            p = Pack(f"pack {url} {size} {sha}\n" + "".join(ln + "\n" for ln in lines))
            p.packed = updatetest.read(out)
            p.plain = b"" if any(isinstance(d, str) for _, d in files) else b"".join(d for _, d in files)
        return p


def noise(seed, size):
    """Bytes that can't be packed."""
    return b"".join(hashlib.sha256(f"{seed} {k}".encode()).digest() for k in range(size // 32))


class Machine(updatetest.Machine):
    more = ""  # for QEMU

    def without(self, *files):
        """The system as people get it who don't have these programs."""
        for f in files:
            subprocess.run(["mdel", "-i", self.image, f"::/ZARUS/{f}"], check=True)
        if self.get("ZARUS/WINE/NTDLL.DLL") is None:
            self.put("ZARUS/WINE/NTDLL.DLL", b"only to be there")

    def tree(self):
        """Every file of zStore's folder: its name and what is in it."""
        r = subprocess.run(["mdir", "-/", "-b", "-i", self.image, f"::/{APPS}"], capture_output=True, text=True)
        names = [ln.strip()[3:] for ln in r.stdout.splitlines() if ln.strip() and not ln.strip().endswith("/")]
        return {n[len(APPS) + 1:]: hashlib.sha256(self.get(n)).hexdigest() for n in names}

    def sound_but_twice(self):
        """As `sound`, but a file may still have its old name beside the new one."""
        r = subprocess.run(["fsck.vfat", "-n", self.image], capture_output=True, text=True).stdout.lower()
        # (fsck counts the second name as cut to 0 bytes and then finds its size wrong.)
        lines = [line.strip() for line in r.splitlines()]
        twice = {n for a, b, c in zip(lines, lines[1:], lines[2:]) if c == "share clusters." for n in (a.removesuffix("and").strip(), b)}
        wrong = [n for n, why in zip(lines, lines[1:]) if "size is" in why and not (n in twice and why.endswith("length is 0 bytes."))]
        assert not wrong and "loop" not in r, r

    def sound(self):
        """The drive's file system is whole (space that belongs to no file is allowed)."""
        r = subprocess.run(["fsck.vfat", "-n", self.image], capture_output=True, text=True).stdout.lower()
        assert not any(w in r for w in ("cross", "shared", "size is", "loop")), r

    def on(self):
        self.start(f"{self.keys.public['reserve']} {self.keys.public['everyday']} http://10.0.2.2:{WEB}/list.txt")

    def start(self, value):
        os.environ["QEMU_EXTRA"] = f"-fw_cfg 'name=opt/zarus/store,string={value}'" + self.more
        super().on()
        self.wait(updatetest.UP)
        self.link = uitest.Link("127.0.0.1", updatetest.PORT)
        assert uitest.boot(self.link, 240) is None, "no desktop"

    def says(self, line, text, limit=60):
        """Shell command `line` answers with `text`."""
        at = len(self.serial())
        self.link.run(line, timeout=limit)
        end = time.time() + 10
        while text not in self.serial()[at:]:
            assert time.time() < end, f"`{line}` didn't say '{text}' but:\n{self.serial()[at:]}"
            time.sleep(0.2)

    def draw_is(self, text):
        """Draw opened now is the one `text` says."""
        self.says("open 2", text)
        end = time.time() + 40
        while self.link.state()["view"] != "Draw" or not any(t["name"] == "Draw" for t in self.link.state()["targets"]):
            assert time.time() < end, "Draw's window stays empty"
            time.sleep(1)
        x, y = uitest.find_target(self.link.state(), "@WinClose")
        self.link.run(f"tap {x} {y}")
        time.sleep(2)

    def files(self):
        r = subprocess.run(["mdir", "-b", "-i", self.image, f"::/{APPS}"], capture_output=True, text=True)
        return sorted(os.path.basename(p) for p in r.stdout.split())


def checks(m):
    """Every way to be refused, then installing, updating and going back."""
    k = m.keys
    one, two = app("1.1"), app("1.2")
    m.put("GOOD.TXT", k.list(5, [("101.0.0", one, "")]))
    m.put("NEXT.TXT", k.list(7, [("102.0.0", two, "")]))
    bad = bytearray(k.list(8, [("103.0.0", two, "")]))
    bad[-2] ^= 1
    m.put("BENT.TXT", bytes(bad))
    m.put("OTHER.TXT", k.list(9, [("103.0.0", two, "")], by="stranger"))
    m.put("RESERVE.TXT", k.list(9, [("103.0.0", two, "")], by="reserve"))
    m.put("LATER.TXT", k.list(8, [("103.0.0", two, f"interface {CALLS + 1}\nsystem 0.9\n")]))
    # Signed as one that fits, but its file was built for a later system (apps/lzapp).
    mark = DRAW.index(b"LZAPP\0\0\0") + 8
    odd = DRAW[:mark] + (CALLS + 1).to_bytes(4, "little") + DRAW[mark + 4:]
    m.put("ODD.TXT", k.list(6, [("101.5.0", odd, "")]))
    m.put("ODD.EXE", odd)
    m.put("SECOND.TXT", k.list(1, [("102.0.0", two, "")], by="second", key=(2, "second", "reserve")))
    m.put("ONE.EXE", one)
    m.put("TWO.EXE", two)
    m.put("BENT.EXE", one[:-1] + b"?")
    m.put("SHORT.EXE", one[:-1])
    m.put("LONG.EXE", one + b"!")
    m.on()
    m.says("store", "built in")
    m.says("store get draw ONE.EXE", "isn't on the list")
    for f in ("BENT.TXT", "OTHER.TXT", "RESERVE.TXT"):
        m.says(f"store list {f}", "isn't signed for Zarus OS")
    m.says("store list ONE.EXE", "can't be read")
    m.says("store list GOOD.TXT", "store: done")
    for f in ("BENT.EXE", "SHORT.EXE", "LONG.EXE"):
        m.says(f"store get draw {f}", "store: ")
        m.says("store", "Draw: ")
        assert "101.0.0 installed" not in m.serial(), f"{f} was installed"
    m.never("is started from")
    m.says("store get draw ONE.EXE", "Draw 101.0.0 installed")
    m.draw_is("Draw 101.0.0 is started from")
    m.says("store get draw ONE.EXE", "is here already")
    m.says("store list ODD.TXT", "store: done")
    m.says("store get draw ODD.EXE", "doesn't fit this Zarus OS")
    m.says("store list NEXT.TXT", "store: done")
    m.says("store list GOOD.TXT", "older than the one before")
    m.says("store get draw ONE.EXE", "not the one that was signed")
    m.says("store get draw TWO.EXE", "Draw 102.0.0 installed")
    m.draw_is("Draw 102.0.0 is started from")
    m.says("store back draw", "back to Draw 101.0.0")
    m.draw_is("Draw 101.0.0 is started from")
    m.says("store list LATER.TXT", "store: done")
    m.says("store get draw TWO.EXE", "103.0.0 needs Zarus OS 0.9")
    m.off()
    assert m.files() == ["draw-101.0.0.exe"], m.files()
    # After a restart: the same version, and no older list.
    m.on()
    m.says("store list NEXT.TXT", "older than the one before")
    m.draw_is("Draw 101.0.0 is started from")
    m.says("store list SECOND.TXT", "store: done")  # the reserve key names another everyday key
    m.says("store list LATER.TXT", "isn't signed for Zarus OS")
    m.off()
    # Its file is changed on the drive: the one that comes with the system starts.
    m.put(f"{APPS}/draw-101.0.0.exe", one[:-1] + b"?")
    m.on()
    m.draw_is("was changed: the Draw that comes with Zarus OS is started")
    m.says("store get draw TWO.EXE", "Draw 102.0.0 installed")
    m.says("store back draw", "isn't on the drive any more")
    m.draw_is("Draw 102.0.0 is started from")
    m.off()


def cut(m):
    """The plug is pulled at different moments of an update: the old version or the new one
    starts, whole, and nothing is left over once the update is done again."""
    k = m.keys
    one, two = app("1.1"), app("1.2")
    m.put("GOOD.TXT", k.list(5, [("101.0.0", one, "")]))
    m.put("NEXT.TXT", k.list(7, [("102.0.0", two, "")]))
    m.put("ONE.EXE", one)
    m.put("TWO.EXE", two)
    m.on()
    m.says("store list GOOD.TXT", "store: done")
    m.says("store get draw ONE.EXE", "Draw 101.0.0 installed")
    m.says("store list NEXT.TXT", "store: done")
    seen = set()
    for wait in (0.0, 0.1, 0.25, 0.5, 1.0, 1.8):
        at, began = len(m.serial()), time.time()
        m.link.send("run store get draw TWO.EXE")
        while "[store] checked: writing" not in m.serial()[at:]:
            assert time.time() < began + 60, "it was never written"
            time.sleep(0.002)
        time.sleep(wait)
        m.off()
        r = subprocess.run(["fsck.vfat", "-n", m.image], capture_output=True, text=True).stdout.lower()
        assert not any(w in r for w in ("cross", "shared", "size is", "loop")), r
        m.on()
        m.says("store", "is started (built in")
        now = "102.0.0" if "Draw: 102.0.0 is started" in m.serial() else "101.0.0"
        seen.add(now)
        m.draw_is(f"Draw {now} is started from")
        if now == "102.0.0":
            break
    print("versions after a cut:", sorted(seen))
    if now == "101.0.0":
        m.says("store get draw TWO.EXE", "Draw 102.0.0 installed")
    m.off()
    assert m.files() == ["draw-101.0.0.exe", "draw-102.0.0.exe"], m.files()


class Web(http.server.BaseHTTPRequestHandler):
    """GitHub's part: files from memory, as slow as asked for."""
    files, pause, asked = {}, 0.0, []
    # So many answers end after 1 MB; what was sent so far.
    breaks, sent = 0, 0

    def do_GET(self):
        d = Web.files.get(self.path)
        Web.asked.append(self.path)
        part = re.fullmatch(r"bytes=(\d+)-(\d+)", self.headers.get("Range") or "")
        if d is not None and part:
            a, b = int(part[1]), int(part[2]) + 1
            self.send_response(206)
            self.send_header("Content-Range", f"bytes {a}-{b - 1}/{len(d)}")
            d = d[a:b]
        else:
            self.send_response(200 if d is not None else 404)
        self.send_header("Content-Length", str(len(d or b"")))
        self.end_headers()
        try:
            for at in range(0, len(d or b""), 100_000):
                if Web.breaks and at >= 1_000_000:
                    Web.breaks -= 1
                    self.close_connection = True
                    return
                self.wfile.write(d[at:at + 100_000])
                Web.sent += len(d[at:at + 100_000])
                time.sleep(Web.pause)
        except OSError:
            pass  # (it was stopped)

    def log_message(self, *_):
        pass


def window(m):
    """zStore's own window, with the taps a person makes: look, update, stop, a bad file, back."""
    k = m.keys
    at = f"http://10.0.2.2:{WEB}"
    one, two = app("1.1"), app("1.2")
    pics = [updatetest.read(os.path.join(ROOT, "tests", "ui", "ref", f"draw-{n}.png")) for n in ("full", "curves", "image-menu")]
    more = "by Zarus OS\nline Paint and edit photos\nabout Layers, brushes and photo tools, in under 2 MB.\nsystem 0.7\nlicence Apache 2.0\n"
    more += "code https://github.com/steven21in/zdraw\nuses the files you open\ninternet no\nnews Pages of a PDF open as layers\nnews Undo goes back twice as far\n"
    more += "".join(f"shot {at}/{n}.png {len(p)} {hashlib.sha256(p).hexdigest()}\n" for n, p in enumerate(pics))
    Web.files = {f"/{n}.png": p for n, p in enumerate(pics)}
    Web.files["/list.txt"] = k.list(5, [("101.0.0", one, more)], url=f"{at}/draw.exe")
    Web.files["/draw.exe"] = one
    web = http.server.ThreadingHTTPServer(("127.0.0.1", WEB), Web)
    threading.Thread(target=web.serve_forever, daemon=True).start()
    m.on()

    def state():
        return m.link.state().get("store", {})

    def until(what, limit=40, **facts):
        end = time.time() + limit
        while any(state().get(k) != v for k, v in facts.items()):
            assert time.time() < end, f"{what}: {state()}"
            time.sleep(0.3)

    def tap(name):
        x, y = uitest.find_target(m.link.state(), "@Store:" + name)
        m.link.run(f"tap {x} {y}")

    def shot(name):
        time.sleep(1)
        m.qemu.screenshot(os.path.join(m.out, "tmp.ppm")).save_png(os.path.join(m.out, name + ".png"))

    m.link.run("open 18")
    until("the list doesn't come", page="home", apps="1", updates="1", checking="0")
    time.sleep(4)
    shot("home")
    tap("App(0)")
    until("no page", page="draw")
    time.sleep(6)
    assert all(f"/{n}.png" in Web.asked for n in range(3)), Web.asked
    shot("page")
    # Stopped on the way, nothing is left.
    tap("Page(2)")
    until("no updates", page="updates")
    shot("updates")
    Web.pause = 0.5
    tap("Main(0)")
    until("it doesn't download", busy="1")
    time.sleep(1.5)
    shot("coming")
    tap("Stop(0)")
    until("it doesn't stop", busy="0")
    Web.pause = 0
    assert "installed" not in m.serial()
    # Another file than the signed one.
    Web.files["/draw.exe"] = one[:-1] + b"?"
    tap("Main(0)")
    until("a wrong file isn't refused", sheet="open")
    shot("refused")
    assert "installed" not in m.serial()
    Web.files["/draw.exe"] = one
    tap("Again")
    until("no second try", sheet="none", busy="0", updates="0")
    m.wait("Draw 101.0.0 installed", 5)
    shot("updated")
    # The new one opens from here; it stays the old one while it is open.
    tap("Page(1)")
    until("no list", page="all")
    tap("Main(0)")
    m.wait("Draw 101.0.0 is started from", 20)
    Web.files["/list.txt"] = k.list(6, [("102.0.0", two, more)], url=f"{at}/draw.exe")
    Web.files["/draw.exe"] = two
    m.link.run("open 18")
    until("zStore isn't in front", page="all")
    m.qemu.key("f5")
    until("no new list", updates="1", checking="0")
    tap("Page(2)")
    until("no updates", page="updates")
    tap("Main(0)")
    m.wait("Draw 102.0.0 installed", 40)
    until("still an update", updates="0", busy="0")
    shot("waits")
    tap("Before(0)")
    m.wait("back to Draw 101.0.0", 20)
    until("the way back isn't seen", updates="1")
    m.link.run("uitest reset")
    m.draw_is("Draw 101.0.0 is started from")
    # Without internet, what was known is still shown.
    web.shutdown()
    web.server_close()
    m.link.run("open 18")
    until("no list without internet", page="home", apps="1", checking="0")
    tap("Page(2)")
    shot("offline")


def programs(m):
    """A program that may use the whole drive can't change what zStore keeps there."""
    k = m.keys
    one = app("1.1")
    m.put("GOOD.TXT", k.list(5, [("101.0.0", one, "")]))
    m.put("ONE.EXE", one)
    m.put("KEPT.EXE", updatetest.read(os.path.join(ROOT, "apps", "bin", "kept.exe")))
    m.on()
    m.says("store list GOOD.TXT", "store: done")
    m.says("store get draw ONE.EXE", "Draw 101.0.0 installed")
    m.link.run("privacy set KEPT.EXE files always")
    m.says("win KEPT.EXE", "kept: nothing was changed", 60)
    if m.get("ZARUS/WINE/NTDLL.DLL"):
        m.says("wine KEPT.EXE", "kept: nothing was changed", 90)
    else:
        print("(no Wine files here: only `win` was tried)")
    m.draw_is("Draw 101.0.0 is started from")


def editor(m):
    """The second app: the Text Editor comes from zStore, starts, and goes back."""
    one = app("1.1", "editor")
    m.put("GOOD.TXT", m.keys.list(5, [("101.0.0", one, "")], id="editor"))
    m.put("ONE.EXE", one)
    m.on()
    m.says("store list GOOD.TXT", "store: done")
    m.says("store get editor ONE.EXE", "Editor 101.0.0 installed")
    m.says("open 15", "Text Editor 101.0.0 is started from")
    end = time.time() + 40
    while m.link.state()["view"] != "Editor" or m.link.state().get("edit", {}).get("tabs") != "1":
        assert time.time() < end, "the Text Editor's window stays empty"
        time.sleep(1)
    m.link.run("uitest reset")
    m.says("store back editor", "back to Text Editor")


def media(m):
    """An app that the system came without: it isn't there, zStore brings it, it is there
    after a restart, and can be removed."""
    m.without("PLAYER.EXE")
    one = app("1.1", "player-store")
    m.put("GOOD.TXT", m.keys.list(5, [("1.0.0", one, "")], id="media"))
    m.put("ONE.EXE", one)
    m.on()
    m.says("store", "Music and Video: isn't here")
    m.says("store list GOOD.TXT", "store: done")
    m.says("store remove media", "store: ")
    m.says("store get media ONE.EXE", "Media 1.0.0 installed")
    m.off()
    m.on()
    m.says("open 16", "Music and Video 1.0.0 is started from")
    end = time.time() + 40
    while not any(t["name"] == "Music" for t in m.link.state()["targets"]):
        assert time.time() < end, "Music's window stays empty"
        time.sleep(1)
    m.says("store remove media", "Close Music and Video first")
    m.link.run("uitest reset")
    m.says("store remove media", "Music and Video was removed")
    m.says("store", "Music and Video: isn't here")
    m.off()
    assert m.files() == [], m.files()
    m.sound()


def fuller(m):
    """A system that comes with Music and Video keeps that copy, which can play more, whatever
    zStore has."""
    one = app("1.1", "player-store")
    m.put("GOOD.TXT", m.keys.list(5, [("99.0.0", one, "")], id="media"))
    m.put("ONE.EXE", one)
    m.on()
    m.says("store list GOOD.TXT", "store: done")
    m.says("store get media ONE.EXE", "99.0.0 is here already")
    at = len(m.serial())
    m.says("store", "is started (built in: ")
    assert "newer 1" not in m.serial()[at:], m.serial()[at:]
    m.off()
    assert m.files() == [], m.files()


def there(name):
    """The program, if this copy of the code has it."""
    path = os.path.join(ROOT, "apps", "bin", name)
    return updatetest.read(path) if os.path.exists(path) else b""


BROWSER = there("browser.exe")


def browser(n, big="one", more=()):
    """A Daybreak whose engine is only noise."""
    return [("BROWSER.EXE", BROWSER + f"version {n}".encode()), ("ENGINE/ENGINE.EXE", noise(n, 40_000)), ("ENGINE/LOCALES/en-US.pak", b"words " * 9999),
            *more, ("ENGINE/libcef.dll", noise(big, 6_000_000))]


def shas(files, version):
    return {f"daybreak-{version}/{n}": hashlib.sha256(d).hexdigest() for n, d in files}


def large(m):
    """An app of many files through zStore's window: connections break, the plug is pulled, and
    what is here doesn't come twice; an update brings only what changed, also while it is open."""
    m.without("BROWSER.EXE")
    at = f"http://10.0.2.2:{WEB}"
    one, two = browser(1), browser(2, more=[("ENGINE/new.pak", b"new")])
    pack, next_ = Pack.of(one, f"{at}/1.pack"), Pack.of(two, f"{at}/2.pack")
    Web.files = {"/list.txt": m.keys.list(5, [("1.0.0", pack, "")], id="daybreak"), "/1.pack": pack.packed, "/2.pack": next_.packed}
    web = http.server.ThreadingHTTPServer(("127.0.0.1", WEB), Web)
    threading.Thread(target=web.serve_forever, daemon=True).start()
    m.on()

    def until(what, limit=60, **facts):
        end = time.time() + limit
        while any(m.link.state().get("store", {}).get(k) != v for k, v in facts.items()):
            assert time.time() < end, f"{what}: {m.link.state().get('store')}"
            time.sleep(0.3)

    def tap(name):
        x, y = uitest.find_target(m.link.state(), "@Store:" + name)
        m.link.run(f"tap {x} {y}")

    def page():
        m.link.run("store page daybreak")
        until("the page doesn't open", page="daybreak", checking="0")

    def shot(name):
        time.sleep(1)
        m.qemu.screenshot(os.path.join(m.out, "tmp.ppm")).save_png(os.path.join(m.out, name + ".png"))

    # Its dock icon isn't there; what wants it is asked, and led to its page.
    m.link.run("open 13")
    time.sleep(1.5)
    shot("offer")
    x, y = uitest.find_target(m.link.state(), "@PanelItem(1)")
    m.link.run(f"tap {x} {y}")
    until("the question doesn't open its page", page="daybreak", checking="0")
    shot("install")
    # The plug is pulled in the middle of the largest file.
    Web.pause = 0.1
    tap("Main(0)")
    until("it doesn't download", busy="1")
    end = time.time() + 60
    while Web.sent < 3_000_000:
        assert time.time() < end, "nothing comes"
        time.sleep(0.05)
    shot("coming")
    m.off()
    m.sound()
    assert m.tree() == {k: v for k, v in shas(one, "1.0.0").items() if "libcef" not in k}, m.tree()
    m.on()
    page()
    Web.pause, Web.breaks, Web.sent, Web.asked = 0, 4, 0, []
    tap("Main(0)")
    m.wait("Daybreak 1.0.0 installed", 90)
    assert Web.asked.count("/1.pack") == 5, Web.asked
    assert Web.sent < 6_300_000, f"{Web.sent} bytes came again"
    until("still busy", busy="0")
    shot("installed")
    m.says("open 13", "1.0.0 is started from")
    end = time.time() + 30
    while m.link.state()["view"] != "Win":
        assert time.time() < end, "its window doesn't come"
        time.sleep(0.3)
    # The update comes while it is open.
    Web.files["/list.txt"] = m.keys.list(6, [("1.1.0", next_, "")], id="daybreak")
    m.link.run("open 18")
    time.sleep(2)
    m.qemu.key("f5")
    until("no update", updates="1", checking="0")
    page()
    Web.sent = 0
    tap("Main(0)")
    m.wait("Daybreak 1.1.0 installed", 60)
    assert Web.sent < len(BROWSER) + 100_000, f"{Web.sent} bytes: more than what changed"
    m.wait("its files come together", 10)
    m.link.run("uitest reset")
    end = time.time() + 30
    while "browser.exe ended" not in m.serial():
        assert time.time() < end, "it doesn't end"
        time.sleep(0.5)
    m.says("open 13", "1.1.0 is started from")
    assert "1.1.0 is together" in m.serial()
    m.off()
    m.sound()
    assert m.tree() == shas(two, "1.1.0"), m.tree()
    # Something of it is gone: it says so, is removed and comes back.
    m.put(f"{APPS}/daybreak-1.1.0/ENGINE/new.pak", b"no")
    m.on()
    m.says("open 13", "can't be started")
    page()
    tap("Remove(0)")
    until("no question", sheet="open")
    shot("remove")
    tap("Gone")
    m.wait("was removed", 20)
    tap("Main(0)")
    m.wait("Daybreak 1.1.0 installed", 60)
    # Another file than the signed one, and one that isn't wanted any more.
    m.says("store remove daybreak", "was removed")
    until("it is still here", page="daybreak")
    time.sleep(2)
    Web.files["/2.pack"] = next_.packed[:-100_000] + bytes(100_000)
    tap("Main(0)")
    until("a wrong file isn't refused", sheet="open")
    tap("Close")
    Web.files["/2.pack"], Web.pause, Web.sent = next_.packed, 0.1, 0
    tap("Main(0)")
    while Web.sent < 2_000_000:
        time.sleep(0.05)
    tap("Stop(0)")
    until("it doesn't stop", busy="0")
    time.sleep(1)
    m.off()
    m.sound()
    assert m.tree() == {}, m.tree()


def addon(m):
    """Wine as people get it: a Windows program asks for it, Daybreak brings it along, a program
    runs on it, an update waits until that has ended, and it goes again when nothing needs it."""
    for f in ("BROWSER.EXE", "WINE", "GPU"):
        subprocess.run(["mdeltree", "-i", m.image, f"::/ZARUS/{f}"], capture_output=True)
    small = os.path.join(ROOT, "apps", "winegui", "win32u.dll")
    real = os.path.exists(os.path.join(zarus.WINE_DIR, "fonts"))
    files = [(n, updatetest.read(f)) for n, f in zstore.files_of("wine")] if real else [("ntdll.dll", noise(3, 40_000)), ("NLS/locale.nls", noise(4, 9000)), ("win32u.dll", updatetest.read(small))]
    newer = files + [("NEW.TXT", b"new")]
    at = f"http://10.0.2.2:{WEB}"
    one, two, big = Pack.of(files, f"{at}/w1.pack"), Pack.of(newer, f"{at}/w2.pack"), Pack.of(browser(1), f"{at}/d.pack")

    said = "".join(ln + "\n" for ln in zstore.lines_of("wine", m.out) if not ln.startswith("name "))

    def both(number, version, pack):
        """A list with the add-on, described as in zStore, and Daybreak."""
        return m.keys.list(number, [("1.0.0", big, "")], id="daybreak", others=[("wine", "Windows programs", version, pack + said)])

    Web.files = {"/list.txt": both(5, "9.0", one), "/w1.pack": one.packed, "/w2.pack": two.packed, "/d.pack": big.packed}
    web = http.server.ThreadingHTTPServer(("127.0.0.1", WEB), Web)
    threading.Thread(target=web.serve_forever, daemon=True).start()
    hello = updatetest.read(os.path.join(ROOT, "apps", "bin", "hello.exe"))
    # (As far as the system looks at it here, a 32-bit program.)
    pe = int.from_bytes(hello[0x3C:0x40], "little")
    m.put("OLD32.EXE", hello[:pe + 4] + b"\x4C\x01" + hello[pe + 6:pe + 24] + b"\x0B\x01" + hello[pe + 26:])
    m.put("HI.EXE", hello)
    # (Its "spin" lasts two seconds; this one's goes on until somebody ends it.)
    assert hello.count(b"\xD0\x07\0\0") == 1, "hello.exe's two seconds aren't found"
    m.put("LONG.EXE", hello.replace(b"\xD0\x07\0\0", b"\0\0\0\x10"))
    m.on()

    def until(what, limit=60, **facts):
        end = time.time() + limit
        while any(m.link.state().get("store", {}).get(k) != v for k, v in facts.items()):
            assert time.time() < end, f"{what}: {m.link.state().get('store')}"
            time.sleep(0.3)

    def tap(name):
        x, y = uitest.find_target(m.link.state(), name)
        m.link.run(f"tap {x} {y}")

    def shot(name):
        time.sleep(1)
        m.qemu.screenshot(os.path.join(m.out, "tmp.ppm")).save_png(os.path.join(m.out, name + ".png"))

    # A Windows program that needs it: the question, and its page.
    m.says("win OLD32.EXE", "needs an add-on to run")
    time.sleep(1.5)
    shot("offer")
    tap("@PanelItem(1)")
    until("the question doesn't open its page", page="wine", checking="0")
    shot("page")
    # Daybreak brings it along.
    m.link.run("store page daybreak")
    until("the page doesn't open", page="daybreak", checking="0")
    shot("daybreak")
    # (Slowly at first, for a look at how far it is.)
    Web.pause = 0.1 if real else 0.5
    tap("@Store:Main(0)")
    time.sleep(6)
    shot("coming")
    Web.pause = 0.0
    m.wait("Windows programs 9.0 installed", 240)
    m.wait("Daybreak 1.0.0 installed", 90)
    until("still busy", busy="0")
    m.says("store remove wine", "Daybreak needs it")
    m.link.run("store page wine")
    until("the page doesn't open", page="wine", checking="0")
    shot("installed")
    m.says("store remove daybreak", "was removed")
    if real:
        m.says("wine HI.EXE", "Hello", 120)
    Web.files["/list.txt"], Web.sent = both(6, "9.0.1", two), 0
    m.link.run("uitest reset")
    m.link.run("store page wine")
    tree = lambda version, files: {f"wine-{version}/{n}".lower(): hashlib.sha256(d).hexdigest() for n, d in files}  # noqa: E731
    time.sleep(6)
    m.off()
    m.sound()
    assert {k.lower(): v for k, v in m.tree().items()} == tree("9.0", files), sorted(m.tree())
    m.on()
    if real:
        # One that doesn't end by itself: the update comes, and waits until it has.
        m.link.run("wine -b LONG.EXE spin")
        time.sleep(8)
    m.link.run("store page wine")
    until("the page doesn't open", page="wine", checking="0", updates="1")
    shot("update")
    tap("@Store:Main(1)")
    m.wait("Windows programs 9.0.1 installed", 120)
    assert Web.sent < 300_000, "files that were here came again"
    if real:
        m.wait("Windows programs is open: its files come together")
        m.says("store remove wine", "Close the Windows programs")
        m.says("win kill LONG.EXE", "ending ")
        time.sleep(7)
        m.says("wine HI.EXE", "Windows programs 9.0.1 is together", 120)
        m.says("wine HI.EXE", "Hello", 120)
        time.sleep(7)
    m.off()
    m.sound()
    assert {k.lower(): v for k, v in m.tree().items()} == tree("9.0.1", newer), sorted(m.tree())
    m.on()
    m.says("store remove wine", "was removed", 90)
    m.says("win OLD32.EXE", "needs an add-on to run")
    m.off()
    m.sound()
    assert m.tree() == {}, sorted(m.tree())


def moved(m):
    """The plug is pulled while an update of a large app takes over the files that didn't
    change: afterwards it starts whole, and none of them came again."""
    m.without("BROWSER.EXE")
    many = [(f"ENGINE/F{k}.PAK", noise(k, 9_000)) for k in range(60)]
    one, two = browser(1, more=many), browser(2, more=many)
    pack, next_ = Pack.of(one), Pack.of(two)
    m.put("GOOD.TXT", m.keys.list(5, [("1.0.0", pack, "")], id="daybreak"))
    m.put("NEXT.TXT", m.keys.list(7, [("1.1.0", next_, "")], id="daybreak"))
    m.put("ONE.BIN", pack.plain)
    m.put("TWO.BIN", next_.plain)
    m.on()
    m.says("store list GOOD.TXT", "store: done")
    m.says("store get daybreak ONE.BIN", "Daybreak 1.0.0 installed")
    m.says("store list NEXT.TXT", "store: done")
    m.off()
    kept = updatetest.read(m.image)
    halves = 0
    for wait in (0.0, 0.05, 0.15, 0.3, 0.5, 0.8):
        with open(m.image, "wb") as f:
            f.write(kept)
        m.on()
        m.link.send("run store get daybreak TWO.BIN")
        end = time.time() + 60
        while "Daybreak 1.1.0 installed" not in m.serial():
            assert time.time() < end, "it isn't installed"
            time.sleep(0.002)
        time.sleep(wait)
        m.off()
        m.sound_but_twice()
        old = [n for n in m.tree() if n.startswith("daybreak-1.0.0/")]
        halves += 0 < len(old) < len(one)
        m.on()
        m.says("store", "Daybreak: 1.1.0 is started")
        m.says("open 13", "1.1.0 is started from")
        m.off()
        m.sound()
        assert m.tree() == shas(two, "1.1.0"), sorted(m.tree())
        if not old:
            break
    print(f"{halves} cuts were in the middle of it")
    assert halves, "no cut was in the middle"


def engine(m):
    """Daybreak with its real engine, 340 MB, as the owner's PC packs it: it comes through
    zStore's window, starts from its folder and asks a server for a page."""
    if not os.path.exists(os.path.join(zarus.ENGINE_DIR, "libcef.dll")) or not os.path.exists(os.path.join(zarus.WINE_DIR, "ntdll.dll")):
        return print("(not tried: no target/engine or no target/wine here)")
    m.without("BROWSER.EXE")
    for f in [n for n, _ in zarus.SYSFILES if n.startswith("ENGINE/")]:
        subprocess.run(["mdel", "-i", m.image, f"::/ZARUS/{f}"], capture_output=True)
    files = [f for f in zstore.files_of("daybreak", missing=True)]
    files = [f for f in files if f[0] != "ENGINE/ADBLOCK.TXT"] + [("ENGINE/ADBLOCK.TXT", b"! A list for this test\n/adverts/banner.$script\n")]
    pack = Pack.of(files, f"http://10.0.2.2:{WEB}/d.pack")
    print(f"{len(files)} files, {len(pack.packed) / 1e6:.0f} MB packed")
    Web.files = {"/list.txt": m.keys.list(5, [("1.0.0", pack, "line A fast and private browser\n")], id="daybreak"), "/d.pack": pack.packed, "/hello.html": b"<!doctype html><title>Hello</title><h1>It works</h1><script src=/adverts/banner.js></script><script src=/own.js></script>", "/own.js": b""}
    web = http.server.ThreadingHTTPServer(("127.0.0.1", WEB), Web)
    threading.Thread(target=web.serve_forever, daemon=True).start()
    m.on()
    m.link.run("store page daybreak")
    end = time.time() + 60
    while m.link.state().get("store", {}).get("page") != "daybreak":
        assert time.time() < end, "the page doesn't open"
        time.sleep(0.5)
    since = time.time()
    x, y = uitest.find_target(m.link.state(), "@Store:Main(0)")
    m.link.run(f"tap {x} {y}")
    m.wait("Daybreak 1.0.0 installed", 900)
    print(f"installed in {time.time() - since:.0f} s")
    for line in ("privacy set browser.exe internet always", "firewall allow browser.exe 10.0.2.2"):
        m.link.run(line)
    m.says("open 13", "1.0.0 is started from")
    end = time.time() + 60
    while m.link.state()["view"] != "Win":
        assert time.time() < end, "Daybreak's window doesn't come"
        time.sleep(1)
    time.sleep(5)
    m.link.run("tap 1000 324")  # the address (its window is a step below zStore's)
    time.sleep(1.5)
    for ch in f"http://10.0.2.2:{WEB}/hello.html\n":
        time.sleep(m.qemu.key("ret" if ch == "\n" else uitest.KEYS.get(ch, ch), 30) + 0.15)
    time.sleep(3)
    m.link.run("tap 1034 849")  # Open anyway: it isn't encrypted
    try:
        end = time.time() + 150
        while "/hello.html" not in Web.asked:
            assert time.time() < end and "engine ended" not in m.serial(), "the page isn't asked for"
            time.sleep(1)
        while "/own.js" not in Web.asked:
            assert time.time() < end, "the page's own script isn't asked for"
            time.sleep(1)
        time.sleep(8)
        assert "/adverts/banner.js" not in Web.asked, "the ad came"
    finally:
        m.qemu.screenshot(os.path.join(m.out, "tmp.ppm")).save_png(os.path.join(m.out, "page.png"))
    m.link.run("uitest reset")
    end = time.time() + 40
    while "the engine ended" not in m.serial():
        assert time.time() < end, "the engine doesn't end"
        time.sleep(1)
    m.says("store remove daybreak", "was removed")
    m.off()
    m.sound()
    assert m.tree() == {}, m.tree()


def github(m):
    """The real thing, only when it is named: the public list, with the keys that are built in,
    and the downloads from GitHub, over HTTPS. Needs the internet."""
    m.without("BROWSER.EXE", "PLAYER.EXE")
    for f in ("WINE", "GPU", "ENGINE"):
        subprocess.run(["mdeltree", "-i", m.image, f"::/ZARUS/{f}"], capture_output=True)
    m.start("real")  # (not a test's keys and address, so the built-in ones count)
    assert "keys and address of this emulator" not in m.serial()

    def shot(name):
        time.sleep(1)
        m.qemu.screenshot(os.path.join(m.out, "tmp.ppm")).save_png(os.path.join(m.out, name + ".png"))

    def button():
        """What a tap on Install (Update, Open) is called: it has the app's place in the list."""
        return next((t["label"] for t in m.link.state()["targets"] if t["name"].split("(")[0] == "Store" and t.get("label", "").startswith("Main(")), None)

    def page(name, limit=90):
        m.link.run("uitest reset")
        m.link.run(f"store page {name}")
        end = time.time() + limit
        while (st := m.link.state().get("store", {})).get("page") != name or st.get("checking") != "0" or not button():
            if time.time() > end:
                shot("no-" + name)
                raise AssertionError(f"{name}'s page doesn't open, or has no button: {st}")
            time.sleep(0.5)

    def get(name, *said):
        page(name)
        shot(name)
        since = time.time()
        x, y = uitest.find_target(m.link.state(), "@Store:" + button())
        m.link.run(f"tap {x} {y}")
        for text in said:
            m.wait(text, 900)
        print(f"{name} installed in {time.time() - since:.0f} s")
        time.sleep(2)
        shot(name + "-installed")

    try:
        get("media", "Music and Video 1.0.0 installed")
        get("daybreak", "Windows programs 9.0 installed", "Daybreak 1.0.0 installed")
        m.link.run("uitest reset")
        m.link.run("privacy set browser.exe internet always")
        m.says("open 13", "1.0.0 is started from")
        end = time.time() + 120
        while m.link.state()["view"] != "Win":
            assert time.time() < end, "Daybreak's window doesn't come"
            time.sleep(1)
        time.sleep(15)
        assert "engine ended" not in m.serial(), "the engine ended"
    finally:
        shot("last")
    m.link.run("uitest reset")
    time.sleep(8)
    m.off()
    m.sound()
    names = {n.split("/")[0] for n in m.tree()}
    assert any(n.startswith("daybreak-") for n in names) and any(n.startswith("wine-") for n in names), names


def lists(m):
    """The protection lists over the internet (src/listsync.rs): signed ones are fetched and used
    at once, a second time nothing, and bad or older ones not at all."""
    k = m.keys
    at = f"http://10.0.2.2:{WEB}"
    evil = b"a program nobody knew was bad"

    def made(number, files, by="everyday", key=None, wrong=()):
        body = f"number {number}\ndate 2027-01-{number:02}\n"
        for name, d in files.items():
            body += f"file {name} {len(d)} {hashlib.sha256(d).hexdigest()} {at}/{number}/{name}\n"
            Web.files[f"/{number}/{name}"] = d[:-1] + b"?" if name in wrong else d
        path = k.file("body")
        with open(path, "w", newline="\n") as f:
            f.write(body)
        head = "zarus-lists 1\n" + (f"key {key[0]} {k.public[key[1]]} {zsign('name', k.file('reserve'), key[0], k.public[key[1]])}\n" if key else "")
        Web.files["/lists.txt"] = (head + f"sig {zsign('lists', k.file(by), path)}\n--\n{body}").encode()

    def four(number, bad):
        f = {n: os.path.join(k.dir, n) for n in ("dn", "mal")}
        zarus.write_name_hashes(f["dn"], ["# source: test", "# updated: 2027-01-01 00:00"], [f"bad{number}.example", *(f"n{i}.example" for i in range(300_000))])
        zarus.write_malhash(f["mal"], ["# source: test", "# updated: 2027-01-01 00:00"], [hashlib.sha256(bad).digest()])
        return {"THREATIP.TXT": f"# source: test\n# updated: 2027-01-01 00:00\n\n203.0.113.{number}\n".encode(), "THREATDN.TXT": updatetest.read(f["dn"]),
                "MALHASH.BIN": updatetest.read(f["mal"]), "LISTS/LICENSES.TXT": b"Thanks"}

    Web.files = {}
    web = http.server.ThreadingHTTPServer(("127.0.0.1", WEB), Web)
    threading.Thread(target=web.serve_forever, daemon=True).start()
    first, second = four(3, evil), four(5, b"something else")
    # An image made without lists.
    for n in first:
        if "/" not in n and m.get(f"ZARUS/{n}") is not None:
            m.without(n)
    m.put("EVIL.EXE", evil)
    m.on()

    def look(text):
        seen = len(m.serial())
        m.link.run("firewall feeds")
        end = time.time() + 90
        while f"[lists] {text}" not in m.serial()[seen:]:
            assert time.time() < end, f"not '{text}' but:\n{m.serial()[seen:]}"
            time.sleep(0.3)
        time.sleep(1)

    look("There are no lists to fetch yet")
    made(3, first, by="stranger")
    look("What came isn't signed")
    made(3, first, by="reserve")
    look("What came isn't signed")
    made(3, first, wrong=("MALHASH.BIN",))
    look("What came is not what was signed")
    m.says("scan", "fingerprints: none yet")
    made(3, first)
    Web.sent = 0
    look("Updated to the lists of 2027-01-03")
    assert Web.sent < 1_000_000, f"what was there already came again: {Web.sent} bytes"
    m.says("scan", "fingerprints: 1 known")
    m.says("scan EVIL.EXE", "FOUND: Known malware")
    Web.sent = 0
    look("Up to date: the lists of 2027-01-03")
    assert Web.sent < 5_000, Web.sent
    made(2, second)
    look("What came is older")
    made(5, second)
    look("Updated to the lists of 2027-01-05")
    m.says("scan EVIL.EXE", "nothing known found")
    made(1, first, by="second", key=(2, "second"))
    look("Updated to the lists of 2027-01-01")
    made(9, first)
    look("What came isn't signed")
    m.off()
    m.sound()
    for n, d in first.items():
        assert m.get(f"ZARUS/{n}") == d, n
    # The same after a start, and the day's look isn't made twice.
    m.on()
    m.says("scan", "fingerprints: 1 known")
    look("What came isn't signed")


CASES = {"addon": addon, "engine": engine, "lists": lists, "media": media, "fuller": fuller, "large": large, "moved": moved, "editor": editor, "checks": checks, "cut": cut, "window": window, "programs": programs}


if not BROWSER:
    del CASES["engine"], CASES["large"], CASES["moved"]
if not there("player-store.exe"):
    del CASES["media"]
if not there("player.exe"):
    del CASES["fuller"]
ALL = list(CASES)
CASES["github"] = github


def main():
    args = sys.argv[1:]
    if args[:1] == ["--one"]:
        if args[1] == "github" or args[1] == "engine" and os.path.exists(os.path.join(zarus.ENGINE_DIR, "libcef.dll")):
            Machine.STICK, Machine.more = (2400,), " -m 4G"
        m = Machine(args[1])
        m.keys = Keys()
        try:
            CASES[args[1]](m)
        except (AssertionError, TimeoutError) as e:
            print(f"start {m.starts}: {e}")
            if m.qemu:
                print("\n".join(m.serial().splitlines()[-15:]))
            return 1
        finally:
            m.off()
        for f in os.listdir(m.out):
            if f.endswith(".img"):
                os.remove(os.path.join(m.out, f))
        return 0
    if "--no-build" not in args:
        subprocess.run(["cargo", "build", "--release", "--features", "dev-console"], cwd=ROOT, check=True)
    subprocess.run(["cargo", "build", "--release", "--features", "sign", "--target", "x86_64-unknown-linux-gnu"], cwd=ZLIST, check=True)
    os.makedirs(OUT, exist_ok=True)
    alone = ["unshare", "-rn", "sh", "-c", 'ip link set lo up && exec "$@"', "sh"]
    bad = 0
    running = []
    for n in [a for a in args if not a.startswith("--")] or ALL:
        log = open(os.path.join(OUT, n + ".log"), "w+", encoding="utf-8")
        running.append((n, log, time.time(), subprocess.Popen((alone if n != "github" else []) + [sys.executable, os.path.abspath(__file__), "--one", n], stdout=log, stderr=subprocess.STDOUT)))
    for n, log, since, p in running:
        p.wait()
        log.seek(0)
        print(f"  {'FAIL' if p.returncode else 'PASS'}  {n} ({time.time() - since:.0f} s)\n        " + "        ".join(ln for ln in log if "(no target/" not in ln).rstrip(), flush=True)
        bad += p.returncode != 0
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
