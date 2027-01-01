#!/usr/bin/env python3
r"""Automatic UI tests for Zarus OS: boot it in QEMU, tap and type through scenarios,
check what the desktop reports about itself and compare screenshots with approved ones.

Only the Python standard library is needed, plus QEMU and OVMF (UEFI firmware).

    python tools/uitest.py                    build, boot in QEMU, run every scenario
    python tools/uitest.py files-open         only scenarios whose name contains this
    python tools/uitest.py --jobs 16          in 16 parts at the same time (Linux only), as
                                              for pull requests; --part 3/16 runs one of them
                                              (all scenarios: with tools/updatetest.py,
                                              tools/storetest.py, tools/sysupdatetest.py and an
                                              install from tools/imagetest.py)
    python tools/uitest.py --no-build         use the kernel already built
    python tools/uitest.py --update           take new reference pictures (after a
                                              change you have looked at and approved)
    python tools/uitest.py --surface          state checks only, on the real Surface
                                              over the network console (no pictures)
    python tools/uitest.py --list             list the scenarios and their steps' words

How it talks to Zarus OS: the same network console as `zarus.py log/run`. QEMU
gets a USB network adapter (`usb-net`, the same CDC Ethernet driver the Surface's hub
uses) on QEMU's private network: commands go to the guest's UDP port 6667, its console
text comes back to our port 6666. The shell's `tap`, `dtap`, `hold`, `rclick`,
`open`, `menu` commands act like a finger; `uistate` (src/uistate.rs) answers with the
screen in front, open apps, floating windows, the open menu and every tappable area
with its name, as one JSON line. Screenshots come from QEMU itself (QMP `screendump`).

Scenarios are small text files in tests/ui/ (one step per line, `#` for comments):

    title   Files opens from the Applications menu
    run     menu applications         a shell command (waits until it has finished)
    tap     @Menu(1)                  tap a named target (from uistate) at its centre
    tap     @label:Files              ... or one by its label (dock icons, menu rows)
    tap     @PanelItem:Files          ... or by kind and label (the menu row, not the dock icon)
    tap     900 40                    ... or a point on the screen
    tapfor  @Pip:Picture video.controls 1   tap only if that isn't so already
    dtap / hold / rclick              same targets as tap (hold takes MS after it)
    hover   @Wifi                     rest the touchpad's pointer there (`tip` = the name shown)
    key     ctrl-c                    a key on QEMU's USB keyboard (QEMU names)
    type    ls -l | wc                text on QEMU's USB keyboard
    station 18099                     from now on a radio station answers at http://10.0.2.2:18099/
    wait    800                       milliseconds
    expect  view Files                uistate field equals (view, front, menu, ...)
    expect  running Files             list field contains
    expect  floating.0.app Settings   a field inside a list or object
    expect  target WinClose           a tappable area with that name/label is on screen
                                      (also `Kind:Label`, e.g. `Dock:Files`)
    expect  no target WinClose        ... is not
    expect  log "opened Files"        the console printed this since the scenario began
    waitfor view Files [MS]           like expect, but keep asking for up to MS (5000)
    screen  files-open [X Y W H]      compare the screen (or a part) with
                                      tests/ui/ref/files-open.png
    known   what goes wrong           a bug we know about: if the scenario fails it is
                                      reported as KNOWN and doesn't stop an install
    mask    X Y W H                   leave this area out of later `screen` checks
                                      (numbers that change); without any mask the
                                      menu bar clock is left out
    mask    none                      forget the masks so far

The scenarios of a part share one boot. Each starts with the shell's `uitest reset`: menus
closed, every app quit, the home screen in front. None may count on another having run
before it: which ones share a part changes as scenarios are added.

Results go to target/uitest/: report.html with every screenshot, the reference and
a picture of the differences, and results.json. Exit status 0 only if all passed.
"""

import argparse
import html
import json
import os
import re
import shlex
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time
import zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import zarus  # noqa: E402  (the network console and the system-file list)

TESTS = os.path.join(ROOT, "tests", "ui")
REFS = os.path.join(TESTS, "ref")
OUT = os.path.join(ROOT, "target", "uitest")
KERNEL = os.path.join(ROOT, "target", "x86_64-unknown-uefi", "release", "kernel.efi")

# Signs `type` can type, as QEMU's names for the keys of a US keyboard.
KEYS = {" ": "spc", ".": "dot", "-": "minus", "/": "slash", ",": "comma", ";": "semicolon", "'": "apostrophe", "=": "equal",
        "[": "bracket_left", "]": "bracket_right", "\\": "backslash", "|": "shift-backslash", ">": "shift-dot", "<": "shift-comma",
        "?": "shift-slash", "*": "shift-8", "$": "shift-4", "&": "shift-7", "!": "shift-1", '"': "shift-apostrophe", "_": "shift-minus", "~": "shift-grave_accent",
        "(": "shift-9", ")": "shift-0", "+": "shift-equal", ":": "shift-semicolon", "^": "shift-6", "{": "shift-bracket_left", "}": "shift-bracket_right"}

# Two pixels count as the same when no colour channel differs by more than this, and
# a picture still matches when at most this share of its pixels differ.
PIXEL_TOLERANCE = 32
SHARE_TOLERANCE = 0.004


# ---------------------------------------------------------------------------
# Pictures: PPM (QEMU's screendump) and PNG (references, reports), no libraries
# ---------------------------------------------------------------------------

class Picture:
    def __init__(self, w, h, rgb):
        self.w, self.h, self.rgb = w, h, bytearray(rgb)

    @staticmethod
    def load(path):
        with open(path, "rb") as f:
            data = f.read()
        if data.startswith(b"P6"):
            return Picture._ppm(data)
        if data.startswith(b"\x89PNG"):
            return Picture._png(data)
        raise ValueError(f"{path}: not a PPM or PNG picture")

    @staticmethod
    def _ppm(data):
        fields, i = [], 2
        while len(fields) < 3:
            while data[i:i + 1].isspace():
                i += 1
            if data[i:i + 1] == b"#":
                i = data.index(b"\n", i)
                continue
            j = i
            while not data[j:j + 1].isspace():
                j += 1
            fields.append(int(data[i:j]))
            i = j
        w, h, _ = fields
        return Picture(w, h, data[i + 1:i + 1 + w * h * 3])

    @staticmethod
    def _png(data):
        pos, idat, w = 8, b"", 0
        while pos < len(data):
            n, kind = struct.unpack(">I4s", data[pos:pos + 8])
            body = data[pos + 8:pos + 8 + n]
            if kind == b"IHDR":
                w, h, depth, ctype, _, _, inter = struct.unpack(">IIBBBBB", body)
                if depth != 8 or ctype not in (2, 6) or inter:
                    raise ValueError("only 8-bit RGB/RGBA PNGs without interlacing")
                bpp = 3 if ctype == 2 else 4
            elif kind == b"IDAT":
                idat += body
            pos += 12 + n
        raw = zlib.decompress(idat)
        stride = w * bpp
        out = bytearray(h * w * 3)
        prev = bytearray(stride)
        for y in range(h):
            f = raw[y * (stride + 1)]
            line = bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
            if f == 1:
                for i in range(bpp, stride):
                    line[i] = (line[i] + line[i - bpp]) & 255
            elif f == 2:
                for i in range(stride):
                    line[i] = (line[i] + prev[i]) & 255
            elif f == 3:
                for i in range(stride):
                    a = line[i - bpp] if i >= bpp else 0
                    line[i] = (line[i] + ((a + prev[i]) >> 1)) & 255
            elif f == 4:
                for i in range(stride):
                    a = line[i - bpp] if i >= bpp else 0
                    b, c = prev[i], prev[i - bpp] if i >= bpp else 0
                    p = a + b - c
                    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                    line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
            out[y * w * 3:(y + 1) * w * 3] = line if bpp == 3 else bytes(b for i, b in enumerate(line) if i % 4 != 3)
            prev = line
        return Picture(w, h, out)

    def save_png(self, path):
        rows = b"".join(b"\x00" + bytes(self.rgb[y * self.w * 3:(y + 1) * self.w * 3]) for y in range(self.h))

        def chunk(kind, body):
            return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body) & 0xFFFFFFFF)

        with open(path, "wb") as f:
            f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", self.w, self.h, 8, 2, 0, 0, 0))
                    + chunk(b"IDAT", zlib.compress(rows, 6)) + chunk(b"IEND", b""))

    def crop(self, x, y, w, h):
        x, y = max(0, min(x, self.w)), max(0, min(y, self.h))
        w, h = max(0, min(w, self.w - x)), max(0, min(h, self.h - y))
        rgb = bytearray()
        for yy in range(y, y + h):
            rgb += self.rgb[(yy * self.w + x) * 3:(yy * self.w + x + w) * 3]
        return Picture(w, h, rgb)


def compare(got, ref, masks=()):
    """How many pixels differ (beyond PIXEL_TOLERANCE), and a picture of where."""
    if (got.w, got.h) != (ref.w, ref.h):
        return None, None
    diff = bytearray(len(got.rgb))
    bad = 0
    a, b = got.rgb, ref.rgb
    masked = bytearray(got.w * got.h)
    for (mx, my, mw, mh) in masks:
        for yy in range(max(0, my), min(got.h, my + mh)):
            for xx in range(max(0, mx), min(got.w, mx + mw)):
                masked[yy * got.w + xx] = 1
    for p in range(got.w * got.h):
        i = p * 3
        if masked[p]:
            diff[i:i + 3] = b"\x30\x30\x60"
            continue
        if abs(a[i] - b[i]) > PIXEL_TOLERANCE or abs(a[i + 1] - b[i + 1]) > PIXEL_TOLERANCE or abs(a[i + 2] - b[i + 2]) > PIXEL_TOLERANCE:
            bad += 1
            diff[i:i + 3] = b"\xff\x20\x20"
        else:
            g = (a[i] + a[i + 1] + a[i + 2]) // 9
            diff[i:i + 3] = bytes((g, g, g))
    return bad, Picture(got.w, got.h, diff)


def where_differs(diff):
    """The box (x0, y0, x1, y1) around the red pixels of `compare`'s picture."""
    xs, ys = [], []
    for y in range(diff.h):
        row = bytes(diff.rgb[y * diff.w * 3:(y + 1) * diff.w * 3])
        hits = [x for x in range(diff.w) if row[x * 3:x * 3 + 3] == b"\xff\x20\x20"]
        if hits:
            ys.append(y)
            xs += (hits[0], hits[-1])
    return (min(xs), min(ys), max(xs) + 1, max(ys) + 1) if ys else None


# ---------------------------------------------------------------------------
# QEMU
# ---------------------------------------------------------------------------

def find_ovmf():
    for code, vars_ in [
        (os.environ.get("OVMF_CODE"), os.environ.get("OVMF_VARS")),
        ("/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_VARS_4M.fd"),
        ("/usr/share/OVMF/OVMF_CODE.fd", "/usr/share/OVMF/OVMF_VARS.fd"),
        ("/usr/share/edk2/x64/OVMF_CODE.4m.fd", "/usr/share/edk2/x64/OVMF_VARS.4m.fd"),
        (r"C:\Program Files\qemu\share\edk2-x86_64-code.fd", r"C:\Program Files\qemu\share\edk2-i386-vars.fd"),
    ]:
        if code and vars_ and os.path.exists(code) and os.path.exists(vars_):
            return code, vars_
    sys.exit("UEFI firmware (OVMF) not found: install the 'ovmf' package or set OVMF_CODE and OVMF_VARS")


def make_stick(path, size_mb=256, cluster=()):
    """A FAT32 USB stick like the real one: the kernel and \\ZARUS\\ system files.
    `cluster`: ("-s", "8") for 4 KiB clusters, which the swap file needs."""
    staging = os.path.join(OUT, "stick")
    shutil.rmtree(staging, ignore_errors=True)
    os.makedirs(os.path.join(staging, "EFI", "BOOT"))
    shutil.copy(KERNEL, os.path.join(staging, "EFI", "BOOT", "BOOTX64.EFI"))
    try:
        zarus.publish_sysfiles(os.path.join(staging, "ZARUS"), manifest=False)
    except Exception as e:  # noqa: BLE001 - missing optional downloads: test without them
        print(f"(system files not all copied: {e})")
    # PDFs with words and with a photo, for the tests that need one (they are out of the way there).
    for name in ("three.pdf", "photo.pdf"):
        shutil.copy(os.path.join(ROOT, "apps", "draw", "tests", "pdf", name), os.path.join(staging, "ZARUS", name.upper()))
    if shutil.which("mkfs.vfat") and shutil.which("mcopy"):
        used = sum(os.path.getsize(os.path.join(dp, f)) for dp, _, fs in os.walk(staging) for f in fs)
        size_mb = max(size_mb, (used >> 20) * 2 + 64)
        with open(path, "wb") as f:
            f.truncate(size_mb << 20)
        subprocess.run(["mkfs.vfat", "-F", "32", *cluster, "-n", "ZARUSTEST", path], check=True, stdout=subprocess.DEVNULL)
        for name in os.listdir(staging):
            subprocess.run(["mcopy", "-s", "-i", path, os.path.join(staging, name), "::/"], check=True)
        return ["-drive", f"if=none,id=stick,format=raw,file={path}", "-device", "usb-storage,bus=xhci.0,drive=stick,bootindex=0"]
    # No FAT tools: QEMU's own FAT view of the folder (the OS then has no stick to save to).
    print("(mkfs.vfat/mcopy not found: booting from a FAT folder; settings can't be saved)")
    return ["-drive", f"format=raw,file=fat:rw:{staging}"]


class Qemu:
    def __init__(self, cmd_port, log_port, show, tftp=None):
        """`tftp`: a folder the guest can fetch from its PC's address (tools/updatetest.py)."""
        os.makedirs(OUT, exist_ok=True)
        code, vars_template = find_ovmf()
        vars_ = os.path.join(OUT, "ovmf_vars.fd")
        shutil.copy(vars_template, vars_)
        # QEMU's control port (QMP) on a free local TCP port (works on Windows too).
        probe = socket.socket()
        probe.bind(("127.0.0.1", 0))
        self.qmp_port = probe.getsockname()[1]
        probe.close()
        stick = make_stick(os.path.join(OUT, "stick.img"))
        qemu = os.environ.get("QEMU", "qemu-system-x86_64")
        args = [
            qemu, "-machine", "q35", "-m", "2G", "-smp", "4",
            "-drive", f"if=pflash,format=raw,readonly=on,file={code}",
            "-drive", f"if=pflash,format=raw,file={vars_}",
            "-device", "qemu-xhci,id=xhci", "-device", "usb-kbd,bus=xhci.0",
            "-netdev", f"user,id=net0,hostfwd=udp:127.0.0.1:{cmd_port}-:6667" + (f",tftp={tftp}" if tftp else ""),
            "-device", "usb-net,bus=xhci.0,netdev=net0",
            "-serial", f"file:{os.path.join(OUT, 'serial.log')}",
            "-qmp", f"tcp:127.0.0.1:{self.qmp_port},server,nowait",
            "-no-reboot",
        ] + stick + ([] if show else ["-display", "none"])
        if "intel-hda" not in os.environ.get("QEMU_EXTRA", ""):
            # A sound card nobody hears: Music needs one to play.
            args += ["-audiodev", "none,id=quiet", "-device", "intel-hda", "-device", "hda-duplex,audiodev=quiet"]
        if os.path.exists("/dev/kvm") and os.access("/dev/kvm", os.R_OK | os.W_OK):
            args += ["-enable-kvm", "-cpu", "host"]
        else:
            # As many address bits as a real processor (and KVM) has: the firmware then
            # puts the USB controller far above 1 TiB, where a kernel bug hid once.
            args += ["-cpu", "max,phys-bits=46"]
        if "opt/zarus/store" not in os.environ.get("QEMU_EXTRA", ""):
            # zStore must look the same whatever its real list says today: nobody answers there
            # (and the keys, from RFC 8032's examples, are nobody's).
            args += ["-fw_cfg", "name=opt/zarus/store,string="
                     "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a "
                     "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c http://10.0.2.2:9/list.txt"]
        if "opt/zarus/system" not in os.environ.get("QEMU_EXTRA", ""):
            args += ["-fw_cfg", "name=opt/zarus/system,string=none"]  # (nor for the system's own updates)
        args += shlex.split(os.environ.get("QEMU_EXTRA", ""))
        self.proc = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=open(os.path.join(OUT, "qemu.log"), "w"))
        self.qmp = None
        for _ in range(100):
            try:
                s = socket.create_connection(("127.0.0.1", self.qmp_port), timeout=30)
                self.qmp = s.makefile("rw")
                break
            except OSError:
                time.sleep(0.1)
        if not self.qmp:
            self.close()
            sys.exit("QEMU didn't start (see target/uitest/qemu.log)")
        self._read()  # greeting
        self.command("qmp_capabilities")

    def _read(self):
        while True:
            line = self.qmp.readline()
            if not line:
                raise RuntimeError("QEMU closed its control connection")
            msg = json.loads(line)
            if "event" not in msg:
                return msg

    def command(self, name, **args):
        self.qmp.write(json.dumps({"execute": name, "arguments": args}) + "\n")
        self.qmp.flush()
        r = self._read()
        if "error" in r:
            raise RuntimeError(f"QEMU {name}: {r['error'].get('desc')}")
        return r.get("return")

    def memory(self, addr, size, cpu=None):
        """`size` bytes of the guest's memory: real addresses (the kernel's own are the
        same), or as processor `cpu` sees them."""
        path = os.path.join(OUT, "memory.bin")
        where = {"val": addr, "size": size, "filename": os.path.abspath(path)}
        if cpu is None:
            self.command("pmemsave", **where)
        else:
            where["val"] -= (addr >> 63) << 64  # QEMU takes a signed number
            self.command("memsave", **{"cpu-index": cpu}, **where)
        with open(path, "rb") as f:
            data = f.read()
        os.remove(path)
        return data

    def where(self):
        """What each processor is doing: kernel functions found on its stack, newest first
        (some may be left over from earlier calls). For a system that stopped answering."""
        regs = self.command("human-monitor-command", **{"command-line": "info registers -a"})
        cpus = [(int(ip, 16), int(sp, 16)) for sp, ip in re.findall(r"RSP=([0-9a-f]+).*?RIP=([0-9a-f]+)", regs, re.S)]
        flags = re.findall(r"RFL=([0-9a-f]+)", regs)
        base, end = 0, 0
        for ip, _ in cpus:
            # The kernel's image: the nearest page before it that starts like a program.
            start = max(0, (ip & ~0xFFF) - (32 << 20))
            if ip >> 31 or not ip:
                continue  # in an app
            mem = self.memory(start, (ip & ~0xFFF) - start + 4096)
            for at in range(len(mem) - 4096, -1, -4096):
                pe = int.from_bytes(mem[at + 0x3C:at + 0x40], "little")
                if mem[at:at + 2] == b"MZ" and pe < 4000 and mem[at + pe:at + pe + 4] == b"PE\0\0":
                    base = start + at
                    end = base + int.from_bytes(mem[at + pe + 0x50:at + pe + 0x54], "little")
                    break
            if base:
                break
        out = []
        for k, (ip, sp) in enumerate(cpus):
            on = "on" if int(flags[k], 16) & 0x200 else "off"
            out.append(f"processor {k}: at {ip:#x}, interrupts {on}")
            stack = b""
            for page in [sp] + [(sp & ~0xFFF) + 4096 * n for n in range(1, 4)]:
                try:
                    stack += self.memory(page, 4096 - page % 4096, k)
                except RuntimeError:
                    break  # past its end
            calls = [ip] + [int.from_bytes(stack[i:i + 8], "little") for i in range(0, len(stack), 8)]
            calls = [c - base for c in calls if base < c < end][:60]
            tool = shutil.which("llvm-symbolizer")
            if not tool or not calls:
                out.append("  " + " ".join(f"+{c:#x}" for c in calls))
                continue
            text = subprocess.run([tool, f"--obj={KERNEL}", "--relative-address", "--no-inlines", "--functions=linkage", "--demangle"] + [hex(c) for c in calls],
                                  capture_output=True, text=True, timeout=120).stdout
            names = [b.splitlines() for b in text.split("\n\n") if b.strip()]
            last = None
            for n in names:
                line = f"  {n[0]}  {os.path.relpath(n[1], ROOT) if len(n) > 1 and n[1].startswith(ROOT) else ''}"
                if not n[0].startswith("?") and line != last:
                    out.append(line)
                last = line
        return "\n".join(out)

    def screenshot(self, path):
        self.command("screendump", filename=os.path.abspath(path))
        return Picture.load(path)

    def key(self, combo, hold=60):
        keys = [{"type": "qcode", "data": k} for k in combo.split("-")]
        self.command("send-key", keys=keys, **{"hold-time": hold})
        return 2 * len(keys) * hold / 1000  # seconds until QEMU has pressed and let go of them all

    def close(self):
        try:
            if self.qmp:
                self.command("quit")
        except Exception:  # noqa: BLE001
            pass
        try:
            self.proc.wait(5)
        except subprocess.TimeoutExpired:
            self.proc.kill()


# ---------------------------------------------------------------------------
# The network console, pointed at QEMU's forwarded port or at the Surface
# ---------------------------------------------------------------------------

class Link(zarus.Console):
    def __init__(self, host, cmd_port):
        super().__init__(host)
        self.cmd_port = cmd_port
        self.req = None

    def send(self, command, host=None):
        if self.cmd_port == zarus.CMD_PORT and not self.host:
            return super().send(command, host)
        self.sock.sendto(command.encode(), (self.host, self.cmd_port))

    def connect(self, timeout):
        end = time.time() + timeout
        while time.time() < end:
            self.send("hello")
            if self.pump(1.0, echo=False, until="\n"):
                self.hello()
                return True
        return False

    def _ask_socket(self):
        # Requests go out from their own socket, so their answers don't mix with the
        # console text arriving on ours.
        if getattr(self, "req", None) is None:
            self.req = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            self.req.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
            self.req.bind(("0.0.0.0", 0))
        return self.req

    def _target(self):
        return (self.host or "255.255.255.255", self.cmd_port)

    def _answers(self, seconds):
        req = self._ask_socket()
        end = time.time() + seconds
        while time.time() < end:
            req.settimeout(max(0.01, end - time.time()))
            try:
                data, _ = req.recvfrom(65536)
            except (socket.timeout, ConnectionResetError):
                return
            yield data.decode("utf-8", "replace")

    def run(self, line, timeout=30):
        """Type a shell command and wait until the shell has finished it. Returns the
        console text that came meanwhile (best effort: the console is lossy UDP)."""
        req = self._ask_socket()
        start = len(self.text)
        req.sendto(f"run {line}".encode(), self._target())
        n = None
        for a in self._answers(3):
            if a.startswith("ok run "):
                n = int(a.split()[2])
                break
        if n is None:
            raise TimeoutError(f"`{line}`: Zarus OS didn't take the command")
        end = time.time() + timeout
        while time.time() < end:
            req.sendto(b"done", self._target())
            for a in self._answers(0.5):
                if a.startswith("done ") and int(a.split()[1]) >= n:
                    self.pump(0.15, echo=False)
                    return self.text[start:]
            self.pump(0.05, echo=False)
        raise TimeoutError(f"`{line}` didn't finish within {timeout} s")

    def state(self, timeout=15):
        """The desktop's state (src/uistate.rs), asked for directly, not via the log."""
        end = time.time() + timeout
        while time.time() < end:
            self.asks = getattr(self, "asks", 0) + 1
            ident = str(self.asks)
            self._ask_socket().sendto(f"state {ident}".encode(), self._target())
            parts, total = {}, None
            for a in self._answers(1.5):
                head, _, body = a.partition(" ")
                if head != "ST":
                    continue
                rid, kn, text = body.split(" ", 2)
                if rid != ident:
                    continue
                k, total = (int(x) for x in kn.split("/"))
                parts[k] = text
                if len(parts) == total:
                    st = json.loads("".join(parts[i] for i in range(1, total + 1)))
                    if st.get("busy"):
                        time.sleep(0.2)
                        break
                    self.pump(0.02, echo=False)
                    return st
        raise TimeoutError(f"no state from Zarus OS within {timeout} s")


# ---------------------------------------------------------------------------
# Scenarios
# ---------------------------------------------------------------------------

def load_scenarios(pattern=None, part=None):
    out = []
    for name in sorted(os.listdir(TESTS)):
        if not name.endswith(".txt") or (pattern and pattern not in name):
            continue
        steps, title, known = [], name[:-4], None
        with open(os.path.join(TESTS, name), encoding="utf-8") as f:
            for n, line in enumerate(f, 1):
                line = line.split(" #", 1)[0].strip() if not line.lstrip().startswith("#") else ""
                if not line:
                    continue
                word, _, rest = line.partition(" ")
                if word == "title":
                    title = rest.strip()
                elif word == "known":
                    known = rest.strip()
                else:
                    steps.append((n, word, rest.strip()))
        out.append({"name": name[:-4], "title": title, "steps": steps, "known": known})
    if part:
        k, n = part
        parts = [[0, []] for _ in range(n)]
        for sc in sorted(out, key=cost, reverse=True):  # the longest first, each to the shortest part
            shortest = min(parts, key=lambda p: p[0])
            shortest[0] += cost(sc)
            shortest[1].append(sc)
        out = sorted(parts[k - 1][1], key=lambda sc: sc["name"])
    return out


def cost(sc):
    """About how many seconds a scenario takes."""
    return 2 + sum(int(rest.split()[0]) / 1000 if word == "wait" else 1 + len(rest) * 0.1 if word == "type" else 1
                   for _, word, rest in sc["steps"])


def part_arg(text):
    k, n = (int(x) for x in text.split("/"))
    if not 1 <= k <= n:
        raise ValueError
    return k, n


def run_jobs(jobs, args, scenarios, started):
    """Run the scenarios in `jobs` parts at the same time, and make one report of them."""
    # The guest always sends its console to port 6666, so each part gets a network of its own.
    alone = ["unshare", "-rn", "sh", "-c", 'ip link set lo up && exec "$@"', "sh"]
    procs = []
    for k in range(1, jobs + 1):
        cmd = alone + [sys.executable, "-u", os.path.abspath(__file__), "--no-build", "--part", f"{k}/{jobs}",
                       "--boot-timeout", str(args.boot_timeout)]
        cmd += [args.only] if args.only else []
        cmd += ["--update"] if args.update else []
        log = open(os.path.join(OUT, f"part{k}.log"), "w+", encoding="utf-8")
        procs.append((k, log, subprocess.Popen(cmd, stdout=log, stderr=subprocess.STDOUT)))
    results, bad = [], False
    for k, log, proc in procs:
        bad |= proc.wait() != 0
        log.seek(0)
        print(f"--- part {k} of {jobs}\n{log.read()}", flush=True)
        folder = os.path.join(OUT, f"part{k}")
        try:
            with open(os.path.join(folder, "results.json")) as f:
                results += json.load(f)
        except OSError:
            bad = True  # it stopped before its report; its log above says why
        for name in os.listdir(folder) if os.path.isdir(folder) else []:
            if name.endswith(".png"):
                shutil.move(os.path.join(folder, name), os.path.join(OUT, name))
    # With all scenarios, as for a pull request: the updates too. After them, not beside
    # them: each of these machines takes memory, and the desktop runs two tests at a time.
    if not args.only and not args.update:
        print("--- updates (tools/updatetest.py)", flush=True)
        bad |= subprocess.run([sys.executable, "-u", os.path.join(ROOT, "tools", "updatetest.py"), "--no-build", "--jobs", str(max(1, min(jobs, 6)))]).returncode != 0
        print("--- zStore (tools/storetest.py)", flush=True)
        bad |= subprocess.run([sys.executable, "-u", os.path.join(ROOT, "tools", "storetest.py"), "--no-build"]).returncode != 0
        print("--- updates over the internet (tools/sysupdatetest.py)", flush=True)
        bad |= subprocess.run([sys.executable, "-u", os.path.join(ROOT, "tools", "sysupdatetest.py"), "--no-build", "--jobs", str(max(1, min(jobs, 5)))]).returncode != 0
        print("--- installing from the USB stick (tools/imagetest.py)", flush=True)
        bad |= subprocess.run([sys.executable, "-u", os.path.join(ROOT, "tools", "imagetest.py"), "--dev", "installs"]).returncode != 0
    results.sort(key=lambda r: r["name"])
    for shot in (s for r in results for s in r["shots"] if "ref" in s):
        shot["ref"] = shot["ref"].replace("../", "", 1)  # this report is one folder further up
    write_report(results, started)
    failed = [r["name"] for r in results if not r["ok"] and not r["known"]]
    missing = {sc["name"] for sc in scenarios} - {r["name"] for r in results}
    print(f"all {jobs} parts: {len(results)} of {len(scenarios)} scenarios ran in {time.time() - started:.0f} s"
          + (f"; failed: {', '.join(failed)}" if failed else "")
          + (f"; never ran: {', '.join(sorted(missing))}" if missing else ""))
    return 1 if bad or failed or missing else 0


def find_target(st, spec):
    """`@Name`, `@label:Text`, `@Kind:Text` (e.g. `@Dock:Files`, `@PanelItem:Files`),
    optionally `#N` (1-based) when several match."""
    spec = spec[1:]
    nth = 1
    if "#" in spec:
        spec, n = spec.rsplit("#", 1)
        nth = int(n)
    if spec.startswith("label:"):
        hits = [t for t in st["targets"] if t.get("label") == spec[6:]]
    elif ":" in spec:
        kind, label = spec.split(":", 1)
        hits = [t for t in st["targets"] if t["name"].split("(")[0] == kind and t.get("label") == label]
    else:
        hits = [t for t in st["targets"] if t["name"] == spec] or [t for t in st["targets"] if t.get("label") == spec]
    if len(hits) < nth:
        names = sorted({t["name"] + (f" ({t['label']})" if t.get("label") else "") for t in st["targets"]})
        raise AssertionError(f"no tap target {spec!r} on screen; there are: {', '.join(names)}")
    x, y, w, h = hits[nth - 1]["rect"]
    return x + w // 2, y + h // 2


def radio_station(port):
    """A radio station on this machine (the guest sees it at 10.0.2.2): a tone for ever,
    about four times as fast as it plays, and a title."""
    with open(os.path.join(ROOT, "apps", "player", "samples", "tone.aac"), "rb") as f:
        sound = f.read()

    def serve(conn):
        try:
            conn.recv(4096)
            conn.sendall(b"HTTP/1.0 200 OK\r\nContent-Type: audio/aac\r\nicy-name: Tide FM\r\nicy-metaint: 8192\r\n\r\n")
            title = b"StreamTitle='Ada Brook - Morning Freight';"
            sent = b""
            while True:
                while len(sent) < 8192:
                    sent += sound
                conn.sendall(sent[:8192] + bytes([3]) + title.ljust(48, b"\0"))
                sent = sent[8192:]
                time.sleep(0.25)
        except OSError:
            conn.close()

    def listen(sock):
        while True:
            threading.Thread(target=serve, args=(sock.accept()[0],), daemon=True).start()

    sock = socket.create_server(("127.0.0.1", port))
    threading.Thread(target=listen, args=(sock,), daemon=True).start()


def has_target(st, spec):
    try:
        find_target(st, "@" + spec)
        return True
    except AssertionError:
        return False


def check(st, args, log_text):
    """One `expect` condition: returns (ok, explanation)."""
    neg = False
    if args and args[0] == "no":
        neg, args = True, args[1:]
    field, want = args[0], " ".join(args[1:])
    if field == "target":
        ok = has_target(st, want)
        got = "on screen" if ok else "not on screen"
    elif field == "log":
        ok = want in log_text
        got = "printed" if ok else "not printed"
    else:
        v = st
        for part in field.split("."):  # e.g. floating.0.app
            if isinstance(v, list) and part.isdigit():
                v = v[int(part)] if int(part) < len(v) else None
            elif isinstance(v, dict):
                v = v.get(part)
            else:
                v = None
        if isinstance(v, list):
            ok = want in v
        elif isinstance(v, bool):
            ok = str(v).lower() == want.lower()
        elif want.startswith(">="):  # a number that may have gone further already
            ok = str(v).isdigit() and int(v) >= int(want[2:])
        elif v is None:
            ok = want in ("null", "none", "")
        else:
            ok = str(v) == want
        got = json.dumps(v)
    if neg:
        ok = not ok
    return ok, f"{'no ' if neg else ''}{field} {want!r}: got {got}"


class Runner:
    def __init__(self, link, qemu, update):
        self.link, self.qemu, self.update = link, qemu, update
        self.masks_default = []

    def default_masks(self, st):
        # The clock in the menu bar changes every minute: leave the bar's right part out.
        w, _ = st.get("screen", [0, 0])
        return [(w * 2 // 3, 0, w, 64)]

    def reset(self):
        self.link.run("uitest apps", timeout=20)  # every app shows, also one that isn't there: one set of pictures
        self.link.run("uitest reset", timeout=20)
        time.sleep(0.6)

    def typed(self, count, limit=15):
        """Wait until Zarus OS has had this many key presses since it started."""
        end = time.time() + limit
        while (got := self.link.state()["keys"]) < count:
            if time.time() > end:
                raise AssertionError(f"{count - got} typed letters never arrived")
            time.sleep(0.05)

    def scenario(self, sc):
        res = {"name": sc["name"], "title": sc["title"], "ok": True, "steps": [], "shots": [], "known": sc.get("known")}
        log_start = len(self.link.text)
        serial_start = len(self.serial())
        masks = None
        try:
            self.reset()
            for n, word, rest in sc["steps"]:
                args = shlex.split(rest)
                desc = f"line {n}: {word} {rest}"
                res["steps"].append(desc)
                if word in ("tap", "dtap", "hold", "rclick", "hover"):
                    if args and args[0].startswith("@"):
                        asked = time.time()  # a slow moment: what draws it isn't done yet
                        while not has_target(st := self.link.state(), args[0][1:]) and time.time() < asked + 3:
                            time.sleep(0.2)
                        if time.time() > asked + 1:
                            print(f"         {desc}: its target took {time.time() - asked:.1f} s", flush=True)
                        x, y = find_target(st, args[0])
                        args = [str(x), str(y)] + args[1:]
                    self.link.run(f"{word} {' '.join(args)}")
                    time.sleep(0.5)
                elif word == "tapfor":
                    # Where a tap switches something on or off, one too many would undo it.
                    for _ in range(3):
                        ok, why = check(self.link.state(), args[1:], "")
                        if ok:
                            break
                        x, y = find_target(self.link.state(), args[0])
                        self.link.run(f"tap {x} {y}")
                        time.sleep(1)
                    else:
                        ok, why = check(self.link.state(), args[1:], "")
                    if not ok:
                        raise AssertionError(f"{desc}: {why}")
                elif word == "run":
                    self.link.run(rest, timeout=60)
                elif word == "station":
                    radio_station(int(args[0]))
                elif word == "wait":
                    time.sleep(int(args[0]) / 1000)
                elif word == "key":
                    if not self.qemu:
                        raise AssertionError("key needs QEMU")
                    self.qemu.key(args[0])
                    time.sleep(0.3)
                elif word == "type":
                    if not self.qemu:
                        raise AssertionError("type needs QEMU")
                    before = self.link.state()["keys"]
                    for n, ch in enumerate(rest, 1):
                        busy = self.qemu.key(KEYS.get(ch, ch.lower() if not ch.isupper() else "shift-" + ch.lower()), 30)
                        time.sleep(busy + 0.01)  # the next one would only queue up behind it
                        # QEMU's keyboard holds 16 presses and releases and drops the rest, so
                        # a busy machine must be given time to fetch them.
                        if n % 3 == 0 or n == len(rest):
                            self.typed(before + n)
                elif word in ("expect", "waitfor"):
                    limit = 0
                    if word == "waitfor" and args and args[-1].isdigit() and len(args) > 2:
                        limit = int(args.pop()) / 1000
                    elif word == "waitfor":
                        limit = 5.0
                    end = time.time() + limit
                    while True:
                        st = self.link.state()
                        # The network console may lose lines; the serial log has them all (but
                        # two processors' lines can run into each other there): either will do.
                        log = self.link.text[log_start:]
                        if args[0] == "log":
                            log += "\n" + self.serial()[serial_start:].decode("utf-8", "replace")
                        ok, why = check(st, args, log)
                        if ok or time.time() >= end:
                            break
                        time.sleep(0.4)
                    if not ok:
                        raise AssertionError(f"{desc}: {why}")
                elif word == "mask":
                    masks = None if args[0] == "none" else (masks or []) + [tuple(int(a) for a in args[:4])]
                elif word == "screen":
                    if not self.qemu:
                        res["shots"].append({"name": args[0], "skipped": "no pictures on the Surface"})
                        continue
                    if masks is None:
                        masks = self.default_masks(self.link.state())
                    res["shots"].append(self.shot(sc["name"], args, masks))
                    if not res["shots"][-1]["ok"]:
                        res["ok"] = False
                else:
                    raise AssertionError(f"{desc}: unknown step {word!r}")
        except (AssertionError, TimeoutError, RuntimeError) as e:
            res["ok"] = False
            res["error"] = str(e)
            if isinstance(e, TimeoutError) and res["steps"]:
                res["error"] += f" ({res['steps'][-1]})"
            if self.qemu and isinstance(e, TimeoutError):
                # It stopped answering: say what it was busy with.
                try:
                    with open(os.path.join(OUT, "serial.log"), "rb") as f:
                        res["where"] = f.read()[-3000:].decode("utf-8", "replace") + "\n" + self.qemu.where()
                except Exception as e2:  # noqa: BLE001
                    res["where"] = f"(can't tell what it was doing: {e2})"
            if self.qemu:
                path = os.path.join(OUT, f"{sc['name']}--failed.png")
                try:
                    self.qemu.screenshot(os.path.join(OUT, "tmp.ppm")).save_png(path)
                    res["failed_shot"] = os.path.basename(path)
                except Exception:  # noqa: BLE001
                    pass
        res["log"] = self.link.text[log_start:][-4000:]
        return res

    def serial(self):
        """QEMU's serial log so far (nothing on the Surface)."""
        if not self.qemu:
            return b""
        with open(os.path.join(OUT, "serial.log"), "rb") as f:
            return f.read()

    def shot(self, scenario, args, masks):
        """A picture that differs is taken again after a second, twice at most: on a busy machine
        the first can come before the drawing is done. What stays wrong still fails."""
        for look in range(3):
            r = self.shot_once(scenario, args, masks)
            if r["ok"] or look == 2:
                return r
            print(f"         {args[0]}: {r['why']}; looking again", flush=True)
            time.sleep(1)

    def shot_once(self, scenario, args, masks):
        name = args[0]
        time.sleep(0.4)  # let fades and animations finish
        end = time.time() + 3
        while self.link.state().get("frozen_ms") and time.time() < end:
            time.sleep(0.2)  # a screen change still being drawn out of sight
        pic = self.qemu.screenshot(os.path.join(OUT, "tmp.ppm"))
        region = None
        if len(args) >= 5:
            region = tuple(int(a) for a in args[1:5])
            pic = pic.crop(*region)
            masks = [(mx - region[0], my - region[1], mw, mh) for (mx, my, mw, mh) in masks]
        got_path = os.path.join(OUT, f"{scenario}--{name}.png")
        pic.save_png(got_path)
        ref_path = os.path.join(REFS, f"{name}.png")
        r = {"name": name, "got": os.path.basename(got_path), "ref": os.path.relpath(ref_path, OUT)}
        if self.update or not os.path.exists(ref_path):
            os.makedirs(REFS, exist_ok=True)
            shutil.copy(got_path, ref_path)
            r.update(ok=True, new=True)
            return r
        ref = Picture.load(ref_path)
        bad, diff = compare(pic, ref, masks)
        if bad is None:
            r.update(ok=False, why=f"size {pic.w}x{pic.h}, reference {ref.w}x{ref.h}")
            return r
        share = bad / max(1, pic.w * pic.h)
        diff_path = os.path.join(OUT, f"{scenario}--{name}--diff.png")
        diff.save_png(diff_path)
        # (GitHub's log has no pictures: at least say which one, and where in it.)
        at = "" if share <= SHARE_TOLERANCE else f"{name}: "
        box = "" if share <= SHARE_TOLERANCE else ", inside x {0}-{2}, y {1}-{3}".format(*where_differs(diff))
        r.update(ok=share <= SHARE_TOLERANCE, diff=os.path.basename(diff_path), share=share,
                 why=f"{at}{bad} pixels differ ({share * 100:.2f}%, allowed {SHARE_TOLERANCE * 100:.2f}%){box}")
        return r


def write_report(results, started):
    os.makedirs(OUT, exist_ok=True)
    with open(os.path.join(OUT, "results.json"), "w") as f:
        json.dump(results, f, indent=1)
    passed = sum(r["ok"] for r in results)  # known bugs that fail are listed apart
    h = [f"<!doctype html><meta charset=utf-8><title>Zarus OS UI tests</title>",
         "<style>body{font:14px system-ui;margin:24px;background:#111;color:#eee}"
         ".ok{color:#5c5}.bad{color:#f66}.known{color:#fb3}img{max-width:32%;border:1px solid #444;margin:2px}"
         "pre{background:#000;padding:8px;max-height:200px;overflow:auto;white-space:pre-wrap}</style>",
         f"<h1>Zarus OS UI tests: {passed} of {len(results)} passed</h1><p>{time.strftime('%Y-%m-%d %H:%M', time.localtime(started))}, "
         f"{time.time() - started:.0f} s</p>"]
    for r in results:
        cls = "ok" if r["ok"] else "known" if r.get("known") else "bad"
        h.append(f"<h2 class={cls}>{'✓' if r['ok'] else '◐' if r.get('known') else '✗'} {html.escape(r['title'])} <small>({r['name']})</small></h2>")
        if r.get("known"):
            h.append(f"<p class=known>Known bug: {html.escape(r['known'])}</p>")
        if r.get("error"):
            h.append(f"<p class=bad>{html.escape(r['error'])}</p>")
        if r.get("failed_shot"):
            h.append(f"<p>Screen when it failed:</p><img src='{r['failed_shot']}'>")
        for s in r["shots"]:
            if s.get("skipped"):
                continue
            note = "new reference" if s.get("new") else s.get("why", "")
            h.append(f"<p class={'ok' if s['ok'] else 'bad'}>{html.escape(s['name'])}: {html.escape(note)}</p>")
            h.append(f"<img src='{s['got']}' title=now>")
            if not s.get("new"):
                h.append(f"<img src='{s['ref']}' title=reference>")
                if s.get("diff"):
                    h.append(f"<img src='{s['diff']}' title=differences>")
        h.append(f"<details><summary>steps and console</summary><pre>{html.escape(chr(10).join(r['steps']))}</pre>"
                 f"<pre>{html.escape(r.get('log', ''))}</pre></details>")
    with open(os.path.join(OUT, "report.html"), "w", encoding="utf-8") as f:
        f.write("\n".join(h))


def boot(link, timeout):
    """Wait for the desktop. Returns what went wrong, or None."""
    if not link.connect(timeout):
        return "Zarus OS never answered on the network console"
    end = time.time() + timeout
    while True:
        try:
            st = link.state(timeout=8)
            # Up, the start-up story over, and the screen showing (not held back).
            if st.get("started") and not st.get("booting") and not st.get("frozen_ms"):
                return None
        except TimeoutError:
            pass  # the shell isn't taking commands yet
        if time.time() > end:
            return "the desktop never started"
        time.sleep(1)


def main():
    ap = argparse.ArgumentParser(description="Zarus OS automatic UI tests")
    ap.add_argument("only", nargs="?", help="run only scenarios whose file name contains this")
    ap.add_argument("--jobs", type=int, help="run the scenarios in this many parts at the same time (Linux only)")
    ap.add_argument("--part", type=part_arg, metavar="K/N", help="run only part K of N")
    ap.add_argument("--no-build", action="store_true")
    ap.add_argument("--update", action="store_true", help="replace the reference pictures with what is on screen now")
    ap.add_argument("--surface", action="store_true", help="run on the Surface over the network console (state checks only)")
    ap.add_argument("--host", help="the Surface's address (with --surface)")
    ap.add_argument("--show", action="store_true", help="show QEMU's window while testing")
    ap.add_argument("--port", type=int, default=16667, help="host port forwarded to the guest's command port")
    ap.add_argument("--boot-timeout", type=int, default=180)
    ap.add_argument("--list", action="store_true")
    args = ap.parse_args()
    global OUT
    if args.part:
        OUT = os.path.join(OUT, f"part{args.part[0]}")

    scenarios = load_scenarios(args.only, args.part)
    if args.list:
        for sc in scenarios:
            print(f"{sc['name']}: {sc['title']} ({len(sc['steps'])} steps)")
        return 0
    if not scenarios:
        sys.exit("no scenarios found in tests/ui/")
    started = time.time()
    shutil.rmtree(OUT, ignore_errors=True)
    os.makedirs(OUT, exist_ok=True)

    qemu = None
    if args.surface:
        link = zarus.Console(args.host)
        link.__class__ = Link
        link.cmd_port, link.req = zarus.CMD_PORT, None
        if not link.find(10):
            sys.exit("Surface not found on the network")
        link.hello()
    else:
        if not args.no_build:
            print("building...")
            if subprocess.run(["cargo", "build", "--release", "--features", "dev-console"], cwd=ROOT).returncode != 0:
                sys.exit("build failed")
        if not shutil.which(os.environ.get("QEMU", "qemu-system-x86_64")):
            sys.exit("QEMU not found: install qemu-system-x86 (or set QEMU to its path)")
        if args.jobs:
            return run_jobs(min(args.jobs, len(scenarios)), args, scenarios, started)
        link = qemu = None
        for attempt in (1, 2):
            link = Link("127.0.0.1", args.port)
            link.sock.close()
            link.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            link.sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)
            link.sock.bind(("127.0.0.1", zarus.LOG_PORT))
            print("starting QEMU...")
            qemu = Qemu(args.port, zarus.LOG_PORT, args.show)
            why = boot(link, args.boot_timeout)
            if not why:
                break
            qemu.close()
            link.sock.close()
            keep = OUT + "-boot-failed-serial.log"
            shutil.copy(os.path.join(OUT, "serial.log"), keep)
            if attempt == 2:
                sys.exit(f"{why} twice (serial output kept in {os.path.relpath(keep)})")
            print(f"({why}; trying a second boot, serial output kept in {os.path.relpath(keep)})")
    try:
        if args.surface:
            why = boot(link, args.boot_timeout)
            if why:
                sys.exit(why)
        print(f"desktop up after {time.time() - started:.0f} s")
        runner = Runner(link, qemu, args.update)
        results = []
        for sc in scenarios:
            r = runner.scenario(sc)
            results.append(r)
            mark = "PASS" if r["ok"] else "KNOWN" if r["known"] else "FAIL"
            if r["ok"] and r["known"]:
                extra_note = "  (marked as a known bug but passes now: remove its `known` line)"
            else:
                extra_note = ""
            news = [s["name"] for s in r["shots"] if s.get("new")]
            extra = f"  (new reference: {', '.join(news)})" if news else ""
            print(f"  {mark:5}  {sc['name']}: {sc['title']}{extra}{extra_note}")
            if not r["ok"]:
                print(f"         {r.get('error') or '; '.join(s.get('why', '') for s in r['shots'] if not s['ok'])}")
                if r.get("where"):
                    print("\n".join("         " + line for line in r["where"].splitlines()))
    finally:
        if qemu:
            qemu.close()
    write_report(results, started)
    failed = [r for r in results if not r["ok"] and not r["known"]]
    known = [r for r in results if not r["ok"] and r["known"]]
    print(f"{len(results) - len(failed) - len(known)} of {len(results)} passed"
          + (f", {len(known)} known bug(s)" if known else "") + f"; report: {os.path.relpath(os.path.join(OUT, 'report.html'))}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
