#!/usr/bin/env python3
r"""A pretend Bluetooth chip for QEMU, with a keyboard (Low Energy) and a speaker (classic)
near it, so that src/bluetooth.rs can be tested without either. tools/bttest.py uses it.

QEMU sees it as a USB device over the usbredir protocol:
    -chardev socket,id=bt,host=127.0.0.1,port=PORT -device usb-redir,chardev=bt,bus=xhci.0
Only what the driver uses is here. It is strict where a real chip or speaker is: one
command at a time, buffers that must not overflow, no sound service before encryption.
"""

import os
import queue
import socket
import struct
import threading
import time


# ---- AES-128 (one block), which Low Energy pairing needs ----

def _tables():
    p = q = 1
    box = [0] * 256
    while True:
        p = p ^ (p << 1) & 0xFF ^ (0x1B if p & 0x80 else 0)
        q ^= q << 1
        q ^= q << 2
        q ^= q << 4
        q &= 0xFF
        if q & 0x80:
            q ^= 0x09
        x = q
        for i in range(1, 5):
            x ^= ((q << i) | (q >> (8 - i))) & 0xFF
        box[p] = x ^ 0x63
        if p == 1:
            break
    box[0] = 0x63
    return box


SBOX = _tables()


def aes_be(key, data):
    w = [list(key[i:i + 4]) for i in range(0, 16, 4)]
    rc = 1
    for i in range(4, 44):
        t = list(w[i - 1])
        if i % 4 == 0:
            t = [SBOX[b] for b in t[1:] + t[:1]]
            t[0] ^= rc
            rc = rc << 1 ^ (0x11B if rc & 0x80 else 0)
        w.append([a ^ b for a, b in zip(w[i - 4], t)])
    keys = [sum(w[i:i + 4], []) for i in range(0, 44, 4)]
    s = [a ^ b for a, b in zip(data, keys[0])]
    two = lambda b: (b << 1 ^ (0x1B if b & 0x80 else 0)) & 0xFF
    for r in range(1, 11):
        s = [SBOX[s[(i + 4 * (i % 4)) % 16]] for i in range(16)]
        if r < 10:
            out = []
            for c in range(0, 16, 4):
                a = s[c:c + 4]
                x = a[0] ^ a[1] ^ a[2] ^ a[3]
                out += [a[i] ^ x ^ two(a[i] ^ a[(i + 1) % 4]) for i in range(4)]
            s = out
        s = [a ^ b for a, b in zip(s, keys[r])]
    return bytes(s)


def aes(key, data):
    """As the Bluetooth chip does it: little-endian in and out."""
    return aes_be(key[::-1], data[::-1])[::-1]


assert aes_be(bytes(range(16)), bytes.fromhex("00112233445566778899aabbccddeeff")).hex() == "69c4e0d86a7b0430d8cdb78070b4c55a"


def xor(a, b):
    return bytes(x ^ y for x, y in zip(a, b))


def w16(*v):
    return struct.pack(f"<{len(v)}H", *v)


# ---- The keyboard ----

KB_ADDR = bytes([0x41, 0x52, 0x63, 0x74, 0x85, 0xC6])  # random static
# A plain keyboard, report 1: eight modifiers, a byte, six keys.
REPORT_MAP = bytes.fromhex("05010906a1018501050719e029e71500250175019508810295017508810195067508150025650507190029658100c0")


class Keyboard:
    """Bonds once (legacy pairing, Just Works), then connects to whoever has its key."""

    def __init__(self, sim):
        self.sim = sim
        self.handle = None
        self.pairing = True   # advertises for anyone
        self.awake = True     # advertises for its owner
        self.ltk, self.ediv, self.rand = None, 0x1234, b"\1\2\3\4\5\6\7\10"
        self.stk = None
        self.encrypted = False
        self.notify = False
        self.connects = 0
        self.links_lost = []
        # handle: (type, value)
        self.att = {
            1: (0x2800, w16(0x1812)),
            2: (0x2803, b"\x02" + w16(3, 0x2A4B)), 3: (0x2A4B, REPORT_MAP),
            4: (0x2803, b"\x12" + w16(5, 0x2A4D)), 5: (0x2A4D, bytes(8)), 6: (0x2902, b"\0\0"), 7: (0x2908, b"\1\1"),
        }

    def press(self, usage):
        if self.handle is None or not self.notify:
            return False
        for code in (usage, 0):
            self.send(4, b"\x1b" + w16(5) + bytes([0, 0, code, 0, 0, 0, 0, 0]))
            time.sleep(0.03)
        return True

    def send(self, cid, p):
        self.sim.acl(self.handle, w16(len(p), cid) + p)

    def connected(self, handle):
        self.handle, self.encrypted, self.notify = handle, False, False
        self.connects += 1

    def closed(self, reason):
        self.links_lost.append((time.time(), reason))
        self.handle = None

    def start_encryption(self, rand, ediv, key):
        if ediv == 0 and rand == bytes(8):
            ok = key == self.stk
        else:
            ok = key == self.ltk and ediv == self.ediv and rand == self.rand
        if not ok:
            return 0x06
        self.encrypted = True
        if self.pairing:
            self.ltk = os.urandom(16)
            self.pairing = False
            self.sim.later(0.02, lambda: (self.send(6, b"\x06" + self.ltk), self.send(6, b"\x07" + w16(self.ediv) + self.rand)))
        return 0

    def packet(self, cid, p):
        if cid == 6:
            self.pair(p)
        elif cid == 4:
            r = self.attribute(p)
            if r:
                self.send(4, r)

    def c1(self, r):
        p1 = bytes([0, 1]) + self.preq + self.pres
        p2 = KB_ADDR + self.sim.ADDR + bytes(4)
        return aes(bytes(16), xor(aes(bytes(16), xor(r, p1)), p2))

    def pair(self, p):
        if p[0] == 1:
            self.preq, self.pres = p[:7], bytes([2, 3, 0, 1, 16, 0, 1])
            self.send(6, self.pres)
        elif p[0] == 3:
            self.confirm, self.srand = p[1:17], os.urandom(16)
            self.send(6, b"\x03" + self.c1(self.srand))
        elif p[0] == 4:
            assert self.c1(p[1:17]) == self.confirm, "keyboard: wrong confirm value"
            self.stk = aes(bytes(16), p[1:9] + self.srand[:8])
            self.send(6, b"\x04" + self.srand)

    def attribute(self, p):
        op = p[0]
        no = lambda h, code: bytes([1, op]) + w16(h) + bytes([code])
        if not self.encrypted:
            return no(0, 0x0F)
        if op in (0x10, 0x08, 0x04):
            a, b = struct.unpack("<HH", p[1:5])
            there = [h for h in sorted(self.att) if a <= h <= b]
            if op == 0x04:
                return b"\x05\x01" + b"".join(w16(h, self.att[h][0]) for h in there[:4]) if there else no(a, 0x0A)
            kind = struct.unpack("<H", p[5:7])[0]
            there = [h for h in there if self.att[h][0] == kind]
            if not there:
                return no(a, 0x0A)
            if op == 0x10:
                return b"\x11\x06" + b"".join(w16(h, 7) + self.att[h][1] for h in there)
            return b"\x09\x07" + b"".join(w16(h) + self.att[h][1] for h in there[:3])
        h = struct.unpack("<H", p[1:3])[0]
        if h not in self.att:
            return no(h, 1)
        if op == 0x0A:
            return b"\x0b" + self.att[h][1][:22]
        if op == 0x0C:
            return b"\x0d" + self.att[h][1][struct.unpack("<H", p[3:5])[0]:][:22]
        if op == 0x12:
            self.notify |= h == 6 and p[3] == 1
            return b"\x13"
        return None if op == 0x52 else no(h, 6)


# ---- The speaker ----

class Speaker:
    """`mode`: how it behaves. "simple" pairs without a code; "pin" is an old one."""
    ADDR = bytes([0x01, 0x20, 0x33, 0x44, 0x55, 0x66])
    NAME = b"Pretend Speaker"

    def __init__(self, sim, mode="simple"):
        self.sim, self.mode = sim, mode
        self.calls = False   # this link was its idea
        self.on, self.pairing = True, True
        self.handle = None
        self.key = None
        self.encrypted = False
        self.chans = {}      # ours: [theirs, psm, their settings done, ours done]
        self.next = 0x80
        self.ident = 0
        self.refused = []    # services it asked for and didn't get
        self.answers = []    # to its own sound requests: (kind, signal)
        self.connects = 0
        self.config = self.media = None   # settings it was given; our end of the channel for sound
        self.opened = self.streaming = False
        self.asked = []      # sound requests so far
        self.sound = []      # packets: (when, number, time, frames as SBC)
        self.volume = 64     # its own, 0 to 127; None: it has none that others may set
        self.tells = None    # asked to tell the next change of it, with this label
        self.playing = None  # what we were told: 1 plays, 2 paused
        self.records = None  # what it looked up about the computer
        self.told = []       # all of those
        self.pressed = []    # answers to its buttons
        self.leads = False   # after calling, it settles the sound itself

    def connected(self, handle):
        self.handle, self.encrypted, self.chans = handle, False, {}
        self.config = self.media = None
        self.opened = self.streaming = False
        self.tells = self.playing = self.records = None
        self.connects += 1

    def closed(self, reason):
        self.handle, self.chans = None, {}

    def send(self, cid, p):
        self.sim.acl(self.handle, w16(len(p), cid) + p)

    def ask(self, code, d):
        self.ident = self.ident % 255 + 1
        self.send(1, bytes([code, self.ident]) + w16(len(d)) + d)

    def secured(self):
        # Like many real ones: at once it asks what the other side can do, and for its services.
        self.ask(0x0A, w16(2))
        self.open(1)
        if self.calls:
            self.open(0x19)

    def open(self, psm):
        ours, self.next = self.next, self.next + 1
        self.chans[ours] = [None, psm, False, False]
        self.ask(0x02, w16(psm, ours))
        return ours

    def settled(self, ours):
        """A channel is ready for data."""
        c = self.chans[ours]
        if c[1] == 1:
            # Sound source? With all there is about it, a little at a time.
            self.found = b""
            self.send(c[0], bytes([6, 0, 1]) + struct.pack(">H", 17) + bytes([0x35, 3, 0x19, 0x11, 0x0A]) + b"\0\x20" + bytes([0x35, 5, 0x0A, 0, 0, 0xFF, 0xFF]) + b"\0")
        elif c[1] == 0x19 and self.calls and self.leads:
            if ours == self.media:
                self.ask_sound(7)
            else:
                self.ask_sound(3)

    def looked_up(self, c, p):
        n = struct.unpack(">H", p[5:7])[0]
        assert p[0] == 7 and n <= 32 and struct.unpack(">H", p[3:5])[0] == len(p) - 5, f"speaker: a bad answer about services {p.hex()}"
        self.found += p[7:7 + n]
        more = p[7 + n:]
        if more != b"\0":
            self.send(c[0], bytes([6, 0, 1]) + struct.pack(">H", 17 + more[0]) + bytes([0x35, 3, 0x19, 0x11, 0x0A]) + b"\0\x20" + bytes([0x35, 5, 0x0A, 0, 0, 0xFF, 0xFF]) + more)
        else:
            self.records = self.found

    def ask_sound(self, signal):
        self.wanted = signal
        chan = next(v[0] for c, v in self.chans.items() if v[1] == 0x19 and c != self.media)
        d = {3: bytes([1 << 2, 1 << 2, 1, 0, 7, 6, 0, 0, 0x11, 0x15, 2, 40]), 6: bytes([1 << 2]), 7: bytes([1 << 2])}[signal]
        self.send(chan, bytes([0x50, signal]) + d)

    def packet(self, cid, p):
        if cid == 1:
            while len(p) >= 4:
                n = struct.unpack("<H", p[2:4])[0]
                self.signal(p[0], p[1], p[4:4 + n])
                p = p[4 + n:]
        elif cid in self.chans:
            c = self.chans[cid]
            assert c[2] and c[3], "speaker: data before the channel was settled"
            if c[1] == 1:
                self.looked_up(c, p)
            elif c[1] == 0x17:
                self.remote(c, p)
            elif cid == self.media:
                self.listen(p)
            else:
                self.avdtp(c[0], p)
        else:
            raise AssertionError(f"speaker: packet for channel {cid:#x}, which isn't there")

    def signal(self, code, ident, d):
        back = lambda code, d: self.send(1, bytes([code, ident]) + w16(len(d)) + d)
        if code == 0x02:
            psm, theirs = struct.unpack("<HH", d)
            if psm == 0x19 and not self.encrypted:
                back(0x03, w16(0, theirs, 3, 0))
                return
            if psm == 0x17 and self.encrypted and not any(c[1] == 0x17 for c in self.chans.values()):
                pass
            elif psm != 0x19:
                back(0x03, w16(0, theirs, 2, 0))
                return
            ours, self.next = self.next, self.next + 1
            if psm == 0x19 and any(c[1] == 0x19 for c in self.chans.values()):
                assert self.opened and self.media is None, "speaker: a second channel without sound to open"
                self.media = ours
            self.chans[ours] = [theirs, psm, False, False]
            back(0x03, w16(ours, theirs, 1, 2))  # wait...
            back(0x03, w16(ours, theirs, 0, 0))  # ... yes
            self.ask(0x04, w16(theirs, 0) + b"\x01\x02" + w16(895))
        elif code == 0x03 and struct.unpack("<H", d[4:6])[0] == 0:
            theirs, ours = struct.unpack("<HH", d[:4])
            self.chans[ours][0] = theirs
            self.ask(0x04, w16(theirs, 0) + b"\x01\x02" + w16(895))
        elif code == 0x03:
            self.chans.pop(struct.unpack("<H", d[2:4])[0], None)
            if struct.unpack("<H", d[4:6])[0]:
                self.refused.append(struct.unpack("<H", d[2:4])[0])
        elif code == 0x04:
            ours = struct.unpack("<H", d[:2])[0]
            back(0x05, w16(self.chans[ours][0], 0, 0) + d[4:])
            self.chans[ours][2] = True
            if self.chans[ours][3]:
                self.settled(ours)
        elif code == 0x05:
            ours = struct.unpack("<H", d[:2])[0]
            self.chans[ours][3] = True
            if self.chans[ours][2]:
                self.settled(ours)
        elif code == 0x06:
            ours, theirs = struct.unpack("<HH", d)
            self.chans.pop(ours, None)
            if ours == self.media:
                self.media = None
            back(0x07, d)

    SBC = 2 << 2
    CAPS = bytes([1, 0, 7, 6, 0, 0, 0x3F, 0xFF, 2, 53, 4, 2, 2, 0])
    AAC = bytes([1, 0, 7, 8, 0, 2, 0x80, 1, 0x8C, 0x83, 0xE8, 0])

    def avdtp(self, chan, p):
        label, kind, signal, d = p[0] & 0xF0, p[0] & 3, p[1], p[2:]
        if kind:
            self.answers.append((kind, signal))
            if self.calls and self.leads and kind == 2 and signal == self.wanted:
                if signal == 3:
                    self.config = bytes([0x11, 0x15, 2, 40])
                    self.ask_sound(6)
                elif signal == 6:
                    self.opened, self.media = True, self.open(0x19)
                elif signal == 7:
                    self.streaming = True
            return
        self.asked.append(signal)
        no = lambda code: self.send(chan, bytes([label | 3, signal, code]))
        yes = lambda d=b"": self.send(chan, bytes([label | 2, signal]) + d)
        if signal == 1:
            yes(bytes([2 << 2, 8, 1 << 2, 8]))  # AAC first, then SBC
        elif signal == 2 and d[0] >> 2 == 2:
            # In pieces, which is allowed and easily forgotten.
            a, b = self.AAC[:5], self.AAC[5:]
            self.send(chan, bytes([label | 1 << 2 | 2, 2, signal]) + a)
            self.send(chan, bytes([label | 3 << 2 | 2]) + b)
        elif signal == 2:
            yes(self.CAPS)
        elif signal == 3:
            c = d[2:]
            if d[0] != 1 << 2 or d[1] & 3 or c[:6] != bytes([1, 0, 7, 6, 0, 0]) or len(c) != 10:
                self.send(chan, bytes([label | 3, signal, 0, 0x29]))
                return
            one = lambda v, within: v and v & (v - 1) == 0 and v & within
            assert one(c[6] >> 4, 3) and one(c[6] & 15, 15) and one(c[7] >> 4, 15) and one(c[7] >> 2 & 3, 3) and one(c[7] & 3, 3), "speaker: settings that aren't one choice"
            assert self.CAPS[8] <= c[8] <= c[9] <= self.CAPS[9], "speaker: more bits than it takes"
            self.config = c[6:]
            yes()
        elif signal == 6 and self.config and not self.opened:
            self.opened = True
            yes()
        elif signal == 7 and self.media and not self.streaming:
            self.streaming = True
            self.sim.later(0.15, yes)  # it wakes its amplifier
        elif signal == 9 and self.streaming:
            self.streaming = False
            yes()
        elif signal in (3, 6, 7, 9):
            no(0x31)
        else:
            no(0x19)

    def press(self, start):
        """Its play button: it asks for the sound to start, or rest."""
        self.streaming = start
        chan = next(v[0] for c, v in self.chans.items() if v[1] == 0x19 and c != self.media)
        self.send(chan, bytes([0x90, 7 if start else 9, 1 << 2]))

    # Its buttons and volume (AVRCP).

    def button(self, code):
        chan = next(v[0] for v in self.chans.values() if v[1] == 0x17)
        for c in (code, code | 0x80):
            self.send(chan, bytes([0x30, 0x11, 0x0E, 0, 0x48, 0x7C, c, 0]))

    def own(self, chan, label, answer, kind, what, d):
        self.send(chan, bytes([label << 4 | answer << 1, 0x11, 0x0E, kind, 0x48, 0, 0, 0x19, 0x58, what, 0]) + struct.pack(">H", len(d)) + d)

    def turn(self, volume):
        """Somebody turns the volume on it."""
        self.volume = volume
        if self.tells is not None:
            label, self.tells = self.tells, None
            self.own(next(v[0] for v in self.chans.values() if v[1] == 0x17), label, 1, 13, 0x31, bytes([13, volume]))

    def remote(self, c, p):
        assert p[1:3] == b"\x11\x0e" and not p[0] & 0x0D, "speaker: not for its buttons"
        label, answer, b = p[0] >> 4, p[0] & 2, p[3:]
        if answer:
            if b[2] == 0x7C:
                self.pressed.append((b[0], b[3]))
            elif b[2] == 0 and b[6] == 0x31 and b[0] in (13, 15):
                self.playing = b[11]
                self.told.append(b[11])
                if b[0] == 13:
                    self.own(c[0], 6, 0, 3, 0x31, bytes([1, 0, 0, 0, 0]))
            return
        assert b[1] == 0x48 and b[2:6] == b"\0\0\x19\x58" and struct.unpack(">H", b[8:10])[0] == len(b) - 10, "speaker: a bad request"
        what, d = b[6], b[10:]
        if what == 0x31 and d[0] == 13 and self.volume is not None:
            self.tells = label
            self.own(c[0], label, 1, 15, what, bytes([13, self.volume]))
            self.own(c[0], 6, 0, 3, 0x31, bytes([1, 0, 0, 0, 0]))
        elif what == 0x50 and self.volume is not None:
            assert b[0] == 0 and len(d) == 1 and d[0] < 128, "speaker: a bad volume"
            self.volume = d[0]
            self.own(c[0], label, 1, 9, what, d)
        else:
            self.own(c[0], label, 1, 10, what, b"\0")

    def call(self):
        """It was switched on, and looks for the computer."""
        with self.sim.lock:
            assert self.handle is None and self.key
            self.on = True
            if not self.sim.listens:
                return False
            self.sim.event(0x04, self.ADDR + b"\x04\x04\x24\x01")
            return True

    def listen(self, p):
        assert self.streaming, "speaker: sound while it rests"
        assert len(p) <= 895, "speaker: a packet larger than it takes"
        kind, number, when, _, count = struct.unpack(">HHIIB", p[:13])
        assert kind == 0x8060, "speaker: not a sound packet"
        assert 0 < count < 16, "speaker: a packet in pieces"
        if self.sound:
            _, n, t, f = self.sound[-1]
            assert number == (n + 1) & 0xFFFF, f"speaker: packet {number} after {n}"
        self.sound.append((time.time(), number, when, p[13:]))


# ---- The chip ----

class Sim:
    ADDR = bytes([0x66, 0x44, 0x33, 0x22, 0x11, 0x02])
    ACL_LEN, ACL_NUM = 1021, 8
    LE_LEN, LE_NUM = 251, 4
    # Others in the room: devices without a name, which never say it either.
    SILENT = [bytes([i, 9, 9, 9, 9, 9]) for i in range(3)]

    def __init__(self, port, shared=False, log=None):
        self.shared = shared  # one set of buffers for both kinds
        self.log = log or (lambda s: None)
        self.errors = []
        self.keyboard, self.speaker = Keyboard(self), Speaker(self)
        self.commands = []   # opcodes so far
        self.handles = {}
        self.next_handle = 1
        self.partial = {}
        self.busy = {}       # packets in the chip, by handle
        self.inquiry = self.scan = self.initiating = None
        self.naming = None
        self.accept, self.ssp, self.events = [], False, 0
        self.listens = False # for devices that call
        self.crowd = []      # other Low Energy devices near: (address, advertising data, dBm)
        self.turns = 0
        self.jobs = queue.PriorityQueue()
        self.count = 0
        self.lock = threading.RLock()
        self.reads = []      # bulk reads waiting: (id, length)
        self.data = []       # for them
        self.sock = None
        self.server = socket.create_server(("127.0.0.1", port))
        threading.Thread(target=self.usb, daemon=True).start()
        threading.Thread(target=self.clock, daemon=True).start()

    def later(self, s, f):
        with self.lock:
            self.count += 1
            self.jobs.put((time.time() + s, self.count, f))

    def clock(self):
        next_adv = 0
        while True:
            time.sleep(0.005)
            with self.lock:
                try:
                    while not self.jobs.empty() and self.jobs.queue[0][0] <= time.time():
                        self.jobs.get()[2]()
                    if time.time() >= next_adv:
                        next_adv = time.time() + 0.1
                        self.advertise()
                except Exception as e:  # noqa: BLE001 - told by the test
                    self.fail(e)

    def fail(self, e):
        self.errors.append(f"{type(e).__name__}: {e}")
        self.log(f"ERROR {self.errors[-1]}")

    # -- events and data to the computer --

    def event(self, code, p):
        if code not in (0x0E, 0x0F, 0x13):
            self.log(f"event {code:02x} {p[:24].hex()}")
        e = bytes([code, len(p)]) + p
        for i in range(0, len(e), 16):
            self.packet(103, struct.pack("<BBH", 0x81, 0, len(e[i:i + 16])) + e[i:i + 16], 0)

    def acl(self, handle, l2):
        if handle is None:
            return
        size = 27 if handle == self.keyboard.handle else 339
        for i in range(0, len(l2), size):
            part = l2[i:i + size]
            self.data.append(w16(handle | (0x1000 if i else 0x2000), len(part)) + part)
        self.feed()

    def feed(self):
        while self.reads and self.data:
            ident, length = self.reads.pop(0)
            part, rest = self.data[0][:length], self.data[0][length:]
            if rest:
                self.data[0] = rest
            else:
                self.data.pop(0)
            self.packet(101, struct.pack("<BBHI", 0x82, 0, len(part), 0) + part, ident)

    def advertise(self):
        k = self.keyboard
        for _ in range(min(3, len(self.crowd)) if self.scan else 0):
            a, ad, dbm = self.crowd[self.turns % len(self.crowd)]
            self.turns += 1
            self.event(0x3E, bytes([2, 1, 0, 1]) + a + bytes([len(ad)]) + ad + bytes([dbm & 0xFF]))
        if k.handle is not None or not k.awake:
            return
        if self.scan and k.pairing:
            ad = b"\x02\x01\x05\x03\x19\xc1\x03\x03\x03\x12\x18"
            self.event(0x3E, bytes([2, 1, 0, 1]) + KB_ADDR + bytes([len(ad)]) + ad + b"\xC8")
        if self.initiating is not None and (self.initiating == KB_ADDR or self.initiating == b"list" and KB_ADDR in self.accept):
            self.initiating = None
            h = self.new_handle(k)
            self.event(0x3E, bytes([1, 0]) + w16(h) + bytes([0, 1]) + KB_ADDR + w16(24, 0, 500) + b"\0")

    def new_handle(self, who):
        h, self.next_handle = self.next_handle, self.next_handle + 1
        self.handles[h] = who
        self.busy[h] = 0
        who.connected(h)
        return h

    def hang_up(self, who, reason):
        """The other side goes: 0x13 ended it, 0x15 switched off, 0x08 out of reach."""
        with self.lock:
            h = who.handle
            if h is None:
                return
            del self.handles[h], self.busy[h]
            who.closed(reason)
            self.event(0x05, b"\0" + w16(h) + bytes([reason]))

    # -- commands --

    def command(self, c):
        op, p = struct.unpack("<H", c[:2])[0], c[3:]
        assert len(p) == c[2], "command with a wrong length"
        self.commands.append(op)
        self.log(f"command {op:04x} {p[:24].hex()}")
        done = lambda r=b"\0": self.event(0x0E, b"\x01" + w16(op) + r)
        status = lambda s=0: self.event(0x0F, bytes([s, 1]) + w16(op))
        s, k = self.speaker, self.keyboard
        if op == 0x0C03:
            done()
        elif op == 0x1001:
            done(b"\0" + bytes([8]) + w16(0) + bytes([8]) + w16(0x1D, 0x25A))
        elif op == 0x1009:
            done(b"\0" + self.ADDR)
        elif op == 0x0C01:
            self.events = struct.unpack("<Q", p)[0]
            done()
        elif op == 0x0C1A:
            self.listens = bool(p[0] & 2)
            done()
        elif op == 0x0409:
            status()
            assert p[:6] == s.ADDR and s.handle is None, "nobody called"

            def answered():
                s.calls = True
                h = self.new_handle(s)
                self.event(0x03, b"\0" + w16(h) + s.ADDR + b"\x01\0")
                if s.leads:
                    self.later(0.1, lambda: self.event(0x17, s.ADDR))  # it proves who it is, and that we are who we say
            self.later(0.1, answered)
        elif op == 0x040A:
            status()
            self.turned_away = getattr(self, "turned_away", 0) + 1
        elif op == 0x0C56:
            self.ssp = p[0] == 1
            done()
        elif op == 0x1005:
            done(b"\0" + w16(self.ACL_LEN) + b"\0" + w16(self.ACL_NUM, 0))
        elif op == 0x2002:
            done(b"\0" + (w16(0) + b"\0" if self.shared else w16(self.LE_LEN) + bytes([self.LE_NUM])))
        elif op == 0x0401:
            if self.inquiry:
                return status(0x0C)
            status()
            self.inquiry = token = object()
            if s.on and s.pairing and s.handle is None:
                self.later(0.5, lambda: self.event(0x02, b"\x01" + s.ADDR + b"\x01\0\0\x04\x04\x24" + w16(0)))
            for a in self.SILENT:
                self.later(0.7, lambda a=a: self.event(0x02, b"\x01" + a + b"\x01\0\0\x0c\x02\x5a" + w16(0)))
            self.later(p[3] * 1.28, lambda: self.inquiry is token and self.end_inquiry())
        elif op == 0x0402:
            self.inquiry = None
            done()
        elif op == 0x0419:
            if self.naming:
                return status(0x0C)
            status()
            a = p[:6]
            self.naming = a
            if a == s.ADDR and s.on:
                self.later(0.3, lambda: self.named(a, 0, s.NAME))
            else:
                self.later(5.12, lambda: self.named(a, 4, b""))
        elif op == 0x041A:
            done(b"\0" + p)
            self.named(p, 2, b"")
        elif op == 0x200C:
            self.scan = p[0] == 1
            done()
        elif op == 0x200B:
            done(b"\x0C" if self.scan else b"\0")
        elif op == 0x200D:
            if self.initiating is not None:
                return status(0x0C)
            status()
            self.initiating = b"list" if p[4] else p[6:12]
        elif op == 0x200E:
            if self.initiating is None:
                return done(b"\x0C")
            done()
            self.initiating = None
            self.event(0x3E, bytes([1, 2]) + bytes(17))
        elif op == 0x2010:
            self.accept = []
            done()
        elif op == 0x2011:
            self.accept.append(p[1:7])
            done()
        elif op == 0x2017:
            done(b"\0" + aes(p[:16], p[16:]))
        elif op == 0x2018:
            done(b"\0" + os.urandom(8))
        elif op == 0x2019:
            status()
            h = struct.unpack("<H", p[:2])[0]
            r = k.start_encryption(p[2:10], struct.unpack("<H", p[10:12])[0], p[12:28])
            self.later(0.05, lambda: self.event(0x08, bytes([r]) + w16(h) + bytes([r == 0])))
        elif op == 0x0406:
            h = struct.unpack("<H", p[:2])[0]
            if h not in self.handles:
                return status(0x02)
            status()
            self.later(0.05, lambda: self.handles.get(h) and self.hang_up(self.handles[h], 0x16))
        elif op == 0x0405:
            status()
            s.calls = False
            a = p[:6]
            if a != s.ADDR or not s.on:
                self.paging = True
                self.later(2, lambda: self.event(0x03, b"\x04" + w16(0) + a + b"\x01\0"))
            else:
                self.later(0.4, lambda: self.event(0x03, b"\0" + w16(self.new_handle(s)) + a + b"\x01\0"))
        elif op == 0x0408:
            done(b"\x0B" + p)
        elif op == 0x0411:
            status()
            self.event(0x17, s.ADDR)
        elif op == 0x040B:
            done(b"\0" + p[:6])
            if s.calls and s.leads:
                if p[6:22] == s.key:
                    s.encrypted = True
                    self.later(0.05, lambda: (self.event(0x08, b"\0" + w16(s.handle) + b"\x01"), s.secured()))
                else:
                    self.later(0.05, lambda: self.hang_up(s, 0x05))
            else:
                self.auth(0 if p[6:22] == s.key else 0x06)
        elif op == 0x040C:
            done(b"\0" + p)
            if not s.pairing:
                self.auth(0x18)
            elif s.mode == "pin":
                self.event(0x16, s.ADDR)
            else:
                assert self.ssp, "pairing without a code was never switched on"
                self.secure_event(0x31, s.ADDR)
        elif op == 0x042B:
            done(b"\0" + p[:6])
            self.secure_event(0x32, s.ADDR + bytes([3, 0, 2]))
            self.later(0.1, lambda: self.secure_event(0x33, s.ADDR + bytes(4)))
        elif op == 0x042C:
            done(b"\0" + p)
            self.secure_event(0x36, b"\0" + s.ADDR)
            self.new_key(4)
        elif op == 0x040D:
            done(b"\0" + p[:6])
            if p[6] == 4 and p[7:11] == b"0000":
                self.new_key(0)
            else:
                self.auth(0x05)
        elif op in (0x0434, 0x042D, 0x040E):
            done(b"\0" + p[:6])
            self.auth(0x05)
        elif op == 0x0413:
            status()
            s.encrypted = True
            self.later(0.05, lambda: (self.event(0x08, b"\0" + p[:2] + b"\x01"), s.secured()))
        elif op == 0x1408:
            done(b"\0" + p[:2] + b"\x10")
        elif op == 0x1405:
            done(b"\0" + p[:2] + b"\xC8")
        else:
            done()

    def secure_event(self, code, p):
        assert self.events >> (code - 1) & 1, f"event {code:#x} isn't switched on"
        self.event(code, p)

    def new_key(self, kind):
        s = self.speaker
        s.key = os.urandom(16)
        s.pairing = False
        self.event(0x18, s.ADDR + s.key + bytes([kind]))
        self.auth(0)

    def auth(self, status):
        self.later(0.05, lambda: self.event(0x06, bytes([status]) + w16(self.speaker.handle or 0)))

    def end_inquiry(self):
        self.inquiry = None
        self.event(0x01, b"\0")

    def named(self, a, status, name):
        if self.naming == a:
            self.naming = None
            self.event(0x07, bytes([status]) + a + name.ljust(248, b"\0"))

    def outgoing(self, d):
        """One ACL packet from the computer."""
        flags, n = struct.unpack("<HH", d[:4])
        h, d = flags & 0xFFF, d[4:]
        assert len(d) == n, "ACL packet with a wrong length"
        who = self.handles.get(h)
        if who is None:
            return
        le = who is self.keyboard
        size, most = (self.LE_LEN, self.LE_NUM) if le and not self.shared else (self.ACL_LEN, self.ACL_NUM)
        assert n <= size, f"packet of {n} bytes, {size} at most"
        self.busy[h] += 1
        used = sum(self.busy.values()) if self.shared else self.busy[h]
        assert used <= most, f"{used} packets at once, the chip has room for {most}"
        self.later(0.01, lambda: self.sent(h))
        if flags >> 12 & 3 == 1:
            self.partial[h] += d
        else:
            self.partial[h] = d
        p = self.partial[h]
        length, cid = struct.unpack("<HH", p[:4])
        if len(p) >= 4 + length:
            who.packet(cid, p[4:4 + length])

    def sent(self, h):
        if h in self.busy:
            self.busy[h] -= 1
            self.event(0x13, b"\x01" + w16(h, 1))

    # -- USB --

    def packet(self, kind, d, ident):
        try:
            self.sock.sendall(struct.pack("<III", kind, len(d), ident) + d)
        except OSError:
            pass

    def read(self, n):
        d = b""
        while len(d) < n:
            x = self.sock.recv(n - len(d))
            if not x:
                raise EOFError
            d += x
        return d

    def usb(self):
        self.sock, _ = self.server.accept()
        self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        try:
            self.packet(0, b"btsim".ljust(64, b"\0") + struct.pack("<I", 1 << 1 | 1 << 4), 0)
            ends = {0: (0, 64), 16: (0, 64), 1 + 16: (3, 16), 2: (2, 64), 2 + 16: (2, 64)}
            kinds = bytes(ends.get(i, (255, 0))[0] for i in range(32))
            sizes = [ends.get(i, (0, 0))[1] for i in range(32)]
            self.packet(5, kinds + bytes(17) + b"\1" + bytes(14) + bytes(32) + w16(*sizes), 0)
            self.packet(4, struct.pack("<I", 1) + bytes(32) + b"\xe0".ljust(32, b"\0") + b"\1".ljust(32, b"\0") * 2, 0)
            self.packet(1, struct.pack("<BBBBHHH", 1, 0xE0, 1, 1, 0x0CF3, 0xE300, 1), 0)
            while True:
                kind, n, ident = struct.unpack("<III", self.read(12))
                d = self.read(n)
                with self.lock:
                    try:
                        self.usb_packet(kind, d, ident)
                    except Exception as e:  # noqa: BLE001 - told by the test
                        self.fail(e)
        except (EOFError, OSError):
            pass

    DEVICE = bytes([18, 1, 0, 2, 0xE0, 1, 1, 64]) + w16(0x0CF3, 0xE300, 1) + bytes([0, 0, 0, 1])
    CONFIG = (bytes([9, 2, 39, 0, 1, 1, 0, 0xE0, 50]) + bytes([9, 4, 0, 0, 3, 0xE0, 1, 1, 0])
              + bytes([7, 5, 0x81, 3, 16, 0, 1]) + bytes([7, 5, 0x02, 2, 64, 0, 0]) + bytes([7, 5, 0x82, 2, 64, 0, 0]))

    def usb_packet(self, kind, d, ident):
        if kind == 6:
            self.packet(8, bytes([0, d[0]]), ident)
        elif kind == 7:
            self.packet(8, b"\0\1", ident)
        elif kind == 9:
            self.packet(11, bytes([0, d[0], d[1]]), ident)
        elif kind == 15:
            self.packet(17, bytes([0, d[0]]), ident)
        elif kind == 21:
            self.reads = [r for r in self.reads if r[0] != ident]
        elif kind == 100:
            ep, req, typ, _, value, index, length = struct.unpack("<BBBBHHH", d[:10])
            out, status = b"", 0
            if typ == 0x80 and req == 6:
                out = {1: self.DEVICE, 2: self.CONFIG}.get(value >> 8, b"")
                status = 0 if out else 4
            elif typ == 0xC0 and req == 9:
                out = struct.pack("<IIIII", 0x302, 0x3E8, 0x111, 2, 0)
            elif typ == 0xC0 and req == 5:
                out = b"\xC0"
            out = out[:length]
            size = len(out) if typ & 0x80 else length
            self.packet(100, struct.pack("<BBBBHHH", ep, req, typ, status, value, index, size) + out, ident)
            if typ == 0x20:
                self.command(d[10:])
        elif kind == 101:
            ep, _, length, _ = struct.unpack("<BBHI", d[:8])
            if ep & 0x80:
                self.reads.append((ident, length))
                self.feed()
            else:
                self.packet(101, struct.pack("<BBHI", ep, 0, length, 0), ident)
                self.outgoing(d[8:])
