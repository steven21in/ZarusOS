#!/usr/bin/env python3
r"""Update test for Zarus OS (src/safeupdate.rs, apps/starter): updates that work, updates
that don't and updates cut off half-way, each on its own emulated USB stick. After every
one the right version must start, with the files that belong to it. Also: starts with a
driver that is slow or crashes.

    python3 tools/updatetest.py [--no-build] [--jobs N] [CASE...]     (Linux only)

Needs what tools/uitest.py needs, with mtools and dosfstools. Broken kernels are the
normal one with the last letter of LZ-TEST-FAULT=0 changed. QEMU ends whenever the
machine resets, so every start is a run of its own here. Logs: target/updatetest/CASE/.
"""

import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import time
import zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import zarus  # noqa: E402
import uitest  # noqa: E402

OUT = os.path.join(ROOT, "target", "updatetest")
STARTER = os.path.join(ROOT, "apps", "bin", "starter.efi")
PORT = 16680
BOOT = "EFI/BOOT/BOOTX64.EFI"
A, B, STATE = "ZARUS/KERNELA.EFI", "ZARUS/KERNELB.EFI", "ZARUS/START.TXT"
# Two system files an update changes: one the kernel holds in memory, one in a folder.
HELLO, FONT = "ZARUS/HELLO.EXE", "ZARUS/FONTS/SOFT.BIN"

FIRST = "first start of this build"
WORKS = "this build works"
WENT_BACK = "went back to this one"
UP = "Zarus OS is ready"


def read(path):
    with open(path, "rb") as f:
        return f.read()


def kernel(fault):
    """The kernel with a fault built in ('0' and '9': none, but not the same file)."""
    data = read(uitest.KERNEL)
    mark = b"LZ-TEST-FAULT="
    assert data.count(mark) == 1, "the kernel has no place for a fault"
    at = data.index(mark) + len(mark)
    return data[:at] + fault.encode() + data[at + 1:]


def make_ssd(stick, path):
    """An internal drive as on the Surface: Windows' start partition and a partition of its
    data, then ours with what is on `stick`. Returns where ours starts, in bytes."""
    esp = path + ".esp"
    with open(esp, "wb") as f:
        f.truncate(40 << 20)
    subprocess.run(["mkfs.vfat", "-F", "32", "-s", "1", "-n", "SYSTEM", esp], check=True, stdout=subprocess.DEVNULL)
    subprocess.run(["mmd", "-i", esp, "::/EFI", "::/EFI/Microsoft"], check=True)
    windows = os.urandom(8 << 20)
    parts = [("c12a7328f81f11d2ba4b00a0c93ec93b", read(esp)), ("ebd0a0a2b9e5443387c068b6b72699c7", windows), ("c12a7328f81f11d2ba4b00a0c93ec93b", read(stick))]
    os.remove(esp)

    def guid(h):
        b = bytes.fromhex(h)
        return b[3::-1] + b[5:3:-1] + b[7:5:-1] + b[8:]

    table, at, starts = b"", 2048, []
    for kind, data in parts:
        starts.append(at)
        end = at + len(data) // 512 - 1
        table += guid(kind) + os.urandom(16) + struct.pack("<QQQ", at, end, 0) + bytes(72)
        at = (end + 2048) // 2048 * 2048
    table = table.ljust(128 * 128, b"\0")
    last, disk = at + 2047, os.urandom(16)

    def header(here, other, entries):
        h = struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 0x10000, 92, 0, 0, here, other, 34, last - 33, disk, entries, 128, 128, zlib.crc32(table))
        return (h[:16] + struct.pack("<I", zlib.crc32(h)) + h[20:]).ljust(512, b"\0")

    with open(path, "wb") as f:
        f.truncate((last + 1) * 512)
        f.write(bytes(446) + struct.pack("<8B2I", 0, 0, 2, 0, 0xEE, 255, 255, 255, 1, last) + bytes(48) + b"\x55\xAA" + header(1, last, 2) + table)
        for start, (_, data) in zip(starts, parts):
            f.seek(start * 512)
            f.write(data)
        f.seek((last - 32) * 512)
        f.write(table + header(last, 1, last - 32))
    return starts[-1] * 512


class Machine:
    STICK = ()  # its size and clusters, if not uitest's own

    def __init__(self, name):
        self.out = uitest.OUT = os.path.join(OUT, name)
        shutil.rmtree(self.out, ignore_errors=True)
        os.makedirs(self.out)
        self.image = os.path.join(self.out, "stick.img")
        self.drive = uitest.make_stick(self.image, 600, ("-s", "8")) if name in ("swap", "big-files") else uitest.make_stick(self.image, *self.STICK)
        self.others = None
        if name.startswith("ssd"):
            subprocess.run(["mlabel", "-i", self.image, "::ZARUSOS"], check=True)
            self.disk = os.path.join(self.out, "ssd.img")
            self.offset, self.size = make_ssd(self.image, self.disk), os.path.getsize(self.image)
            os.remove(self.image)
            self.image = f"{self.disk}@@{self.offset}"
            self.others = self.outside()
            self.drive = ["-drive", f"if=none,id=ssd,format=raw,file={self.disk}", "-device", "nvme,drive=ssd,serial=1,bootindex=0"]
        uitest.make_stick = lambda *_: self.drive  # every later start uses the same one
        self.old = {f: self.get(f) for f in (HELLO, FONT)}
        self.new = {f: d[:-1] + bytes([d[-1] ^ 1]) for f, d in self.old.items()}
        self.starts = 0
        self.qemu = None

    def outside(self):
        """Everything on the internal drive that isn't ours."""
        d = read(self.disk)
        return zlib.crc32(d[:self.offset]), zlib.crc32(d[self.offset + self.size:])

    # ---- the stick, while the machine is off ----

    def get(self, name):
        r = subprocess.run(["mtype", "-i", self.image, "::/" + name], capture_output=True)
        return r.stdout if r.returncode == 0 else None

    def put(self, name, data):
        tmp = os.path.join(self.out, "put.tmp")
        with open(tmp, "wb") as f:
            f.write(data)
        folder = os.path.dirname(name)
        subprocess.run(["mmd", "-D", "s", "-i", self.image, "::/" + folder], capture_output=True)
        subprocess.run(["mcopy", "-o", "-i", self.image, tmp, "::/" + name], check=True)

    def two_kernels(self, b, state, new_files=True):
        """The stick as an update leaves it: A runs, B is new."""
        self.put(BOOT, read(STARTER))
        self.put(A, kernel("0"))
        self.put(B, b)
        self.put(STATE, state_line("A", *state))
        if new_files:
            subprocess.run(["mmd", "-i", self.image, "::/ZARUS/OLD", "::/ZARUS/OLD/FONTS"], check=True)
            for f in (HELLO, FONT):
                self.put(f.replace("ZARUS/", "ZARUS/OLD/"), self.old[f])
                self.put(f, self.new[f])

    def check(self, good, files, what):
        """After it all: this kernel starts, with these files, nothing left over."""
        self.off()
        state = self.get(STATE)
        assert state == state_line(good, "idle", 0), f"{what}: START.TXT is {state}"
        for f in (HELLO, FONT):
            assert self.get(f) == files[f], f"{what}: {f} is the wrong one"
        left = subprocess.run(["mdir", "-i", self.image, "::/ZARUS/OLD"], capture_output=True)
        assert left.returncode != 0, f"{what}: \\ZARUS\\OLD is still there"
        image = self.image
        if self.others:
            assert self.outside() == self.others, f"{what}: something outside our partition changed"
            image = os.path.join(self.out, "ours.img")
            with open(self.disk, "rb") as f, open(image, "wb") as to:
                f.seek(self.offset)
                to.write(f.read(self.size))
        r = subprocess.run(["fsck.vfat", "-n", image], capture_output=True, text=True)
        # (A power cut may leave space given to no file, and the second FAT behind the first,
        # which is the one Zarus OS, the firmware and Windows go by. fsck goes on with it too.)
        bad = [ln for ln in r.stdout.splitlines() if any(w in ln.lower() for w in ("cross", "shared", "bad", "wrong", "beyond", "size is", "loop"))]
        assert not bad, f"{what}: the file system is damaged: {bad}"

    # ---- the machine ----

    def on(self, tftp=None):
        self.starts += 1
        self.qemu = uitest.Qemu(PORT, zarus.LOG_PORT, False, tftp)

    def off(self):
        """Pull the plug."""
        if self.qemu:
            self.qemu.proc.kill()
            self.qemu.proc.wait()
            shutil.copy(os.path.join(self.out, "serial.log"), os.path.join(self.out, f"start{self.starts}.log"))
            self.qemu = None

    def serial(self):
        return read(os.path.join(self.out, "serial.log")).decode("utf-8", "replace")

    def wait(self, text, limit=240, every=0.1):
        """Until the serial log has `text`."""
        end = time.time() + limit
        while text not in self.serial():
            assert self.qemu.proc.poll() is None, f"it restarted before '{text}'"
            assert time.time() < end, f"no '{text}' within {limit} s"
            time.sleep(every)

    def wait_reset(self, limit=300):
        try:
            self.qemu.proc.wait(limit)
        except subprocess.TimeoutExpired:
            raise AssertionError(f"it didn't restart within {limit} s") from None
        self.off()

    def never(self, text):
        assert text not in self.serial(), f"unexpected '{text}'"

    def update(self, data, starter=True, cut=None, more=None):
        """Send an update to the running system, and pull the plug at log text `cut`."""
        self.off()
        folder = os.path.join(self.out, "tftp")
        os.makedirs(os.path.join(folder, "FONTS"), exist_ok=True)
        files = {"HELLO.EXE": self.new[HELLO], "FONTS/SOFT.BIN": self.new[FONT], **(more or {})}
        if starter:
            files["STARTER.EFI"] = read(STARTER)
        for n, d in [("BOOTX64.EFI", data), *files.items()]:
            os.makedirs(os.path.dirname(os.path.join(folder, n)), exist_ok=True)
            with open(os.path.join(folder, n), "wb") as f:
                f.write(d)
        with open(os.path.join(folder, "SYSFILES.TXT"), "w", newline="\n") as f:
            f.writelines(f"{n} {len(d)} {zlib.crc32(d):08x}\n" for n, d in files.items())
        self.on(folder)
        self.wait(UP)
        link = uitest.Link("127.0.0.1", PORT)
        assert uitest.boot(link, 240) is None, "no desktop"
        link.send("update")
        link.sock.close()
        if cut:
            self.wait(cut, every=0.002)
            self.off()
        else:
            self.wait_reset()


def state_line(good, phase, left):
    return f"LZSTART1 good={good} phase={phase:7} left={left}".ljust(62).encode() + b"\r\n"


# ---- the cases ----

def good(m):
    """A first update moves over to two kernels; one that works stays. The next one crashes with
    the desktop on screen, twice, and is undone."""
    m.put(STATE, b"")
    m.update(kernel("9"))
    assert m.get(BOOT) == read(STARTER), "the starter isn't installed"
    assert m.get(A) == kernel("0") and m.get(B) == kernel("9"), "the kernels aren't where they belong"
    assert m.get(STATE) == state_line("A", "trial", 2)
    assert m.get("ZARUS/OLD/HELLO.EXE") == m.old[HELLO] and m.get(HELLO) == m.new[HELLO]
    m.on()
    m.wait(FIRST)
    m.wait(WORKS)
    time.sleep(3)
    m.check("B", m.new, "after the good update")
    first, m.new = m.new, {f: d[:-1] + bytes([d[-1] ^ 2]) for f, d in m.old.items()}
    m.update(kernel("4"))
    assert m.get(A) == kernel("4") and m.get(B) == kernel("9"), "the running kernel was written over"
    for _ in range(2):
        m.on()
        m.wait("broken on purpose")
        m.wait_reset()
    back(m, "B", first)


def big_files(m):
    """System files the kernel's heap (256 MiB) has no room to hold twice, on 4 KiB clusters
    they don't fill: one that is there already, and one that changed. Reading the first to
    compare it stopped the system (2026-12-30: "memory allocation of 45673472 bytes failed")."""
    same, old = os.urandom(1 << 20) * 90 + b"!", os.urandom(3_000_001)
    new = os.urandom(len(old))
    m.put("ZARUS/GPU/SAME.DLL", same)
    m.put("ZARUS/GPU/CHANGED.DLL", old)
    m.put(STATE, b"")
    m.update(kernel("9"), more={"GPU/SAME.DLL": same, "GPU/CHANGED.DLL": new})
    log = read(os.path.join(m.out, "start1.log")).decode("utf-8", "replace")
    assert "downloading GPU/CHANGED.DLL" in log and "downloading GPU/SAME.DLL" not in log, "the wrong files were sent"
    assert m.get("ZARUS/GPU/CHANGED.DLL") == new and m.get("ZARUS/GPU/SAME.DLL") == same
    assert m.get("ZARUS/OLD/GPU/CHANGED.DLL") == old, "the old one wasn't kept"
    assert m.get("ZARUS/NEW.TMP") is None, "NEW.TMP was left behind"
    m.on()
    m.wait(WORKS)
    time.sleep(3)
    m.check("B", m.new, "after the update with big files")


def back(m, slot="A", files=None):
    m.on()
    m.wait(WENT_BACK)
    m.wait("Software Update: The new version didn't start")
    m.wait(UP)
    m.never(FIRST)
    m.check(slot, files or m.old, "after going back")


def broken(fault, starts):
    def case(m):
        m.two_kernels(kernel(fault), ("trial", 2))
        for _ in range(starts):
            m.on()
            m.wait_reset()
        back(m)
    return case


def damaged(m):
    """The new kernel's file is rubbish: the old one starts in the same start-up."""
    m.two_kernels(b"MZ" + bytes(200_000), ("trial", 2))
    back(m)


def cut_trial(m):
    """The plug is pulled twice while the new version starts (a hang and the power button)."""
    m.two_kernels(kernel("3"), ("trial", 2))
    for _ in range(2):
        m.on()
        m.wait(FIRST)
        m.off()
    back(m)


def restart_proves(m):
    """Restarting it by hand before the 10 seconds are over isn't a failure."""
    m.two_kernels(kernel("9"), ("trial", 1))
    m.on()
    m.wait(UP)
    link = uitest.Link("127.0.0.1", PORT)
    assert uitest.boot(link, 240) is None, "no desktop"
    link.send("reboot")
    link.sock.close()
    m.wait_reset()
    m.on()
    m.wait("started from KERNELB.EFI")
    m.wait(UP)
    time.sleep(3)
    m.check("B", m.new, "after a restart by hand")


def ssd(m):
    """On the internal drive, beside Windows: only our partition may change."""
    m.update(kernel("2"))
    assert m.get(BOOT) == read(STARTER) and m.get(STATE) == state_line("A", "trial", 2)
    for _ in range(2):
        m.on()
        m.wait("on the SSD")
        m.wait(FIRST)
        m.wait_reset()
    back(m)


def no_state(m):
    """START.TXT is gone, and kernel A is damaged: the other one starts."""
    m.two_kernels(kernel("0"), ("idle", 0), new_files=False)
    m.put(STATE, b"?")
    m.put(A, b"MZ" + bytes(1000))
    m.on()
    m.wait(UP)


def no_starter(m):
    """The PC's tools don't know the starter yet: the update goes in as before."""
    subprocess.run(["mdel", "-i", m.image, "::/ZARUS/STARTER.EFI"], check=True)
    m.update(kernel("9"), starter=False)
    assert m.get(BOOT) == kernel("9") and m.get(A) is None
    m.on()
    m.wait(UP)
    m.check("A", m.new, "after an update without the starter")


def cut(text, stays_good="A"):
    def case(m):
        # (The starter is written in a moment: on a fast machine the plug can come too late.)
        before = m.image + ".before"
        shutil.copy(m.image, before)
        for _ in range(8):
            m.update(kernel("9"), cut=text)
            if b"phase=trial" not in (m.get(STATE) or b""):
                break
            print(f"start {m.starts}: the update was complete before the plug was pulled, once more")
            shutil.copy(before, m.image)
        else:
            raise AssertionError(f"never cut off at '{text}'")
        os.remove(before)
        m.on()
        m.wait("the last update was cut off")
        m.wait("Software Update: The last update was cut off")
        m.wait(UP)
        m.check(stays_good, m.old, f"cut off at '{text}'")
    return case


def move_cut(m):
    """Cut off in the middle of moving a file away: two names for the same data."""
    m.two_kernels(kernel("9"), ("writing", 0))
    # OLD\HELLO.EXE's entry copied over HELLO.EXE's (both have short names only).
    with open(m.image, "r+b") as f:
        img = f.read()
        at = find_entries(img, b"HELLO   EXE")
        assert len(at) == 2, at
        old, new = (at if entry_data(img, at[0]) == m.old[HELLO] else at[::-1])
        f.seek(new)
        f.write(img[old:old + 32])
    m.on()
    m.wait("the last update was cut off")
    m.wait("Software Update: The last update was cut off")
    m.wait(UP)
    m.check("A", m.old, "cut off while moving a file")


def find_entries(img, name):
    out, i = [], img.find(name)
    while i >= 0:
        if i % 32 == 0:
            out.append(i)
        i = img.find(name, i + 1)
    return out


def entry_data(img, at):
    """What a FAT32 directory entry points at (its first bytes are enough: no holes in a fresh image)."""
    u16 = lambda o: int.from_bytes(img[o:o + 2], "little")  # noqa: E731
    u32 = lambda o: int.from_bytes(img[o:o + 4], "little")  # noqa: E731
    data = (u16(14) + img[16] * u32(36)) * 512
    first = u16(at + 20) << 16 | u16(at + 26)
    start = data + (first - 2) * img[13] * 512
    return img[start:start + u32(at + 28)]


def swap(m):
    """Not an update, but it needs a stick of its own too (src/swap.rs): when memory is short, what a
    Windows program hasn't touched for a while moves to the swap file, and it runs on with it."""
    m.on()
    m.wait(UP)
    link = uitest.Link("127.0.0.1", PORT)
    assert uitest.boot(link, 240) is None, "no desktop"
    link.run("win wintest")
    m.wait("(SWAP.BIN, encrypted)")
    time.sleep(8)
    moved = lambda: sum(int(n) for n in re.findall(r"swap: moved (\d+) pages", m.serial()))  # noqa: E731
    link.run("swap short 40")
    m.wait("swap: moved")
    assert moved() == 0, "pages moved at the first look, before anybody knew whether they are used"
    end = time.time() + 90
    while moved() < 5000:
        assert time.time() < end, f"only {moved()} pages moved"
        time.sleep(11)
        link.run("swap short 40")
    # Closing it: the program itself answers, with pages read back from the file.
    x, y = uitest.find_target(link.state(), "@WinClose")
    link.run(f"tap {x} {y}")
    time.sleep(2)
    m.qemu.key("ret")  # "Close wintest?" Yes
    end = time.time() + 60
    while any("Windows program" in str(r) for r in link.state()["running"]):
        assert time.time() < end, "the program doesn't answer any more"
        time.sleep(0.5)
    link.run("swap")
    m.wait("pages out,")
    back = re.search(r"pages out, (\d+) back in", m.serial())
    assert int(back[1]) > 0, "nothing was read back"
    m.never("crashed")
    link.sock.close()


def slow_stick(m):
    """A stick as slow to write as a cheap one. While a program writes to it, what else is on USB
    (here the network, on the Surface the Bluetooth keyboard) goes on as if nobody did."""
    m.drive[1] += ",throttling.iops-write=15"
    m.on()
    m.wait(UP)
    link = uitest.Link("127.0.0.1", PORT)
    assert uitest.boot(link, 240) is None, "no desktop"
    link.run("open 0")
    time.sleep(8)
    ask = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)

    def answers(seconds):
        """How long the system takes to answer: the middle one of many tries, in ms."""
        took, end = [], time.time() + seconds
        while time.time() < end:
            since = time.time()
            ask.sendto(b"uistate", ("127.0.0.1", PORT))
            ask.settimeout(8)
            ask.recvfrom(65536)
            took.append((time.time() - since) * 1000)
            ask.settimeout(0.05)  # the rest of it
            try:
                while True:
                    ask.recvfrom(65536)
            except TimeoutError:
                pass
        return sorted(took)[len(took) // 2]

    quiet = answers(5)
    for ch in "cp /zarus/draw.exe /copy.exe\n":
        m.qemu.key("ret" if ch == "\n" else uitest.KEYS.get(ch, ch), 30)
        time.sleep(0.15)
    busy = answers(6)
    end = time.time() + 60
    while (m.get("COPY.EXE") or b"") != m.get("ZARUS/DRAW.EXE"):
        assert time.time() < end, "the copy isn't what was copied"
        time.sleep(2)
    print(f"an answer takes {quiet:.0f} ms, {busy:.0f} ms while the stick writes")
    assert busy < quiet + 25, f"an answer takes {busy:.0f} ms while the stick writes, {quiet:.0f} ms otherwise"
    link.sock.close()


def driver(fault, *then):
    """A driver that comes after the desktop goes wrong (src/drivers.rs): the desktop is there
    all the same, and keeps answering."""
    def case(m):
        m.put("PREFS.TXT", f"driver-test=Bluetooth {fault}\n".encode())
        m.on()
        m.wait(UP)
        assert "Bluetooth  " not in m.serial(), "Bluetooth came before the desktop"
        for text in then:
            m.wait(text)
        m.never("The system has stopped")
        if "usb" not in fault:  # (the test's network adapter is on USB)
            link = uitest.Link("127.0.0.1", PORT)
            assert uitest.boot(link, 240) is None, "no desktop"
            link.run("open 10")
            assert link.state()["view"] == "Files", "the desktop doesn't open Files"
            link.sock.close()
    return case


CASES = {
    "ssd-driver-slow": driver("slow", "still starting after 10000 ms: going on without it", "Bluetooth   no chip found"),
    "ssd-driver-crash": driver("crash", "crashed while starting and stays off", "Bluetooth couldn't start"),
    "ssd-driver-crash-usb": driver("crash-usb", "crashed while starting and stays off", "Bluetooth couldn't start"),
    "good": good,
    "gives-up": broken("1", 0),
    "early-crash": broken("2", 2),
    "hang": broken("3", 2),
    "reset": broken("5", 2),
    "damaged": damaged,
    "ssd": ssd,
    "cut-trial": cut_trial,
    "restart": restart_proves,
    "no-state": no_state,
    "no-starter": no_starter,
    "move-cut": move_cut,
    "cut-files": cut("downloading FONTS/SOFT.BIN"),
    "cut-kernel": cut("writing the new kernel"),
    "cut-starter": cut("installing the starter"),
    "big-files": big_files,
    "swap": swap,
    "slow-stick": slow_stick,
}
try:
    import oldnames  # (not in the public copy)
    CASES.update(oldnames.cases(sys.modules[__name__]))
except ImportError:
    pass


def run_cases(script, out, names, jobs, what):
    """Run `script --one NAME` for each, `jobs` at a time, each with a network of its own."""
    os.makedirs(out, exist_ok=True)
    alone = ["unshare", "-rn", "sh", "-c", 'ip link set lo up && exec "$@"', "sh"]
    waiting, running, failed = names[:], {}, []
    while waiting or running:
        while waiting and len(running) < jobs:
            n = waiting.pop(0)
            log = open(os.path.join(out, n + ".log"), "w+", encoding="utf-8")
            running[n] = (log, time.time(), subprocess.Popen(alone + [sys.executable, os.path.abspath(script), "--one", n], stdout=log, stderr=subprocess.STDOUT))
        for n, (log, since, p) in list(running.items()):
            if p.poll() is None:
                continue
            log.seek(0)
            print(f"  {'FAIL' if p.returncode else 'PASS'}  {n} ({time.time() - since:.0f} s)", flush=True)
            if p.returncode:
                failed.append(n)
                print("        " + log.read().replace("\n", "\n        "), flush=True)
            del running[n]
        time.sleep(0.2)
    print(f"{len(names) - len(failed)} of {len(names)} {what} cases passed")
    return 1 if failed else 0


def main():
    args = sys.argv[1:]
    if args[:1] == ["--one"]:
        m = Machine(args[1])
        try:
            CASES[args[1]](m)
        except AssertionError as e:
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
    jobs = int(args.pop(args.index("--jobs") + 1)) if "--jobs" in args else 3
    if "--no-build" not in args:
        subprocess.run(["cargo", "build", "--release", "--features", "dev-console"], cwd=ROOT, check=True)
    names = [a for a in args if not a.startswith("--")] or list(CASES)
    return run_cases(__file__, OUT, names, jobs, "update")


if __name__ == "__main__":
    sys.exit(main())
