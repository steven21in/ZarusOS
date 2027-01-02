#!/usr/bin/env python3
r"""Test of new versions over the internet (src/sysupdate.rs, apps/updater, apps/zlist's
system.rs): lists and files that are good, those that must be refused, a connection that breaks,
the plug pulled, a version that doesn't start. With a key made for this run only, which the
emulator hands to the system (src/fwcfg.rs), and a small web server in GitHub's place.

    python3 tools/sysupdatetest.py [--no-build] [--jobs N] [CASE...]     (Linux only)

Needs what tools/updatetest.py needs. The new version is this kernel with another last letter
of LZ-TEST-FAULT=0: 8 calls itself 999.0, 5 resets while starting. Logs: target/sysupdatetest/CASE/.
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
import uitest  # noqa: E402
import updatetest  # noqa: E402
from storetest import ZLIST, zsign  # noqa: E402
from updatetest import FONT, HELLO, STARTER, STATE, kernel, read, state_line  # noqa: E402

updatetest.OUT = OUT = os.path.join(ROOT, "target", "sysupdatetest")
WEB = 8124
AT = f"http://10.0.2.2:{WEB}"
BUSY = "update: something is going on already"
BIG = "BIG.BIN"  # a new file, large enough to stop and break its download


class Web(http.server.BaseHTTPRequestHandler):
    """GitHub's part: files from memory, whole or in parts."""
    files, pause, breaks, whole, asked = {}, 0.0, [], False, []

    def do_GET(self):
        d = Web.files.get(self.path)
        part = re.fullmatch(r"bytes=(\d+)-(\d+)", self.headers.get("Range", ""))
        Web.asked.append((self.path, part and int(part[1])))
        if d is None:
            self.send_error(404)
            return
        if part and not Web.whole:
            a, b = int(part[1]), int(part[2])
            self.send_response(206)
            self.send_header("Content-Range", f"bytes {a}-{b}/{len(d)}")
            d = d[a:b + 1]
        else:
            self.send_response(200)
        self.send_header("Content-Length", str(len(d)))
        self.end_headers()
        # (After so many bytes the line breaks, once each.)
        end = Web.breaks.pop(0) if part and Web.breaks else len(d)
        try:
            for at in range(0, min(end, len(d)), 100_000):
                self.wfile.write(d[at:min(at + 100_000, end)])
                time.sleep(Web.pause)
        except OSError:
            pass  # (it was stopped)

    def log_message(self, *_):
        pass


class Version:
    """A version to offer: its files, its list, and both on the web."""

    def __init__(self, m, number, version, letter, by="reserve", odd=b""):
        self.files = {"KERNEL": kernel(letter), "STARTER.EFI": read(STARTER)}
        self.files |= {n.removeprefix("ZARUS/"): d[:-1] + bytes([d[-1] ^ number]) for n, d in m.old.items()}
        self.files[BIG] = hashlib.shake_128(version.encode()).digest(9_000_000)
        self.pack = b"".join(self.files.values())
        self.body = f"number {number}\nversion {version}\ndate 2027-01-12\nnew Wi-Fi finds networks faster after sleep\nbetter Daybreak: tabs come back after a restart\n"
        self.body += "fixed The pointer no longer jumps when a window opens\nfixed One more thing\n"
        self.body += f"pack {AT}/{version}.pack {len(self.pack)}\n" + "".join(f"file {n} {len(d)} {hashlib.sha256(d).hexdigest()}\n" for n, d in self.files.items())
        path = os.path.join(m.keys, "body")
        with open(path, "w", newline="\n") as f:
            f.write(self.body)
        self.list = f"zarus-system 1\nsig {zsign('system', os.path.join(m.keys, by), path)}\n--\n{self.body}".encode()
        Web.files["/system.txt"], Web.files[f"/{version}.pack"] = self.list, self.pack


class Machine(updatetest.Machine):
    # (Room for two more kernels and BIG, also where Wine's files don't make the stick larger.
    # With clusters this small there is no swap file, which would take most of it.)
    STICK = (512, ("-s", "4"))

    def __init__(self, name):
        super().__init__(name)
        self.keys = tempfile.mkdtemp(prefix="sysupdatetest-")
        self.public = zsign("new", os.path.join(self.keys, "reserve"))
        zsign("new", os.path.join(self.keys, "everyday"))
        self.put(STATE, b"")
        web = http.server.ThreadingHTTPServer(("127.0.0.1", WEB), Web)
        threading.Thread(target=web.serve_forever, daemon=True).start()

    def on(self, desktop=True):
        os.environ["QEMU_EXTRA"] = f"-fw_cfg 'name=opt/zarus/system,string={self.public} {AT}/system.txt'"
        super().on()
        if desktop:
            self.wait(updatetest.UP)
            self.link = uitest.Link("127.0.0.1", updatetest.PORT)
            assert uitest.boot(self.link, 240) is None, "no desktop"

    def says(self, line, text, limit=90):
        """Run `line` and wait for `text`. Says the system that it is still at something (a busy
        PC finishes the last step later), ask again: until `limit`, and it must end by itself."""
        at, end = len(self.serial()), time.time() + limit
        while True:
            self.link.send("run " + line)
            while text not in self.serial()[at:] and BUSY not in self.serial()[at:]:
                assert self.qemu.proc.poll() is None, f"it restarted before '{text}'"
                assert time.time() < end, f"no '{text}' but:\n{self.serial()[at:]}"
                time.sleep(0.1)
            if text in self.serial()[at:]:
                return
            time.sleep(1)
            at = len(self.serial())

    def until(self, text, at=0, limit=90, every=0.1):
        end = time.time() + limit
        while text not in self.serial()[at:]:
            assert self.qemu.proc.poll() is None, f"it restarted before '{text}'"
            assert time.time() < end, f"no '{text}' but:\n{self.serial()[at:]}"
            time.sleep(every)

    def shot(self, name):
        time.sleep(1)
        self.qemu.screenshot(os.path.join(self.out, "tmp.ppm")).save_png(os.path.join(self.out, name + ".png"))

    def tap(self, code):
        x, y = uitest.find_target(self.link.state(), f"@Set({code})")
        self.link.run(f"tap {x} {y}")

    def restarted(self, letter, files, good="B"):
        """After a restart into kernel `letter` that works: nothing left over."""
        self.on()
        self.until("this build works", limit=60)
        time.sleep(4)
        self.check(good, files, "after the update")
        assert self.get("ZARUS/KERNEL" + good + ".EFI") == kernel(letter)
        left = subprocess.run(["mdir", "-i", self.image, "::/ZARUS/NEXT"], capture_output=True)
        assert left.returncode != 0, "\\ZARUS\\NEXT is still there"

    def newer(self, v):
        return {f: v.files[f.removeprefix("ZARUS/")] for f in (HELLO, FONT)}


LOOK, GET, STOP, RESTART, MORE = range(20730, 20735)


def page(m):
    """What a person does: look, download, stop, go on, restart; with pictures."""
    m.on()
    m.link.run("settings about")
    m.shot("0-nothing")
    v = Version(m, 3, "999.0", "8")
    m.tap(LOOK)
    m.until("the list says 999.0")
    time.sleep(6)
    m.shot("1-new")
    m.tap(MORE)
    m.shot("2-all")
    Web.pause = 0.6
    at = len(m.serial())
    m.tap(GET)
    m.until("of version 999.0 are fetched", at)
    time.sleep(8)
    m.shot("3-coming")
    m.tap(STOP)
    m.until("[update] stopped", at)
    time.sleep(3)
    m.shot("4-stopped")
    Web.pause = 0
    m.tap(GET)
    m.until("version 999.0 is ready", at)
    time.sleep(3)
    m.shot("5-ready")
    m.tap(RESTART)
    m.shot("6-sure")
    assert m.link.state()["menu"], "it doesn't ask"
    x, y = uitest.find_target(m.link.state(), "@PanelItem(1)")
    m.link.run(f"tap {x} {y}")
    m.wait_reset()
    m.restarted("8", m.newer(v))
    assert m.get("ZARUS/" + BIG) == v.files[BIG]
    # It knows that it is the newest now.
    m.on()
    m.says("update wifi", "this is 999.0, newest the same, Idle, to fetch None, failed None")
    m.link.run("settings about")
    m.shot("7-newest")


def asks(m):
    """A firewall that asks: no question by itself, one after a tap, and none for the rest."""
    v = Version(m, 3, "999.0", "8")
    m.on()
    m.says("firewall mode ask", "firewall")
    m.until("the firewall would ask first", limit=150)
    assert not m.link.state()["menu"], "it asks though nobody tapped anything"
    assert not Web.asked, "it looked"
    m.link.run("settings about")
    m.shot("1-says-so")
    m.tap(LOOK)
    end = time.time() + 30
    while not m.link.state()["menu"]:
        assert time.time() < end, "no question"
        time.sleep(0.5)
    m.shot("2-question")
    at = len(m.serial())
    x, y = uitest.find_target(m.link.state(), "@PanelItem(1)")
    m.link.run(f"tap {x} {y}")
    m.until("the list says 999.0", at)
    m.says("firewall", "raw.githubusercontent.com")


def refused(m):
    """Lists and files that aren't what was signed; then a broken connection, which is no reason to stop."""
    m.on()
    m.says("update wifi look", "there is no list yet")
    Version(m, 5, "999.0", "8", by="everyday")
    m.says("update wifi look", "isn't signed for this system")
    v = Version(m, 5, "999.0", "8")
    Web.files["/system.txt"] = v.list.replace(b"999.0", b"998.0", 1)
    m.says("update wifi look", "isn't signed for this system")
    Web.files["/system.txt"] = v.list[:-40]
    m.says("update wifi look", "isn't signed for this system")
    Web.files["/system.txt"] = v.list
    m.says("update wifi look", "number 5; this is")
    time.sleep(1)
    # Another file than the signed one, at two places: the kernel, and one in the middle.
    for at in (1000, len(v.pack) - 5_000_000):
        bad = bytearray(v.pack)
        bad[at] ^= 1
        Web.files["/999.0.pack"] = bytes(bad)
        m.says("update wifi get", "What came is not what was signed")
        time.sleep(3)  # (it says so a moment before it is done)
        m.says("update wifi restart", "The update isn't ready")
    Web.files["/999.0.pack"] = v.pack
    Web.whole = True
    m.says("update wifi get", "doesn't send a part", 120)
    Web.whole = False
    # The line breaks three times; each time it goes on where a whole file had come.
    Web.asked.clear()
    Web.breaks = [2_000_000, 1_000_000, 300_000]
    m.says("update wifi get", "version 999.0 is ready", 180)
    assert len(Web.asked) > 3, Web.asked
    # No list at all, though there was one.
    del Web.files["/system.txt"]
    m.says("update wifi look", "This isn't there any more")
    # An older list than the one before.
    Version(m, 4, "999.1", "8")
    m.says("update wifi look", "older than the one before")
    m.says("update wifi", "newest 999.0, Ready")
    # What was downloaded changed on the drive.
    m.off()
    names = subprocess.run(["mdir", "-b", "-i", m.image, "::/ZARUS/NEXT"], capture_output=True, text=True).stdout.split()
    big = next(n for n in names if len(m.get(n[3:])) == 9_000_000)[3:]
    m.put(big, bytes(9_000_000))
    m.on()
    m.until("didn't read back the same", limit=60)
    m.says("update wifi restart", "The update isn't ready")
    Web.files["/system.txt"] = v.list
    m.says("update wifi get", "version 999.0 is ready")
    m.link.send("run update wifi restart")
    m.wait_reset()
    m.restarted("8", m.newer(v))


def cut(m):
    """The plug pulled while it downloads, and while it is put in place."""
    v = Version(m, 3, "999.0", "8")
    m.on()
    m.says("update wifi look", "the list says 999.0")
    time.sleep(1)
    Web.pause = 0.1
    m.says("update wifi get", "are fetched")
    time.sleep(12)
    m.off()
    Web.pause = 0
    Web.asked.clear()
    m.on()
    time.sleep(8)
    m.says("update wifi get", "version 999.0 is ready", 120)
    assert min(a[1] for a in Web.asked if a[1] is not None) > 0, f"it began again: {Web.asked}"
    for text in ("[update] writing the new kernel", "[update] keeping the running kernel"):
        m.link.send("run update wifi restart")
        m.wait(text, every=0.002)
        m.off()
        m.on()
        m.until("wasn't installed", limit=60)
        time.sleep(6)
        m.says("update wifi", "newest 999.0")
        m.off()
        assert m.get(HELLO) == m.old[HELLO] and m.get(FONT) == m.old[FONT], "not the old files"
        m.on()
        time.sleep(8)
        m.says("update wifi get", "version 999.0 is ready", 120)
    m.link.send("run update wifi restart")
    m.wait_reset()
    m.restarted("8", m.newer(v))


def back(m):
    """A version that doesn't start: the old one again, and it isn't offered a second time."""
    Version(m, 3, "998.0", "5")
    m.on()
    m.says("update wifi look", "the list says 998.0")
    time.sleep(1)
    m.says("update wifi get", "version 998.0 is ready")
    m.link.send("run update wifi restart")
    m.wait_reset()
    for _ in range(2):
        m.on(desktop=False)
        m.wait_reset()
    m.on()
    m.until("version 998.0 didn't start: it isn't offered again", limit=60)
    m.link.run("settings about")
    m.shot("went-back")
    m.says("update wifi look", "the list says 998.0")
    m.says("update wifi", "newest the same, Idle, to fetch None, failed Some(\"998.0\")")
    time.sleep(3)
    m.check("A", m.old, "after going back")
    # The next one is offered as usual.
    v = Version(m, 4, "999.0", "8")
    m.on()
    m.says("update wifi look", "the list says 999.0")
    time.sleep(1)
    m.shot("next")
    m.says("update wifi get", "version 999.0 is ready")
    m.link.send("run update wifi restart")
    m.wait_reset()
    m.restarted("8", m.newer(v))


def night(m):
    """By itself: looks, downloads, restarts without the tune, and sleeps again."""
    v = Version(m, 3, "999.0", "8")
    m.on()
    m.link.send("run update wifi night")
    m.wait_reset()
    assert b"quiet-start=1" in m.get("PREFS.TXT")
    m.on()
    m.until("this build works", limit=60)
    m.until("back to sleep", limit=60)
    m.until("power: going to sleep", limit=10)
    m.never("Start-up tune: sound chip ready")
    time.sleep(3)
    m.check("B", m.newer(v), "after the night")
    assert b"quiet-start" not in m.get("PREFS.TXT")


CASES = {"page": page, "refused": refused, "cut": cut, "back": back, "night": night, "asks": asks}


def main():
    args = sys.argv[1:]
    if args[:1] == ["--one"]:
        m = Machine(args[1])
        try:
            CASES[args[1]](m)
        except (AssertionError, TimeoutError) as e:
            print(f"start {m.starts}: {e}")
            if m.qemu:
                print("\n".join(m.serial().splitlines()[-25:]))
            return 1
        finally:
            m.off()
        for f in os.listdir(m.out):
            if f.endswith(".img"):
                os.remove(os.path.join(m.out, f))
        return 0
    jobs = int(args.pop(args.index("--jobs") + 1)) if "--jobs" in args else 3
    if "--no-build" not in args:
        subprocess.run(["cargo", "build", "--release", "--features", "dev-console"], cwd=ROOT, check=True)
    subprocess.run(["cargo", "build", "-q", "--release", "--features", "sign", "--target", "x86_64-unknown-linux-gnu"], cwd=ZLIST, check=True)
    names = [a for a in args if not a.startswith("--")] or list(CASES)
    return updatetest.run_cases(__file__, OUT, names, jobs, "update over the internet")


if __name__ == "__main__":
    sys.exit(main())
