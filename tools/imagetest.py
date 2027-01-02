#!/usr/bin/env python3
r"""Test of the image people write to a USB stick (tools/mkimage.py), and of installing from it
on the internal drive (src/growstick.rs, src/ssdinstall.rs, src/nvme/newpart.rs).

    python3 tools/imagetest.py [--no-build] [--jobs N] [CASE...]     (Linux only)
    python3 tools/imagetest.py --dev installs    only with the kernel tools/uitest.py built
                                                 (part of its full run)

Every case has its own emulated stick, and most an internal drive with Windows' partitions
on it, which must be the same to the last byte afterwards. Needs what tools/updatetest.py
needs, sgdisk (gdisk; --dev does without) and xorriso (`copied`). Pictures and logs: target/imagetest/CASE/. The kernel is the one with
the development console (the tests talk to it); `real` starts the one people get.
"""

import os
import re
import shutil
import struct
import subprocess
import sys
import time
import zipfile
import zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import zarus  # noqa: E402
import mkimage  # noqa: E402
import uitest  # noqa: E402
import updatetest  # noqa: E402

OUT = os.path.join(ROOT, "target", "imagetest")
IMAGE, REAL = os.path.join(OUT, "test.iso"), os.path.join(OUT, "real.iso")
PORT = 16690
GB = 1 << 30
UP = updatetest.UP
SYSTEM, DATA, RECOVERY = "c12a7328f81f11d2ba4b00a0c93ec93b", "ebd0a0a2b9e5443387c068b6b72699c7", "de94bba406d14d40a16abfd50179d6ac"
read = updatetest.read


def guid(h):
    b = bytes.fromhex(h)
    return b[3::-1] + b[5:3:-1] + b[7:5:-1] + b[8:]


class Drive:
    """An internal drive like a Surface Go's: Windows' start partition, C:, `free` bytes that
    no partition uses, and the recovery partition at the end."""

    def __init__(self, path, free):
        self.path = path
        self.parts = []  # (first block, blocks, crc of what is in it)
        table, at = b"", 2048
        with open(path, "wb") as f:
            for name, kind, size, gap in (("EFI system partition", SYSTEM, 40 << 20, 0), ("Basic data partition", DATA, 24 << 20, free), ("Recovery", RECOVERY, 8 << 20, 0)):
                data = os.urandom(size)
                f.seek(at * 512)
                f.write(data)
                n = size // 512
                self.parts.append((at, n, zlib.crc32(data)))
                table += guid(kind) + os.urandom(16) + struct.pack("<QQQ", at, at + n - 1, 0) + name.encode("utf-16le").ljust(72, b"\0")
                at += n + gap // 512
            table = table.ljust(128 * 128, b"\0")
            self.last, disk = at + 2047, os.urandom(16)

            def header(here, other, entries):
                h = struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 0x10000, 92, 0, 0, here, other, 34, self.last - 33, disk, entries, 128, 128, zlib.crc32(table))
                return (h[:16] + struct.pack("<I", zlib.crc32(h)) + h[20:]).ljust(512, b"\0")

            f.truncate((self.last + 1) * 512)
            f.seek(0)
            f.write(bytes(446) + struct.pack("<8B2I", 0, 0, 2, 0, 0xEE, 255, 255, 255, 1, self.last) + bytes(48) + b"\x55\xAA" + header(1, self.last, 2) + table)
            f.seek((self.last - 32) * 512)
            f.write(table + header(self.last, 1, self.last - 32))
        self.table = table

    def blocks(self, at, n):
        with open(self.path, "rb") as f:
            f.seek(at * 512)
            return f.read(n * 512)

    def put(self, at, data):
        with open(self.path, "r+b") as f:
            f.seek(at * 512)
            f.write(data)

    def tables(self):
        """The four pieces, in the order an install writes them (backup first)."""
        return [(at, self.blocks(at, n)) for at, n in ((self.last - 32, 32), (self.last, 1), (2, 32), (1, 1))]

    def ours(self):
        """(first block, blocks) of our partition, or None."""
        e = self.blocks(2, 32)[3 * 128:4 * 128]
        first, last = struct.unpack("<QQ", e[32:48])
        return (first, last + 1 - first) if first else None

    def check(self, installed=True, cut=False):
        """Windows' partitions and their entries are what they were; the tables are sound."""
        for at, n, crc in self.parts:
            assert zlib.crc32(self.blocks(at, n)) == crc, f"the partition at block {at} changed"
        for at, piece in ((2, "main"), (self.last - 32, "backup")):
            assert self.blocks(at, 32)[:384] == self.table[:384], f"Windows' entries changed in the {piece} table"
        for at, other, entries in ((1, self.last, 2), (self.last, 1, self.last - 32)):
            h = self.blocks(at, 1)
            crc, here, there, first = *struct.unpack("<I", h[16:20]), *struct.unpack("<QQ", h[24:40]), *struct.unpack("<Q", h[72:80])
            assert h[:8] == b"EFI PART" and (here, there, first) == (at, other, entries), f"the table's header at block {at} is wrong"
            assert zlib.crc32(h[:16] + bytes(4) + h[20:92]) == crc, f"the header's checksum at block {at} is wrong"
            assert zlib.crc32(self.blocks(entries, 32)) == struct.unpack("<I", h[88:92])[0], f"the entries' checksum at block {at} is wrong"
        if shutil.which("sgdisk"):
            r = subprocess.run(["sgdisk", "-v", self.path], capture_output=True, text=True)
            assert "No problems found" in r.stdout, f"sgdisk: {r.stdout}{r.stderr}"
        ours = self.ours()
        if not installed:
            assert ours is None and self.blocks(2, 32) == self.table, "the partition table changed"
            return
        assert ours, "no partition of ours"
        end = [p[0] for p in self.parts if p[0] > ours[0]][0]
        assert ours[0] >= self.parts[1][0] + self.parts[1][1] and ours[0] + ours[1] <= end, "our partition isn't in the free space"
        # Copied out with its holes, to look at the file system.
        copy = self.path + ".ours"
        subprocess.run(["dd", f"if={self.path}", f"of={copy}", "bs=1M", f"skip={ours[0] // 2048}", f"count={ours[1] // 2048}", "conv=sparse", "status=none"], check=True)
        fsck(copy, cut)
        os.remove(copy)


def fsck(image, cut=False):
    """Sound. A power cut may leave space given to no file; that harms nothing."""
    r = subprocess.run(["fsck.vfat", "-n", image], capture_output=True, text=True)
    left = [x for x in r.stdout.splitlines()[1:] if x and not x.startswith(("Reclaimed", "Free cluster summary", "Leaving", image))]
    assert r.returncode == 0 or cut and not left, f"fsck: {r.stdout}{r.stderr}"


def part_name(image, start, name):
    r = subprocess.run(["mtype", "-i", f"{image}@@{start * 512}", "::/" + name], capture_output=True)
    return r.stdout if r.returncode == 0 else None


class Machine:
    def __init__(self, name, image=IMAGE, stick=8 * GB, free=None):
        self.out = uitest.OUT = os.path.join(OUT, name)
        shutil.rmtree(self.out, ignore_errors=True)
        os.makedirs(self.out)
        self.stick = os.path.join(self.out, "stick.img")
        shutil.copy(image, self.stick)
        os.truncate(self.stick, stick)
        self.ssd = Drive(os.path.join(self.out, "ssd.img"), free) if free is not None else None
        self.starts, self.shots, self.qemu, self.link = 0, 0, None, None
        self.code, vars_ = uitest.find_ovmf()
        self.vars = os.path.join(self.out, "vars.fd")  # the firmware's memory, kept
        self.new_vars = vars_
        self.forget()
        uitest.find_ovmf = lambda: (self.code, self.vars)

    def on(self, stick=True, wait=True):
        # The stick comes first unless the firmware was told otherwise (BootNext, or our entry).
        args = []
        if stick:
            args += ["-drive", f"if=none,id=stick,format=raw,file={self.stick}", "-device", "usb-storage,bus=xhci.0,drive=stick"]
        if self.ssd:
            args += ["-drive", f"if=none,id=ssd,format=raw,file={self.ssd.path}", "-device", "nvme,drive=ssd,serial=1"]
        uitest.make_stick = lambda *_: args
        self.starts += 1
        self.qemu = uitest.Qemu(PORT, zarus.LOG_PORT, False)
        if wait:
            self.wait(UP)
            self.link = uitest.Link("127.0.0.1", PORT)
            why = uitest.boot(self.link, 240)
            assert why is None, why
            if "first start from this stick" in self.serial():
                self.wait("[stick] said welcome")

    def off(self):
        if self.link:
            self.link.sock.close()
            self.link = None
        if self.qemu:
            self.qemu.proc.kill()
            self.qemu.proc.wait()
            shutil.copy(os.path.join(self.out, "serial.log"), os.path.join(self.out, f"start{self.starts}.log"))
            shutil.copy(os.path.join(self.out, "ovmf_vars.fd"), self.vars)
            self.qemu = None

    def rest(self, quiet=3, limit=60):
        """Until nothing has been written to the stick for `quiet` seconds."""
        end = time.time() + limit
        while time.time() - os.stat(self.stick).st_mtime < quiet:
            assert time.time() < end, f"the stick is written to without a pause of {quiet} s"
            time.sleep(0.2)

    def forget(self):
        """The firmware as new: it starts from the stick, as when somebody picks that by hand."""
        shutil.copy(self.new_vars, self.vars)

    def pick_stick(self):
        """After an install: the firmware's next start is from the stick all the same, as when
        Volume Down is held, and keeps our entry. (BootNext gets the stick's number.)"""
        d = bytearray(read(self.vars))
        found = {}
        for m in re.finditer(rb"\xAA\x55\x3F", d):  # (only those not deleted)
            names, size = struct.unpack_from("<II", d, m.start() + 36)
            name = d[m.start() + 60:m.start() + 60 + names].decode("utf-16-le", "replace").strip("\0")
            found[name] = (m.start() + 60 + names, size)
        value = lambda n: d[found[n][0]:sum(found[n])]  # noqa: E731
        usb = next(n for n in found if re.fullmatch("Boot[0-9A-F]{4}", n) and "USB".encode("utf-16-le") in value(n))
        assert "BootNext" in found, "the install asked for no start from the SSD"
        struct.pack_into("<H", d, found["BootNext"][0], int(usb[4:], 16))
        with open(self.vars, "wb") as f:
            f.write(d)

    def serial(self):
        return read(os.path.join(self.out, "serial.log")).decode("utf-8", "replace")

    def wait(self, text, limit=300, every=0.1):
        end = time.time() + limit
        while text not in self.serial():
            assert self.qemu.proc.poll() is None, f"it stopped before '{text}'"
            assert time.time() < end, f"no '{text}' within {limit} s"
            time.sleep(every)

    def tap(self, what):
        x, y = uitest.find_target(self.link.state(), what)
        self.link.run(f"tap {x} {y}")
        time.sleep(0.8)

    def shot(self, name):
        self.shots += 1
        self.qemu.screenshot(os.path.join(self.out, "tmp.ppm")).save_png(os.path.join(self.out, f"{self.shots}-{name}.png"))

    def page(self):
        """Settings > Storage > Partitions."""
        self.link.run("uitest reset")
        self.tap("@Dock:Settings")
        self.tap("@Set(9)")
        self.tap("@Set(20001)")
        time.sleep(4)

    def there(self, target):
        return any(t["name"] == target for t in self.link.state()["targets"])

    def offered(self):
        return self.there("Set(20720)")

    def install(self, until="Installed on the SSD", every=0.1):
        self.page()
        self.shot("offer")
        self.tap("@Set(20720)")
        self.shot("question")
        self.tap("@PanelItem(1)")
        if until == "Installed on the SSD":
            time.sleep(4)
            self.shot("working")
        self.wait(until, 600, every)
        if until == "Installed on the SSD":
            end = time.time() + 60
            while not self.there("Set(20721)"):
                assert time.time() < end, "no Restart button after the install"
                time.sleep(1)
            self.shot("done")

    def remove(self, until="ssd remove: done", every=0.1):
        """Started from the stick: the page's Remove..., and its question."""
        self.page()
        self.shot("offer-remove")
        self.tap("@Set(20722)")
        self.shot("question")
        self.tap("@PanelItem(1)")
        self.wait(until, 120, every)
        if until == "ssd remove: done":
            time.sleep(3)
            self.shot("removed")

    def from_ssd(self):
        """The stick is out: it starts from the internal drive, with the settings."""
        self.on(stick=False)
        assert "\n[stick]" not in self.serial() and self.link.state(), "not from the SSD"
        self.page()
        assert not self.offered(), "it offers to install though it runs from the SSD"
        assert not self.there("Set(20722)"), "it offers to delete what it runs from"
        self.shot("from-ssd")
        self.wait("swap: ")  # (made once Settings runs; switched off meanwhile, its clusters belong to no file yet)


# ---- the cases ----

def grows(m):
    """The first start uses the whole stick, once, and settings stay."""
    m.on()
    m.wait("first start from this stick: 8 GB")
    m.wait("[stick] said welcome")
    time.sleep(1)
    m.shot("welcome")
    m.tap("@PanelItem(1)")
    time.sleep(2)
    assert m.link.state()["view"] == "Settings", "Show Me doesn't open Settings"
    m.shot("show-me")
    m.link.run("wallpaper Aurora")
    time.sleep(2)
    m.wait("swap: ")
    m.rest()  # (a stick unplugged while a file is made has two different tables)
    m.off()
    start, size = struct.unpack("<II", read_at(m.stick, 454, 8))
    assert size * 512 > 7.9 * GB, f"the partition has {size} blocks"
    part = m.stick + ".part"
    subprocess.run(["dd", f"if={m.stick}", f"of={part}", "bs=1M", f"skip={start // 2048}", f"count={size // 2048}", "conv=sparse", "status=none"], check=True)
    fsck(part)
    os.remove(part)
    m.on()
    assert "first start from this stick" not in m.serial(), "it grew twice"
    m.shot("kept")
    prefs = part_name(m.stick, start, "PREFS.TXT")
    assert prefs and b"wallpaper=2" in prefs.replace(b" ", b""), f"the wallpaper chosen is gone: {prefs}"


def read_at(path, at, n):
    with open(path, "rb") as f:
        f.seek(at)
        return f.read(n)


def copied(m):
    """Rufus' other way: the files copied out of the image onto a FAT32 stick of its own."""
    files = os.path.join(m.out, "files")
    subprocess.run(["xorriso", "-osirrox", "on", "-indev", IMAGE, "-extract", "/", files], check=True, capture_output=True)
    subprocess.run(["chmod", "-R", "u+w", files], check=True)
    os.remove(m.stick)
    subprocess.run(["mkfs.vfat", "-C", "-F", "32", "-n", "ZARUSOS", m.stick, str(4 << 20)], check=True, capture_output=True)
    subprocess.run(["mcopy", "-s", "-i", m.stick, *(os.path.join(files, n) for n in os.listdir(files)), "::/"], check=True)
    shutil.rmtree(files)
    m.on()
    m.install()
    m.off()
    m.ssd.check()
    m.from_ssd()


def unpacked(m):
    """A newer version unpacked onto a stick in use (mkimage.py --update): settings, files and
    apps stay, also when the stick has had an update over Wi-Fi and so keeps two kernels."""
    files = mkimage.contents(uitest.KERNEL)
    update = os.path.join(m.out, "files")
    with zipfile.ZipFile(mkimage.pack_update(os.path.join(m.out, "new.iso"), files)) as z:
        z.extractall(update)
    m.on()
    m.link.run("wallpaper Aurora")
    time.sleep(2)
    m.rest()
    m.off()
    start = struct.unpack("<I", read_at(m.stick, 454, 4))[0]
    at = f"{m.stick}@@{start * 512}"
    own = os.path.join(m.out, "own.bin")

    def put(data, to):
        with open(own, "wb") as f:
            f.write(data)
        subprocess.run(["mcopy", "-o", "-i", at, own, to], check=True)

    mine = os.urandom(3 << 20)
    subprocess.run(["mmd", "-i", at, "::/ZARUS/APPS", "::/ZARUS/APPS/MINE-1"], check=True)
    put(mine, "::/ZARUS/APPS/MINE-1/PART.BIN")
    put(mine, "::/MINE.BIN")
    for after_wifi in (False, True):
        if after_wifi:
            # What an update over Wi-Fi leaves: the small starter, and the kernel it picks.
            put(files["EFI/BOOT/BOOTX64.EFI"], "::/ZARUS/KERNELA.EFI")
            put(read(os.path.join(ROOT, "apps", "bin", "starter.efi")), "::/EFI/BOOT/BOOTX64.EFI")
            put(b"LZSTART1 good=A phase=idle    left=0".ljust(62) + b"\r\n", "::/ZARUS/START.TXT")
            m.on()
            assert "started from KERNELA.EFI" in m.serial(), "not started by the starter"
            m.rest()
            m.off()
        put(b"an older one", "::/ZARUS/DRAW.EXE")
        subprocess.run(["mcopy", "-s", "-o", "-i", at, *(os.path.join(update, n) for n in os.listdir(update)), "::/"], check=True)
        m.on()
        log = m.serial()
        assert "first start from this stick" not in log and "started from KERNELA.EFI" not in log, "not the kernel that was unpacked"
        m.shot("kept")
        m.rest()
        m.off()
        prefs = part_name(m.stick, start, "PREFS.TXT")
        assert prefs and b"wallpaper=2" in prefs.replace(b" ", b""), f"the wallpaper chosen is gone: {prefs}"
        for path, want in (("ZARUS/APPS/MINE-1/PART.BIN", mine), ("MINE.BIN", mine), ("ZARUS/DRAW.EXE", files["ZARUS/DRAW.EXE"])):
            got = subprocess.run(["mcopy", "-i", at, f"::/{path}", "-"], check=True, capture_output=True).stdout
            assert got == want, f"{path} isn't what it should be"
    shutil.rmtree(update)


def small_stick(m):
    """A stick hardly bigger than the image: it starts all the same."""
    m.on()
    m.off()


def installs(m):
    m.on()
    m.install()
    m.off()
    m.ssd.check()
    m.from_ssd()
    m.off()
    m.ssd.check()


def again(m):
    """Installing over ours keeps the files on it."""
    m.on()
    m.install()
    m.off()
    first = m.ssd.ours()[0]
    note = os.path.join(m.out, "note.txt")
    with open(note, "w") as f:
        f.write("mine")
    subprocess.run(["mcopy", "-i", f"{m.ssd.path}@@{first * 512}", note, "::/NOTE.TXT"], check=True)
    # The firmware goes on to the SSD: forget that, as when the stick is picked by hand.
    m.forget()
    m.on()
    m.install()
    m.off()
    m.ssd.check()
    assert part_name(m.ssd.path, first, "NOTE.TXT") == b"mine", "a file on the SSD is gone"
    assert m.ssd.ours()[0] == first, "a second partition"


def refuses(m, change=None):
    """No install is offered, and nothing is written."""
    m.on()
    m.page()
    assert not m.offered(), "it offers to install"
    m.shot("refused")
    m.link.run("ssd install", 60)
    m.off()


def no_room(m):
    refuses(m)
    m.ssd.check(installed=False)


def no_ssd(m):
    refuses(m)


def damaged(m):
    """A table whose two copies don't agree about Windows' partitions: hands off. (The firmware
    of the emulator would mend a copy with a wrong checksum, so both are right in themselves.)"""
    at, h = m.ssd.last, bytearray(m.ssd.blocks(m.ssd.last, 1))
    table = bytearray(m.ssd.table)
    table[2 * 128 + 56:2 * 128 + 58] = b"X\0"
    h[88:92] = struct.pack("<I", zlib.crc32(table))
    h[16:20] = bytes(4)
    h[16:20] = struct.pack("<I", zlib.crc32(h[:92]))
    m.ssd.put(at - 32, table)
    m.ssd.put(at, h)
    was = m.ssd.tables()
    refuses(m)
    assert m.ssd.tables() == was, "the partition tables changed"


def cut_table(m):
    """The power goes between the pieces of the partition table: every start after it goes on to
    a sound install."""
    old = m.ssd.tables()
    m.on()
    m.install("nvme: new partition", 0.002)
    m.off()
    new = m.ssd.tables()
    whole = m.ssd.path + ".cut"
    os.rename(m.ssd.path, whole)
    for n in range(1, 4):
        subprocess.run(["cp", "--sparse=always", whole, m.ssd.path], check=True)
        for (at, data) in old[n:]:
            m.ssd.put(at, data)
        assert m.ssd.tables() == new[:n] + old[n:]
        m.forget()
        m.on()
        m.install()
        m.off()
        m.ssd.check(cut=True)


def removes(m):
    """Off the SSD again with the button: Windows' partitions, and both tables, are what they
    were before the install, and the firmware's entry is gone. Then it can be installed anew."""
    m.on()
    m.install()
    m.off()
    m.pick_stick()
    m.on()
    m.page()
    m.tap("@Set(20722)")
    m.tap("@PanelItem(0)")  # Cancel
    time.sleep(1)
    assert m.ssd.ours(), "deleted though the question was cancelled"
    m.remove()
    assert re.search(r"firmware entry Boot[0-9A-F]{4} removed", m.serial()), "the firmware's entry stays"
    assert not m.there("Set(20722)"), "it offers to remove what is gone"
    m.off()
    m.ssd.check(installed=False)
    m.on()
    m.install()
    m.off()
    m.ssd.check()


def cut_remove(m):
    """The power goes between the pieces of the partition table while it is removed: Windows'
    entries stay in both, and the next start goes on to a sound state."""
    m.on()
    m.install()
    m.off()
    main_first = lambda t: [t[2], t[3], t[0], t[1]]  # noqa: E731
    old = main_first(m.ssd.tables())
    m.forget()
    m.on()
    m.remove()
    m.off()
    m.ssd.check(installed=False)
    new = main_first(m.ssd.tables())
    whole = m.ssd.path + ".cut"
    os.rename(m.ssd.path, whole)
    for n in range(1, 4):
        subprocess.run(["cp", "--sparse=always", whole, m.ssd.path], check=True)
        for (at, data) in old[n:]:
            m.ssd.put(at, data)
        m.forget()
        m.on()
        m.page()
        if m.there("Set(20722)"):
            m.remove()
            m.off()
            m.ssd.check(installed=False)
        else:
            # (As good as gone: what is left is mended by the next install.)
            m.install()
            m.off()
            m.ssd.check()


def cut_copy(m):
    """The power goes while files are copied: installing again makes it whole."""
    m.on()
    m.install("ssd install: copying zarus", 0.002)
    time.sleep(1.5)
    m.off()
    m.on()
    m.install()
    m.off()
    m.ssd.check(cut=True)
    m.from_ssd()


def real(m):
    """The kernel people get: it starts, and nobody can talk to it over the network."""
    m.on(wait=False)
    m.wait(UP)
    m.wait("[stick] said welcome")
    time.sleep(2)
    m.shot("first-start")
    link = uitest.Link("127.0.0.1", PORT)
    assert not link.connect(6), "the development console answers"
    link.sock.close()


CASES = {
    "grows": (grows, {}),
    "small-stick": (small_stick, {"stick": 640 << 20}),
    "copied": (copied, {"free": 13 * GB}),
    "unpacked": (unpacked, {}),
    "installs": (installs, {"free": 16 * GB}),
    "again": (again, {"free": 16 * GB}),
    "no-room": (no_room, {"free": 5 * GB}),
    "no-ssd": (no_ssd, {}),
    "damaged": (damaged, {"free": 16 * GB}),
    "cut-table": (cut_table, {"free": 16 * GB}),
    "removes": (removes, {"free": 16 * GB}),
    "cut-remove": (cut_remove, {"free": 16 * GB}),
    "cut-copy": (cut_copy, {"free": 16 * GB}),
    "real": (real, {"image": REAL}),
}


def main():
    args = sys.argv[1:]
    if args[:1] == ["--one"]:
        case, how = CASES[args[1]]
        m = Machine(args[1], **how)
        try:
            case(m)
        except (AssertionError, TimeoutError) as e:
            print(f"start {m.starts}: {e}")
            if m.qemu:
                m.shot("failed")
                print("\n".join(m.serial().splitlines()[-15:]))
            return 1
        finally:
            m.off()
            for f in os.listdir(m.out):
                if ".img" in f:
                    os.remove(os.path.join(m.out, f))
        return 0
    jobs = int(args.pop(args.index("--jobs") + 1)) if "--jobs" in args else 3
    names = [a for a in args if not a.startswith("--")] or list(CASES)
    os.makedirs(OUT, exist_ok=True)
    if "--dev" in args:
        mkimage.make(IMAGE, mkimage.contents(uitest.KERNEL))
        return updatetest.run_cases(__file__, OUT, names, jobs, "image")
    assert shutil.which("sgdisk"), "sgdisk is missing (apt install gdisk)"
    if "--no-build" not in args:
        subprocess.run(["cargo", "build", "--release", "--features", "dev-console"], cwd=ROOT, check=True)
        mkimage.build()
    if "--same-image" not in args:  # (else: the ones of the last run)
        files = mkimage.contents()
        mkimage.make(REAL, files)
        files["EFI/BOOT/BOOTX64.EFI"] = read(uitest.KERNEL)
        mkimage.make(IMAGE, files)
    return updatetest.run_cases(__file__, OUT, names, jobs, "image")


if __name__ == "__main__":
    sys.exit(main())
